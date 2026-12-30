use super::*;
use crate::config::PostgresStorageConfig;
use crate::pool::create_pool;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;

/// End-to-end rename: tables, indexes, PK constraint, and migrations
/// tracker all move from legacy to `brz_*` with seed data preserved.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_bootstrap_rename_upgrades_legacy_schema() {
    let container: ContainerAsync<Postgres> = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let pool = create_pool(&PostgresStorageConfig::with_defaults(format!(
        "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
    )))
    .expect("Failed to create pool");

    // Pre-populate the schema as a pre-prefix deployment would have it:
    // legacy table + legacy index + legacy migrations tracker with a
    // recorded version, all unprefixed. Seed a data row that must survive
    // the rename.
    {
        let client = pool.get().await.expect("get_conn");
        client
            .batch_execute(
                "CREATE TABLE widgets (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                     CREATE INDEX idx_widgets_name ON widgets(name);
                     INSERT INTO widgets (id, name) VALUES ('w1', 'alpha');
                     CREATE TABLE legacy_widget_migrations (
                         version INTEGER PRIMARY KEY,
                         applied_at TIMESTAMPTZ DEFAULT NOW()
                     );
                     INSERT INTO legacy_widget_migrations (version) VALUES (1);",
            )
            .await
            .expect("seed legacy schema");
    }

    let renames = SchemaRenames {
        old_migrations_table: "legacy_widget_migrations",
        new_migrations_table: "brz_widget_migrations",
        tables: &[("widgets", "brz_widgets")],
        indexes: &[("idx_widgets_name", "brz_idx_widgets_name")],
        constraints: &[("brz_widgets", "widgets_pkey", "brz_widgets_pkey")],
    };

    // run_migrations with an empty migration list: we're only exercising
    // the rename block and the migrations-table-version round-trip.
    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("rename should succeed");

    let client = pool.get().await.expect("get_conn");

    let new_table_exists: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM information_schema.tables
                                WHERE table_schema = current_schema()
                                  AND table_name = 'brz_widgets')",
            &[],
        )
        .await
        .expect("probe brz_widgets")
        .get(0);
    assert!(new_table_exists, "brz_widgets must exist after rename");

    let old_table_exists: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM information_schema.tables
                                WHERE table_schema = current_schema()
                                  AND table_name = 'widgets')",
            &[],
        )
        .await
        .expect("probe widgets")
        .get(0);
    assert!(!old_table_exists, "legacy widgets table must be gone");

    let row = client
        .query_one("SELECT id, name FROM brz_widgets WHERE id = 'w1'", &[])
        .await
        .expect("seed row preserved");
    let id: String = row.get(0);
    let name: String = row.get(1);
    assert_eq!(id, "w1");
    assert_eq!(name, "alpha", "seed data must survive the rename");

    let new_index_exists: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_indexes
                                WHERE schemaname = current_schema()
                                  AND indexname = 'brz_idx_widgets_name')",
            &[],
        )
        .await
        .expect("probe brz index")
        .get(0);
    assert!(new_index_exists, "brz_idx_widgets_name must exist");

    let new_pk_exists: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM information_schema.table_constraints
                                WHERE table_schema = current_schema()
                                  AND table_name = 'brz_widgets'
                                  AND constraint_name = 'brz_widgets_pkey')",
            &[],
        )
        .await
        .expect("probe brz pk")
        .get(0);
    assert!(new_pk_exists, "PK constraint must be renamed");

    let version: i32 = client
        .query_one("SELECT MAX(version) FROM brz_widget_migrations", &[])
        .await
        .expect("probe canary table")
        .get(0);
    assert_eq!(version, 1, "migrations tracker version row must survive");

    // Re-running must be a no-op (canary is gone now, returns early).
    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("re-run should be idempotent");
}

/// Rename must skip listed objects that don't exist (partial pre-prefix
/// schema, e.g. a customer at an older migration version).
#[tokio::test]
async fn test_bootstrap_rename_tolerates_missing_objects() {
    let container: ContainerAsync<Postgres> = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let pool = create_pool(&PostgresStorageConfig::with_defaults(format!(
        "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
    )))
    .expect("Failed to create pool");

    // Pre-populate ONLY the canary + the table: no index, no PK
    // constraint name. The rename map below lists an index and a
    // constraint that don't exist.
    {
        let client = pool.get().await.expect("get_conn");
        client
            .batch_execute(
                "CREATE TABLE widgets (id TEXT, name TEXT NOT NULL);
                     INSERT INTO widgets (id, name) VALUES ('w1', 'alpha');
                     CREATE TABLE legacy_widget_migrations (
                         version INTEGER PRIMARY KEY,
                         applied_at TIMESTAMPTZ DEFAULT NOW()
                     );
                     INSERT INTO legacy_widget_migrations (version) VALUES (1);",
            )
            .await
            .expect("seed partial legacy schema");
    }

    let renames = SchemaRenames {
        old_migrations_table: "legacy_widget_migrations",
        new_migrations_table: "brz_widget_migrations",
        tables: &[("widgets", "brz_widgets")],
        indexes: &[("idx_widgets_missing", "brz_idx_widgets_missing")],
        constraints: &[(
            "brz_widgets",
            "widgets_missing_constraint",
            "brz_widgets_missing_constraint",
        )],
    };

    run_migrations(&pool, "brz_widget_migrations", &[], Some(&renames))
        .await
        .expect("rename must skip missing objects without erroring");

    let client = pool.get().await.expect("get_conn");
    let row: Option<(String, String)> = client
        .query_opt("SELECT id, name FROM brz_widgets WHERE id = 'w1'", &[])
        .await
        .expect("probe brz_widgets")
        .map(|r| (r.get(0), r.get(1)));
    assert_eq!(
        row,
        Some(("w1".to_string(), "alpha".to_string())),
        "table + data preserved despite missing index/constraint"
    );
}
