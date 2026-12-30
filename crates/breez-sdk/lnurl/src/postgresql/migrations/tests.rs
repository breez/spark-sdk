use spark_postgres::deadpool_postgres::{Client, Pool};

use super::{MIGRATIONS_TABLE, PREVIOUS_VERSIONS, migrations, run};
use crate::test_support::empty_test_pool;

/// Brings a schema to the state the previous runner left it in after
/// applying the first `count` migrations: the statements themselves, plus
/// its tracker table keyed by the file versions it really used.
async fn migrate_as_previous_runner(pool: &Pool, count: usize) {
    let client = pool.get().await.unwrap();
    create_previous_tracker(&client).await;

    for (i, statements) in migrations().iter().take(count).enumerate() {
        for statement in statements {
            client.execute(statement.as_str(), &[]).await.unwrap();
        }
        record_applied(&client, i, true).await;
    }
}

async fn create_previous_tracker(client: &Client) {
    client
        .execute(
            "CREATE TABLE _sqlx_migrations (
                     version        BIGINT PRIMARY KEY,
                     description    TEXT NOT NULL,
                     installed_on   TIMESTAMPTZ NOT NULL DEFAULT now(),
                     success        BOOLEAN NOT NULL,
                     checksum       BYTEA NOT NULL,
                     execution_time BIGINT NOT NULL
                 )",
            &[],
        )
        .await
        .unwrap();
}

/// Records migration `i` under the file version it shipped with.
async fn record_applied(client: &Client, i: usize, success: bool) {
    record_version(client, PREVIOUS_VERSIONS[i], success).await;
}

async fn record_version(client: &Client, version: i64, success: bool) {
    client
        .execute(
            "INSERT INTO _sqlx_migrations
                     (version, description, success, checksum, execution_time)
                 VALUES ($1, 'test', $2, '\\x00'::bytea, 0)",
            &[&version, &success],
        )
        .await
        .unwrap();
}

async fn applied_versions(pool: &Pool) -> Vec<i32> {
    pool.get()
        .await
        .unwrap()
        .query(
            &format!("SELECT version FROM {MIGRATIONS_TABLE} ORDER BY version"),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn table_exists(pool: &Pool, table: &str) -> bool {
    pool.get()
        .await
        .unwrap()
        .query_one(
            "SELECT EXISTS (
                     SELECT 1 FROM information_schema.tables
                     WHERE table_schema = current_schema() AND table_name = $1
                 )",
            &[&table],
        )
        .await
        .unwrap()
        .get(0)
}

fn all_versions() -> Vec<i32> {
    (1..=i32::try_from(migrations().len()).unwrap()).collect()
}

/// `_sqlx_migrations` is sqlx's hardcoded table name, so a schema an
/// unrelated application migrated with sqlx carries one. Adopting its count
/// would leave us running against a schema with no lnurl tables in it.
#[tokio::test]
async fn a_foreign_tracker_is_not_adopted() {
    let pool = empty_test_pool().await;
    {
        let client = pool.get().await.unwrap();
        create_previous_tracker(&client).await;
        for version in [20_240_101_i64, 20_240_202, 20_240_303] {
            record_version(&client, version, true).await;
        }
    }

    run(&pool)
        .await
        .expect("migrate alongside a foreign tracker");

    assert_eq!(applied_versions(&pool).await, all_versions());
    assert!(table_exists(&pool, "domain_attribution").await);
}

/// A schema holding our tables and somebody else's, sharing the one tracker
/// sqlx gives them both. Only our own versions may be counted: the foreign
/// rows would otherwise inflate the prefix and skip migrations that never
/// ran.
#[tokio::test]
async fn a_shared_tracker_counts_only_our_versions() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, 6).await;
    {
        let client = pool.get().await.unwrap();
        for version in [20_240_101_i64, 20_240_202, 20_240_303, 20_270_101] {
            record_version(&client, version, true).await;
        }
    }
    assert!(!table_exists(&pool, "domain_attribution").await);

    run(&pool)
        .await
        .expect("resume alongside a foreign tracker");

    assert_eq!(applied_versions(&pool).await, all_versions());
    assert!(table_exists(&pool, "domain_attribution").await);
}

/// A version recorded past a gap means [`PREVIOUS_VERSIONS`] is not the
/// order these were applied in. Adopting the leading run would mark the
/// skipped one applied though its statements never ran, so startup fails
/// instead.
#[tokio::test]
async fn a_gap_in_the_recorded_versions_is_refused() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, 6).await;
    // Entry 7 never ran, so entry 8 cannot legitimately be recorded.
    record_applied(&pool.get().await.unwrap(), 7, true).await;

    let err = run(&pool)
        .await
        .expect_err("refuse an out-of-order tracker");

    assert!(
        format!("{err}").contains("PREVIOUS_VERSIONS"),
        "expected the order to be named, got {err}"
    );
    assert!(!table_exists(&pool, MIGRATIONS_TABLE).await);
}

/// Every version has to name a migration that is still in the list, or
/// adoption would record one no statement backs, and no two may name the
/// same one: a repeated version counts once and shortens every prefix past
/// it.
///
/// That the versions are in the order they were applied is not checkable
/// here, since the fixtures read the same list. It was established against
/// the original `.sql` files, and a database that contradicts it is refused
/// at startup rather than adopted (see [`applied_prefix_len`]).
#[test]
fn previous_versions_line_up_with_the_migrations() {
    assert!(
        PREVIOUS_VERSIONS.len() <= migrations().len(),
        "PREVIOUS_VERSIONS names {} migrations but only {} exist",
        PREVIOUS_VERSIONS.len(),
        migrations().len()
    );

    let distinct: std::collections::HashSet<i64> = PREVIOUS_VERSIONS.into_iter().collect();
    assert_eq!(
        distinct.len(),
        PREVIOUS_VERSIONS.len(),
        "PREVIOUS_VERSIONS repeats a version"
    );
}

/// Wipes the schema so one container can stand in for a series of
/// databases.
async fn reset_schema(pool: &Pool) {
    pool.get()
        .await
        .unwrap()
        .batch_execute("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
        .await
        .unwrap();
}

/// Every column and index in the schema, as a comparable fingerprint.
/// Recording a migration is not the same as having run it, so resuming is
/// checked against the schema itself rather than the tracker.
async fn schema_fingerprint(pool: &Pool) -> Vec<String> {
    let client = pool.get().await.unwrap();
    let mut out: Vec<String> = client
        .query(
            "SELECT table_name || '.' || column_name || ' ' || data_type || ' ' || is_nullable
                 FROM information_schema.columns
                 WHERE table_schema = current_schema()",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    out.extend(
        client
            .query(
                "SELECT indexdef FROM pg_indexes WHERE schemaname = current_schema()",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<_, String>(0)),
    );
    out.sort();
    out
}

/// Deployments are upgraded from wherever they happen to be, so every state
/// the previous runner could have left one in has to converge on the schema
/// a fresh database gets. Includes 0, where the tracker exists but holds
/// nothing, and the full list, where there is nothing left to apply.
#[tokio::test]
async fn every_partial_state_converges() {
    let pool = empty_test_pool().await;

    reset_schema(&pool).await;
    run(&pool).await.expect("migrate a fresh database");
    let expected = schema_fingerprint(&pool).await;

    for count in 0..=PREVIOUS_VERSIONS.len() {
        reset_schema(&pool).await;
        migrate_as_previous_runner(&pool, count).await;

        run(&pool)
            .await
            .unwrap_or_else(|e| panic!("resume a database left at {count}: {e}"));

        assert_eq!(
            applied_versions(&pool).await,
            all_versions(),
            "a database left at {count} must end fully migrated"
        );
        // The previous tracker is left in place for a rollback, so it is
        // not part of the comparison.
        let actual: Vec<String> = schema_fingerprint(&pool)
            .await
            .into_iter()
            .filter(|item| !item.contains("_sqlx_migrations"))
            .collect();
        assert_eq!(
            actual, expected,
            "a database left at {count} must end with a fresh database's schema"
        );
    }
}

/// An invoice from before the server stored the address it was requested
/// for was requested on its `domain`. It gets the name its user holds
/// there, and stays without one when no user matches.
#[tokio::test]
async fn existing_invoices_get_the_address_of_their_user() {
    let pool = empty_test_pool().await;
    let before_addresses = migrations()
        .iter()
        .position(|statements| {
            statements
                .iter()
                .any(|s| s.contains("ADD COLUMN actual_domain"))
        })
        .unwrap();
    spark_postgres::run_migrations(
        &pool,
        MIGRATIONS_TABLE,
        &migrations()[..before_addresses],
        None,
    )
    .await
    .expect("migrate up to the address columns");
    let client = pool.get().await.unwrap();
    client
        .batch_execute(
            "INSERT INTO users (domain, pubkey, name, description, updated_at)
                 VALUES ('paid.com', 'pk1', 'alice', '', 0);
                 INSERT INTO invoices
                     (payment_hash, user_pubkey, invoice, invoice_expiry, created_at, updated_at, domain)
                 VALUES ('same-domain', 'pk1', 'lnbc1', 0, 0, 0, 'paid.com'),
                        ('other-domain', 'pk1', 'lnbc1', 0, 0, 0, 'other.com'),
                        ('other-user', 'pk2', 'lnbc1', 0, 0, 0, 'paid.com'),
                        ('no-domain', 'pk1', 'lnbc1', 0, 0, 0, NULL);",
        )
        .await
        .unwrap();

    run(&pool).await.expect("add the address columns");

    let addresses: Vec<(String, Option<String>, Option<String>)> = client
        .query(
            "SELECT payment_hash, username, actual_domain FROM invoices ORDER BY payment_hash",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let address = |payment_hash: &str, username: Option<&str>, domain: Option<&str>| {
        (
            payment_hash.to_string(),
            username.map(str::to_string),
            domain.map(str::to_string),
        )
    };
    assert_eq!(
        addresses,
        [
            address("no-domain", None, None),
            address("other-domain", None, Some("other.com")),
            address("other-user", None, Some("paid.com")),
            address("same-domain", Some("alice"), Some("paid.com")),
        ]
    );
}

#[tokio::test]
async fn fresh_database_applies_every_migration() {
    let pool = empty_test_pool().await;

    run(&pool).await.expect("migrate fresh database");

    assert_eq!(applied_versions(&pool).await, all_versions());
    assert!(table_exists(&pool, "domain_attribution").await);
}

#[tokio::test]
async fn fully_migrated_database_reruns_nothing() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, PREVIOUS_VERSIONS.len()).await;

    // Re-running migration 1 would fail: `users` already exists.
    run(&pool).await.expect("adopt migrated database");

    assert_eq!(applied_versions(&pool).await, all_versions());
}

#[tokio::test]
async fn partially_migrated_database_applies_the_rest() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, 6).await;
    assert!(!table_exists(&pool, "domain_attribution").await);

    run(&pool).await.expect("resume migrated database");

    assert_eq!(applied_versions(&pool).await, all_versions());
    assert!(table_exists(&pool, "domain_attribution").await);
}

#[tokio::test]
async fn adoption_is_idempotent() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, PREVIOUS_VERSIONS.len()).await;

    run(&pool).await.expect("first run");
    run(&pool).await.expect("second run");

    assert_eq!(applied_versions(&pool).await, all_versions());
}

/// A tracker carrying versions past the last one this server ever shipped
/// as a file must not record migrations no statement backs: those would
/// mark later ones as already applied and skip them forever.
#[tokio::test]
async fn adoption_is_bounded_by_the_known_versions() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, PREVIOUS_VERSIONS.len()).await;
    let client = pool.get().await.unwrap();
    for version in [20_270_101_i64, 20_270_202, 20_270_303] {
        record_version(&client, version, true).await;
    }

    run(&pool).await.expect("adopt over-long tracker");

    assert_eq!(applied_versions(&pool).await, all_versions());
}

/// A migration the previous runner recorded as failed never reached the
/// database, so it has to be applied rather than adopted.
#[tokio::test]
async fn failed_migration_is_not_adopted() {
    let pool = empty_test_pool().await;
    migrate_as_previous_runner(&pool, 5).await;
    record_applied(&pool.get().await.unwrap(), 5, false).await;

    run(&pool).await.expect("apply the failed migration");

    assert_eq!(applied_versions(&pool).await, all_versions());
    assert!(table_exists(&pool, "invoices").await);
}
