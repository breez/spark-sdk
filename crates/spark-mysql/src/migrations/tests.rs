use super::*;
use crate::config::MysqlStorageConfig;
use crate::pool::create_pool;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::mysql::Mysql;

/// Simulates a partially-applied migration: the DDL gets executed once but
/// the version row never gets recorded (e.g. a crash between the DDL and
/// the `INSERT INTO migrations`). On re-run, the structured variants must
/// detect the existing state and no-op rather than abort.
#[tokio::test]
async fn test_partial_migration_replay_is_idempotent() {
    // Container must outlive the test: drop binds the lifetime to the
    // function scope while clippy is happy with a non-underscore name.
    let container: ContainerAsync<Mysql> = Mysql::default()
        .start()
        .await
        .expect("Failed to start `MySQL` container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let pool = create_pool(&MysqlStorageConfig::with_defaults(format!(
        "mysql://root@127.0.0.1:{host_port}/test"
    )))
    .expect("Failed to create pool");

    // Pre-create the schema state that a previous half-finished migration
    // would have left behind: a base table plus an extra column / index.
    let mut conn = pool.get_conn().await.expect("get_conn");
    conn.query_drop("CREATE TABLE example (id VARCHAR(64) PRIMARY KEY, data JSON NOT NULL)")
        .await
        .expect("create base table");
    conn.query_drop("ALTER TABLE example ADD COLUMN value BIGINT NOT NULL DEFAULT 0")
        .await
        .expect("pre-add column");
    conn.query_drop("CREATE INDEX idx_example_value ON example(value)")
        .await
        .expect("pre-create index");
    drop(conn);

    // Now run the "full" migration set as if we are starting fresh: the
    // ADD COLUMN and CREATE INDEX statements must succeed despite the
    // objects already existing. The DROP at the end must also succeed
    // even though we never created `dropme`.
    let migrations: Vec<Vec<Migration>> = vec![
        vec![Migration::sql(
            "CREATE TABLE IF NOT EXISTS example (id VARCHAR(64) PRIMARY KEY, data JSON NOT NULL)",
        )],
        vec![
            Migration::AddColumn {
                table: "example",
                column: "value",
                definition: "BIGINT NOT NULL DEFAULT 0",
            },
            Migration::CreateIndex {
                name: "idx_example_value",
                table: "example",
                columns: "(value)",
            },
            Migration::DropColumn {
                table: "example",
                column: "dropme",
            },
        ],
    ];

    run_migrations(&pool, "test_schema_migrations", &migrations, None)
        .await
        .expect("re-run should be idempotent");

    // And re-running again must also succeed (no version-row regression).
    run_migrations(&pool, "test_schema_migrations", &migrations, None)
        .await
        .expect("second re-run should be a no-op");
}

/// End-to-end rename: tables, indexes, FK (drop+recreate), and
/// migrations tracker all move from legacy to `brz_*` with seed data
/// preserved.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_bootstrap_rename_upgrades_legacy_schema() {
    let container: ContainerAsync<Mysql> = Mysql::default()
        .start()
        .await
        .expect("Failed to start `MySQL` container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let pool = create_pool(&MysqlStorageConfig::with_defaults(format!(
        "mysql://root@127.0.0.1:{host_port}/test"
    )))
    .expect("Failed to create pool");

    // Pre-populate as a pre-prefix deployment would: legacy parent +
    // child with an explicit FK, an index on the child, and a
    // migrations tracker carrying a version row. Seed a data row that
    // must survive the rename.
    let mut conn = pool.get_conn().await.expect("get_conn");
    conn.query_drop(
        "CREATE TABLE widget_parents (
                id VARCHAR(64) NOT NULL PRIMARY KEY,
                name VARCHAR(255) NOT NULL
            )",
    )
    .await
    .expect("create parent");
    conn.query_drop(
        "CREATE TABLE widgets (
                id VARCHAR(64) NOT NULL PRIMARY KEY,
                parent_id VARCHAR(64) NOT NULL,
                CONSTRAINT fk_widgets_parent FOREIGN KEY (parent_id)
                    REFERENCES widget_parents(id)
            )",
    )
    .await
    .expect("create child");
    conn.query_drop("CREATE INDEX idx_widgets_parent ON widgets(parent_id)")
        .await
        .expect("create index");
    conn.query_drop("INSERT INTO widget_parents (id, name) VALUES ('p1', 'alpha')")
        .await
        .expect("seed parent");
    conn.query_drop("INSERT INTO widgets (id, parent_id) VALUES ('w1', 'p1')")
        .await
        .expect("seed child");
    conn.query_drop(
        "CREATE TABLE legacy_widget_migrations (
                version INT PRIMARY KEY,
                applied_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
            )",
    )
    .await
    .expect("create legacy migrations");
    conn.query_drop("INSERT INTO legacy_widget_migrations (version) VALUES (1)")
        .await
        .expect("seed version row");
    drop(conn);

    let renames = SchemaRenames {
        old_migrations_table: "legacy_widget_migrations",
        new_migrations_table: "brz_widget_migrations",
        tables: &[
            ("widget_parents", "brz_widget_parents"),
            ("widgets", "brz_widgets"),
        ],
        indexes: &[(
            "brz_widgets",
            "idx_widgets_parent",
            "brz_idx_widgets_parent",
        )],
        foreign_keys: &[FkRename {
            table: "brz_widgets",
            old_name: "fk_widgets_parent",
            new_name: "brz_fk_widgets_parent",
            definition: "FOREIGN KEY (parent_id) REFERENCES `brz_widget_parents`(id)",
        }],
    };

    // run_migrations with an empty migration list: we're only exercising
    // the rename block.
    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("rename should succeed");

    let mut conn = pool.get_conn().await.expect("get_conn");

    let new_table_count: Option<i64> = conn
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.tables
                 WHERE table_schema = DATABASE() AND table_name = 'brz_widgets'",
            (),
        )
        .await
        .expect("probe brz_widgets");
    assert_eq!(new_table_count, Some(1), "brz_widgets must exist");

    let old_table_count: Option<i64> = conn
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.tables
                 WHERE table_schema = DATABASE() AND table_name = 'widgets'",
            (),
        )
        .await
        .expect("probe widgets");
    assert_eq!(old_table_count, Some(0), "legacy widgets must be gone");

    let row: Option<(String, String)> = conn
        .exec_first("SELECT id, parent_id FROM brz_widgets WHERE id = 'w1'", ())
        .await
        .expect("seed row preserved");
    assert_eq!(
        row,
        Some(("w1".to_string(), "p1".to_string())),
        "seed data must survive the rename"
    );

    let new_index_count: Option<i64> = conn
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.statistics
                 WHERE table_schema = DATABASE()
                   AND table_name = 'brz_widgets'
                   AND index_name = 'brz_idx_widgets_parent'",
            (),
        )
        .await
        .expect("probe brz index");
    assert_eq!(new_index_count, Some(1), "index must be renamed");

    let new_fk_count: Option<i64> = conn
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.table_constraints
                 WHERE table_schema = DATABASE()
                   AND table_name = 'brz_widgets'
                   AND constraint_type = 'FOREIGN KEY'
                   AND constraint_name = 'brz_fk_widgets_parent'",
            (),
        )
        .await
        .expect("probe brz fk");
    assert_eq!(new_fk_count, Some(1), "FK must be renamed");

    // The renamed FK must still functionally enforce referential
    // integrity: inserting a row whose parent_id has no matching
    // parent row should fail. Catches the case where the rename
    // produced a constraint by name but lost its referent (e.g. wrong
    // column or wrong parent in the combined ALTER).
    let violation = conn
        .query_drop("INSERT INTO brz_widgets (id, parent_id) VALUES ('w_orphan', 'missing_parent')")
        .await;
    assert!(
        violation.is_err(),
        "renamed FK must still reject orphan parent_id"
    );

    let version: Option<i32> = conn
        .exec_first("SELECT MAX(version) FROM brz_widget_migrations", ())
        .await
        .expect("probe canary table");
    assert_eq!(version, Some(1), "version row must survive");

    drop(conn);

    // Re-running must be a no-op (canary is gone now, returns early).
    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("re-run should be idempotent");
}

/// Rename must skip listed objects that don't exist (partial pre-prefix
/// schema, e.g. a customer at an older migration version).
#[tokio::test]
async fn test_bootstrap_rename_tolerates_missing_objects() {
    let container: ContainerAsync<Mysql> = Mysql::default()
        .start()
        .await
        .expect("Failed to start MySQL container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let pool = create_pool(&MysqlStorageConfig::with_defaults(format!(
        "mysql://root@127.0.0.1:{host_port}/test"
    )))
    .expect("Failed to create pool");

    // Pre-populate the canary + a bare table: no index, no FK. The
    // rename map below lists objects that don't exist.
    let mut conn = pool.get_conn().await.expect("get_conn");
    conn.query_drop(
        "CREATE TABLE widgets (
                id VARCHAR(64) NOT NULL PRIMARY KEY,
                name VARCHAR(255) NOT NULL
            )",
    )
    .await
    .expect("create table");
    conn.query_drop("INSERT INTO widgets (id, name) VALUES ('w1', 'alpha')")
        .await
        .expect("seed row");
    conn.query_drop(
        "CREATE TABLE legacy_widget_migrations (
                version INT PRIMARY KEY,
                applied_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
            )",
    )
    .await
    .expect("create canary");
    conn.query_drop("INSERT INTO legacy_widget_migrations (version) VALUES (1)")
        .await
        .expect("seed version row");
    drop(conn);

    let renames = SchemaRenames {
        old_migrations_table: "legacy_widget_migrations",
        new_migrations_table: "brz_widget_migrations",
        tables: &[("widgets", "brz_widgets")],
        indexes: &[(
            "brz_widgets",
            "idx_widgets_missing",
            "brz_idx_widgets_missing",
        )],
        foreign_keys: &[FkRename {
            table: "brz_widgets",
            old_name: "fk_widgets_missing",
            new_name: "brz_fk_widgets_missing",
            definition: "FOREIGN KEY (id) REFERENCES brz_widgets(id)",
        }],
    };

    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("rename must skip missing objects without erroring");

    let mut conn = pool.get_conn().await.expect("get_conn");
    let row: Option<(String, String)> = conn
        .exec_first("SELECT id, name FROM brz_widgets WHERE id = 'w1'", ())
        .await
        .expect("probe brz_widgets");
    assert_eq!(
        row,
        Some(("w1".to_string(), "alpha".to_string())),
        "table + data preserved despite missing index/FK"
    );
}
