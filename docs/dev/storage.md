# Storage

## Storage Implementations

The `Storage` trait (`crates/breez-sdk/core/src/persist/mod.rs`) has multiple implementations. **When adding new Storage functionality, all implementations must be updated.**

| Implementation | Location | Platform | DB |
|---|---|---|---|
| SQLite (Rust) | `crates/breez-sdk/core/src/persist/sqlite.rs` | Native (macOS, Linux, Windows) | SQLite |
| PostgreSQL (Rust) | `crates/breez-sdk/core/src/persist/postgres/storage.rs` | Server (feature-gated: `postgres`) | PostgreSQL |
| MySQL (Rust) | `crates/breez-sdk/core/src/persist/mysql/storage.rs` | Server (feature-gated: `mysql`) | MySQL |
| Web (JS) | `crates/breez-sdk/wasm/js/web-storage/index.js` | Browser (WASM) | IndexedDB |
| Node SQLite (JS) | `crates/breez-sdk/wasm/js/node-storage/index.cjs` | Node.js (WASM) | SQLite (`better-sqlite3`) |
| Node Postgres (JS) | `crates/breez-sdk/wasm/js/postgres-storage/index.cjs` | Node.js (WASM) | PostgreSQL (`pg`) |
| Node MySQL (JS) | `crates/breez-sdk/wasm/js/mysql-storage/index.cjs` | Node.js (WASM) | MySQL (`mysql2`) |

All implementations run the **same shared test suite** in `crates/breez-sdk/core/src/persist/tests.rs`. When modifying storage:

1. Update every implementation listed above
2. Add test coverage to the shared test suite (`tests.rs`)
3. Add calls to any new test functions in **each** implementation's test harness:
   - Rust SQLite: `crates/breez-sdk/core/src/persist/sqlite.rs` (test module at bottom)
   - Rust Postgres: `crates/breez-sdk/core/src/persist/postgres/storage.rs` (test module at bottom)
   - Rust MySQL: `crates/breez-sdk/core/src/persist/mysql/storage.rs` (test module at bottom)
   - Web: `crates/breez-sdk/wasm/src/persist/tests/web.rs`
   - Node SQLite: `crates/breez-sdk/wasm/src/persist/tests/node.rs`
   - Node Postgres: `crates/breez-sdk/wasm/src/persist/tests/postgres.rs`
   - Node MySQL: `crates/breez-sdk/wasm/src/persist/tests/mysql.rs`

JS implementations also have migration files (`migrations.cjs`) alongside their `index.cjs`.

The wallet's own stores follow the same pattern, each with a shared suite every
implementation runs: the tree store (`crates/spark/src/tree/tests.rs`), the token
store (`crates/spark/src/token/tests.rs`) and the session store
(`crates/spark/src/session_store/tests.rs`). `cargo xtask check-rules` lists the
harnesses of all four suites in `SHARED_SUITES` and fails when one of them skips a
shared test.

A reference model of the tree store (`crates/spark/src/tree/tests/model.rs`, test
code only) writes the traces in `crates/spark/src/tree/tests/model/traces.json`:
store calls with the result and leaf buckets the model expects after each one. Every
tree store, Rust and JS, replays them in the shared `test_model_traces`, and property
tests run fresh random traces on the in-memory and SQLite stores. After an intended
change to the model, rewrite the file with
`UPDATE_TREE_MODEL_TRACES=1 cargo test -p spark --lib tree::tests::model`;
`crates/spark/src/tree/tests/model/README.md` describes its format.

A refresh of the tree or token store keeps what was added after it started, so the
store compares the refresh's start with the times it stamps on rows. Both come from
the store's own clock, the server's for Postgres and MySQL: `set_leaves` and
`set_tokens_outputs` take a `StoreInstant`, which only the store's `now()` makes. A
new store implements `read_clock`, and a test takes its times from `store.now()`.

Each JS tree store also carries its own copy of the leaf selection in
`crates/spark/src/tree/select_helper.rs`. A change to one copy goes to all five:
`crates/spark/src/tree/select_helper/vectors.json` records what the Rust copy
selects, and `make wasm-js-test` checks that every JS copy selects the same. After
an intended change, rewrite the file with
`UPDATE_LEAF_SELECTION_VECTORS=1 cargo test -p spark --lib select_helper`.

## Postgres/MySQL `brz_` Naming Convention

All SDK-owned Postgres and MySQL schema identifiers (tables, indexes, and named constraints such as PKs and FKs) are prefixed with `brz_` (e.g. `brz_payments`, `brz_idx_payments_user_timestamp`, `brz_fk_token_outputs_metadata_user`). This isolates the SDK's schema from customer-managed tables sharing the same database.

**The SQLite tree store also uses the `brz_` prefix** (Rust `spark-sqlite` and the Node `better-sqlite3` store), for consistency with the other backends rather than out of necessity: its tables are already `tree`-named, which is what keeps them clear of the main storage's in the file they share. It does track its schema in a `brz_tree_schema_migrations` table rather than the file's `PRAGMA user_version`, which the main storage owns. The main SQLite storage's own tables and the browser **IndexedDB** stores are NOT prefixed: the main storage owns its file, and each IndexedDB database is per-origin isolated (the tree store there uses a separate `-tree` database).

When adding a new table, index, or named constraint to a Postgres/MySQL migration:
1. Use the `brz_` prefix in the `CREATE` statement and every query that references it.
2. Add the new identifier to the corresponding store's `SCHEMA_RENAMES` const so existing deployments upgrade cleanly. The const is consumed by `run_migrations(.., Some(&SCHEMA_RENAMES))` in `crates/spark-postgres/src/migrations.rs` / `crates/spark-mysql/src/migrations.rs`.
3. Mirror the same change in the WASM JS package's `migrations.cjs` (the `_applySchemaRenames` method).
