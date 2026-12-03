//! `PostgreSQL`-backed implementation of the `TreeStore` trait.
//!
//! This module provides a persistent tree store backed by `PostgreSQL`,
//! suitable for server-side or multi-instance deployments where
//! in-memory storage is insufficient.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use platform_utils::time::{Instant, SystemTime};

use bitcoin::secp256k1::PublicKey;
use deadpool_postgres::Pool;
use macros::async_trait;
use spark_wallet::{
    LeafLike, LeafPedigree, LeafSelection, Leaves, LeavesReservation, LeavesReservationId,
    ReservationPurpose, ReserveResult, TargetAmounts, TreeNode, TreeNodeId, TreeNodeStatus,
    TreeServiceError, TreeStore, VerifiedLeafKeys, assemble_exit_chains, copies_differ,
    select_leaves_by_minimum_amount, select_leaves_by_target_amounts,
};
use tokio::sync::watch;
use tracing::{debug, info, trace};
use uuid::Uuid;

use crate::advisory_lock::identity_lock_key;
use crate::config::PostgresStorageConfig;
use crate::error::PostgresError;
use crate::migrations::{SchemaRenames, run_migrations};
use crate::pool::create_pool;

/// Name of the schema migrations table for `PostgresTreeStore`.
const TREE_MIGRATIONS_TABLE: &str = "brz_tree_schema_migrations";

/// Pre-prefix rename map for upgrading tree-store deployments.
const SCHEMA_RENAMES: SchemaRenames<'static> = SchemaRenames {
    old_migrations_table: "tree_schema_migrations",
    new_migrations_table: TREE_MIGRATIONS_TABLE,
    tables: &[
        ("tree_reservations", "brz_tree_reservations"),
        ("tree_leaves", "brz_tree_leaves"),
        ("tree_spent_leaves", "brz_tree_spent_leaves"),
        ("tree_swap_status", "brz_tree_swap_status"),
    ],
    indexes: &[
        // Post-multi-tenant indexes.
        (
            "idx_tree_leaves_user_available",
            "brz_idx_tree_leaves_user_available",
        ),
        (
            "idx_tree_leaves_user_reservation",
            "brz_idx_tree_leaves_user_reservation",
        ),
        (
            "idx_tree_leaves_user_added_at",
            "brz_idx_tree_leaves_user_added_at",
        ),
        // Pre-multi-tenant indexes (dropped by the multi-tenant migration).
        ("idx_tree_leaves_available", "brz_idx_tree_leaves_available"),
        (
            "idx_tree_leaves_reservation",
            "brz_idx_tree_leaves_reservation",
        ),
        ("idx_tree_leaves_added_at", "brz_idx_tree_leaves_added_at"),
    ],
    constraints: &[
        (
            "brz_tree_reservations",
            "tree_reservations_pkey",
            "brz_tree_reservations_pkey",
        ),
        (
            "brz_tree_leaves",
            "tree_leaves_pkey",
            "brz_tree_leaves_pkey",
        ),
        (
            "brz_tree_leaves",
            "tree_leaves_user_id_reservation_id_fkey",
            "brz_tree_leaves_user_id_reservation_id_fkey",
        ),
        // Pre-multi-tenant FK (single-column). Rename so the post-tenant
        // migration's `DROP CONSTRAINT IF EXISTS brz_*_fkey` finds it.
        (
            "brz_tree_leaves",
            "tree_leaves_reservation_id_fkey",
            "brz_tree_leaves_reservation_id_fkey",
        ),
        (
            "brz_tree_spent_leaves",
            "tree_spent_leaves_pkey",
            "brz_tree_spent_leaves_pkey",
        ),
        (
            "brz_tree_swap_status",
            "tree_swap_status_pkey",
            "brz_tree_swap_status_pkey",
        ),
    ],
};

/// Lightweight `(id, value)` pair used by `try_reserve_leaves` to run the
/// selection algorithm without pulling each leaf's full `data` JSON.
#[derive(Clone)]
struct SlimLeaf {
    id: String,
    value: u64,
}

impl LeafLike for SlimLeaf {
    type Id = String;
    fn leaf_id(&self) -> &Self::Id {
        &self.id
    }
    fn leaf_value(&self) -> u64 {
        self.value
    }
}

/// Domain prefix mixed into the per-tenant advisory lock hash so the tree
/// store's locks never collide with the token store's, even when two tenants
/// share a database.
const TREE_STORE_LOCK_PREFIX: &[u8] = b"breez-spark-sdk:tree:";

/// Default timeout for reservations. Reservations older than this are considered stale
/// and will be cleaned up during `set_leaves()` to release leaves locked by crashed clients.
const DEFAULT_RESERVATION_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const SPENT_MARKER_CLEANUP_THRESHOLD_MS: i64 = 5 * 60 * 1000; // 5 minutes

/// Leaves per `INSERT` when upserting a refreshed leaf set.
///
/// A wallet can hold six figures of leaves, and each one serializes to a JSON
/// blob carrying up to five transactions. Building that as a single statement
/// materializes the whole set as `serde_json::Value` plus its encoded form,
/// which is the largest allocation in a refresh and lands at its very end.
const LEAF_UPSERT_CHUNK_SIZE: usize = 1_000;

/// Slim projection of selection candidates: id + value only.
/// Includes all leaves with value <= `$2` (covers exact-match +
/// minimum-amount accumulators) plus the smallest leaf with value >
/// `$2` (covers the minimum-amount fallback case where one larger
/// leaf is sufficient). `$1` is the user id.
const SLIM_LEAF_CANDIDATES_SQL: &str = r"
    SELECT id, value
    FROM brz_tree_leaves
    WHERE user_id = $1
      AND status = 'Available'
      AND is_missing_from_operators = FALSE
      AND reservation_id IS NULL
      AND (
        value <= $2
        OR id = (
          SELECT id FROM brz_tree_leaves
          WHERE user_id = $1
            AND status = 'Available'
            AND is_missing_from_operators = FALSE
            AND reservation_id IS NULL
            AND value > $2
          ORDER BY value
          LIMIT 1
        )
      )
";

/// `PostgreSQL`-backed tree store implementation.
///
/// This implementation uses database-level concurrency control (row locking)
/// to safely handle concurrent operations, making it suitable for multi-instance
/// deployments. Each instance is scoped to a single tenant identity so that
/// multiple tenants can share one Postgres database without cross-pollinating
/// tree state.
pub struct PostgresTreeStore {
    pool: Pool,
    /// 33-byte secp256k1 compressed pubkey identifying this tenant. All reads
    /// and writes are filtered by `user_id = self.identity`.
    identity: Vec<u8>,
    /// Stable per-tenant 64-bit advisory lock key derived from `identity`.
    /// Passed to the single-arg form `pg_advisory_xact_lock(bigint)` so two
    /// tenants don't serialize on each other's writes.
    lock_key: i64,
    /// How long a reservation may exist before `set_leaves` treats it as stale and
    /// releases it. `None` means reservations are never released this way.
    reservation_timeout: Option<Duration>,
    balance_changed_tx: Arc<watch::Sender<()>>,
    balance_changed_rx: watch::Receiver<()>,
}

/// Builds the multi-tenant scoping migration for the tree store. The literal
/// `identity` hex is inlined as a BYTEA literal (safe — typed pubkey bytes,
/// character set restricted to `[0-9a-f]{66}`).
fn tree_store_multi_tenant_migration(identity: &[u8]) -> Vec<String> {
    let id_hex = hex::encode(identity);
    let id_lit = format!("'\\x{id_hex}'::bytea");

    vec![
        // brz_tree_leaves: drop the old single-column FK to brz_tree_reservations(id)
        // FIRST, before we touch the brz_tree_reservations PK it depends on.
        "ALTER TABLE brz_tree_leaves DROP CONSTRAINT IF EXISTS brz_tree_leaves_reservation_id_fkey"
            .to_string(),
        // brz_tree_reservations: scope by user_id.
        "ALTER TABLE brz_tree_reservations ADD COLUMN user_id BYTEA".to_string(),
        format!("UPDATE brz_tree_reservations SET user_id = {id_lit}"),
        "ALTER TABLE brz_tree_reservations \
         ALTER COLUMN user_id SET NOT NULL, \
         DROP CONSTRAINT IF EXISTS brz_tree_reservations_pkey, \
         ADD PRIMARY KEY (user_id, id)"
            .to_string(),
        // brz_tree_leaves: add user_id, rekey, and re-add the composite FK to the
        // new brz_tree_reservations PK.
        "ALTER TABLE brz_tree_leaves ADD COLUMN user_id BYTEA".to_string(),
        format!("UPDATE brz_tree_leaves SET user_id = {id_lit}"),
        // The composite FK uses NO ACTION (the default) instead of the previous
        // single-column `ON DELETE SET NULL`: PG-only column-list SET NULL is
        // PG15+, and a whole-row SET NULL would try to null `user_id` too.
        // Callers (`cleanup_stale_reservations`, `cancel_reservation`,
        // `finalize_reservation`) explicitly clear `reservation_id` before
        // deleting the parent reservation row.
        "ALTER TABLE brz_tree_leaves \
         ALTER COLUMN user_id SET NOT NULL, \
         DROP CONSTRAINT IF EXISTS brz_tree_leaves_pkey, \
         ADD PRIMARY KEY (user_id, id), \
         ADD FOREIGN KEY (user_id, reservation_id) \
            REFERENCES brz_tree_reservations(user_id, id)"
            .to_string(),
        "DROP INDEX IF EXISTS brz_idx_tree_leaves_available".to_string(),
        "DROP INDEX IF EXISTS brz_idx_tree_leaves_reservation".to_string(),
        "DROP INDEX IF EXISTS brz_idx_tree_leaves_added_at".to_string(),
        "CREATE INDEX brz_idx_tree_leaves_user_available \
         ON brz_tree_leaves(user_id, status, is_missing_from_operators) \
         WHERE status = 'Available' AND is_missing_from_operators = FALSE"
            .to_string(),
        "CREATE INDEX brz_idx_tree_leaves_user_reservation \
         ON brz_tree_leaves(user_id, reservation_id) \
         WHERE reservation_id IS NOT NULL"
            .to_string(),
        "CREATE INDEX brz_idx_tree_leaves_user_added_at ON brz_tree_leaves(user_id, added_at)"
            .to_string(),
        // brz_tree_spent_leaves: scope by user_id.
        "ALTER TABLE brz_tree_spent_leaves ADD COLUMN user_id BYTEA".to_string(),
        format!("UPDATE brz_tree_spent_leaves SET user_id = {id_lit}"),
        "ALTER TABLE brz_tree_spent_leaves \
         ALTER COLUMN user_id SET NOT NULL, \
         DROP CONSTRAINT IF EXISTS brz_tree_spent_leaves_pkey, \
         ADD PRIMARY KEY (user_id, leaf_id)"
            .to_string(),
        // brz_tree_swap_status was a singleton (PK id=1, CHECK id=1). Drop the id
        // column (CASCADE removes both PK and CHECK), then re-key by user_id so
        // each tenant has its own swap-status row.
        "ALTER TABLE brz_tree_swap_status DROP COLUMN id CASCADE".to_string(),
        "ALTER TABLE brz_tree_swap_status ADD COLUMN user_id BYTEA".to_string(),
        format!("UPDATE brz_tree_swap_status SET user_id = {id_lit}"),
        "ALTER TABLE brz_tree_swap_status \
         ALTER COLUMN user_id SET NOT NULL, \
         ADD PRIMARY KEY (user_id)"
            .to_string(),
    ]
}

#[async_trait]
impl TreeStore for PostgresTreeStore {
    async fn add_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError> {
        self.add_leaves_inner(leaves, false).await
    }

    async fn add_received_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError> {
        self.add_leaves_inner(leaves, true).await
    }

    async fn store_ancestors(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        if pedigrees.is_empty() {
            return Ok(());
        }

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;
        // Serialize with set_leaves/finalize_reservation: without the lock, their
        // GC could run concurrently and delete the ancestor rows this call just wrote.
        self.acquire_write_lock(&tx).await?;

        // A leaf can be spent between its chain being resolved and this write, and a
        // chain is only ever removed with its leaf. Writing one for a leaf that is
        // already gone would leave it behind for good.
        let stored = self.existing_leaf_ids(&tx, pedigrees).await?;
        let live: Vec<LeafPedigree> = pedigrees
            .iter()
            .filter(|pedigree| stored.contains(&pedigree.leaf.id.to_string()))
            .cloned()
            .collect();
        self.upsert_pedigree_ancestors(&tx, &live, None).await?;

        tx.commit().await.map_err(map_err)?;
        Ok(())
    }

    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;
        let rows = client
            .query(
                r"
                -- A stored chain runs from its leaf's parent to a root, so a leaf
                -- whose chain holds the parent it has now is exitable. The join
                -- binds all three primary key columns, making it one index probe
                -- per leaf. A leaf that is itself a root needs no chain.
                SELECT l.id
                FROM brz_tree_leaves l
                LEFT JOIN brz_tree_ancestors link
                  ON link.user_id = l.user_id AND link.leaf_id = l.id
                     AND link.id = l.parent_node_id
                WHERE l.user_id = $1
                  AND l.parent_node_id IS NOT NULL
                  AND link.leaf_id IS NULL
                ",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;
        rows.into_iter()
            .map(|row| {
                let id: String = row.get(0);
                TreeNodeId::from_str(&id).map_err(TreeServiceError::Generic)
            })
            .collect()
    }

    async fn get_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError> {
        if leaf_ids.is_empty() {
            return Ok(Vec::new());
        }
        let client = self.pool.get().await.map_err(map_err)?;
        // One query loads each requested leaf's own row plus its ancestor rows,
        // both tagged by the owning leaf id (a leaf's own row is tagged with its
        // own id). Grouping by that tag below keeps each leaf's node set separate,
        // so a node id shared by several leaves cannot cross-contaminate another
        // leaf's chain with a status or parent it doesn't itself hold.
        let ids: Vec<String> = leaf_ids.iter().map(ToString::to_string).collect();
        let rows = client
            .query(
                r"
                SELECT leaf_id, data FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)
                UNION ALL
                SELECT id, data FROM brz_tree_leaves WHERE user_id = $1 AND id = ANY($2)
                ",
                &[&self.identity, &ids],
            )
            .await
            .map_err(map_err)?;

        let mut by_leaf: HashMap<TreeNodeId, HashMap<TreeNodeId, TreeNode>> = HashMap::new();
        for row in rows {
            let leaf_id: String = row.get(0);
            let leaf_id = TreeNodeId::from_str(&leaf_id).map_err(TreeServiceError::Generic)?;
            let node = Self::deserialize_node(row.get(1))?;
            by_leaf
                .entry(leaf_id)
                .or_default()
                .insert(node.id.clone(), node);
        }

        Ok(leaf_ids
            .iter()
            .filter_map(|id| {
                let nodes = by_leaf.get(id)?;
                assemble_exit_chains(nodes, std::slice::from_ref(id)).pop()
            })
            .collect())
    }

    async fn get_available_balance(&self) -> Result<u64, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;
        let row = client
            .query_one(
                r"
                SELECT COALESCE(SUM(l.value), 0)::bigint AS balance
                FROM brz_tree_leaves l
                LEFT JOIN brz_tree_reservations r
                  ON l.reservation_id = r.id AND l.user_id = r.user_id
                WHERE l.user_id = $1
                  AND (
                    (l.reservation_id IS NULL AND l.status = 'Available')
                    OR r.purpose = 'Swap'
                  )
                ",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;
        let balance: i64 = row.get("balance");
        Ok(u64::try_from(balance).unwrap_or(0))
    }

    async fn get_verified_leaf_keys(
        &self,
    ) -> Result<HashMap<TreeNodeId, VerifiedLeafKeys>, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;

        // Project just the two pubkeys straight out of the JSON, skipping the
        // per-leaf `data` blob (up to five transactions). Every stored leaf
        // passed the ownership check on its way in, whatever its status, so all
        // of them are projected: see `verified_leaf_keys_from_leaves`.
        let rows = client
            .query(
                r"
                SELECT l.id AS id,
                       l.verifying_public_key AS verifying,
                       l.signing_public_key AS keyshare
                FROM brz_tree_leaves l
                LEFT JOIN brz_tree_reservations r
                  ON l.reservation_id = r.id AND l.user_id = r.user_id
                WHERE l.user_id = $1
                ",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;

        let mut keys = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.get("id");
            // A valid node always carries both pubkeys; treat a missing one as a
            // non-verified leaf (skip) rather than failing the whole refresh.
            let (Some(verifying), Some(keyshare)): (Option<String>, Option<String>) =
                (row.get("verifying"), row.get("keyshare"))
            else {
                continue;
            };
            keys.insert(
                TreeNodeId::from_str(&id).map_err(TreeServiceError::Generic)?,
                VerifiedLeafKeys {
                    verifying_public_key: PublicKey::from_str(&verifying).map_err(map_err)?,
                    signing_keyshare_public_key: PublicKey::from_str(&keyshare).map_err(map_err)?,
                },
            );
        }
        Ok(keys)
    }

    async fn get_leaves(&self) -> Result<Leaves, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;

        let rows = client
            .query(
                r"
                SELECT l.id, l.status, l.is_missing_from_operators, l.data,
                       l.reservation_id, r.purpose
                FROM brz_tree_leaves l
                LEFT JOIN brz_tree_reservations r
                  ON l.reservation_id = r.id AND l.user_id = r.user_id
                WHERE l.user_id = $1
                ",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;

        let mut available = Vec::new();
        let mut not_available = Vec::new();
        let mut available_missing_from_operators = Vec::new();
        let mut reserved_for_payment = Vec::new();
        let mut reserved_for_swap = Vec::new();

        for row in rows {
            let data: serde_json::Value = row.get("data");
            let node = Self::deserialize_node(data)?;
            let is_missing: bool = row.get("is_missing_from_operators");
            let purpose: Option<String> = row.get("purpose");

            let spendable = node.status == TreeNodeStatus::Available;

            if let Some(purpose_str) = purpose {
                match purpose_str
                    .parse::<ReservationPurpose>()
                    .map_err(TreeServiceError::Generic)?
                {
                    ReservationPurpose::Payment => reserved_for_payment.push(node),
                    ReservationPurpose::Swap => reserved_for_swap.push(node),
                }
            } else if !spendable {
                not_available.push(node);
            } else if is_missing {
                available_missing_from_operators.push(node);
            } else {
                available.push(node);
            }
        }

        Ok(Leaves {
            available,
            not_available,
            available_missing_from_operators,
            reserved_for_payment,
            reserved_for_swap,
        })
    }

    async fn get_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let statuses: Vec<String> = statuses.iter().map(ToString::to_string).collect();
        let client = self.pool.get().await.map_err(map_err)?;
        let rows = client
            .query(
                "SELECT data FROM brz_tree_leaves WHERE user_id = $1 AND status = ANY($2)",
                &[&self.identity, &statuses],
            )
            .await
            .map_err(map_err)?;
        rows.into_iter()
            .map(|row| Self::deserialize_node(row.get(0)))
            .collect()
    }

    async fn set_leaves(
        &self,
        leaves: &[TreeNode],
        missing_operators_leaves: &[TreeNode],
        refresh_started_at: SystemTime,
    ) -> Result<(), TreeServiceError> {
        // Convert SystemTime to chrono for PostgreSQL
        let refresh_timestamp: chrono::DateTime<chrono::Utc> = refresh_started_at.into();

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;

        // Acquire advisory lock to prevent deadlocks with concurrent operations
        self.acquire_write_lock(&tx).await?;

        // Drop expired reservations BEFORE evaluating has_active_swap, otherwise a stale
        // Swap reservation (from a crashed client or a swap whose finalize/cancel never
        // ran) keeps has_active_swap true forever, which makes set_leaves early-return
        // and never reach the cleanup again. The reservation pins itself in place.
        self.cleanup_stale_reservations(&tx).await?;

        // Check if any swap reservation is currently active, or if a swap completed
        // after this refresh started (making the refresh data potentially inconsistent).
        let (has_active_swap, swap_completed_during_refresh): (bool, bool) = {
            let row = tx
                .query_one(
                    r"
                    SELECT
                        EXISTS(
                            SELECT 1 FROM brz_tree_reservations
                            WHERE user_id = $1 AND purpose = 'Swap'
                        ),
                        COALESCE(
                            (SELECT last_completed_at >= $2
                             FROM brz_tree_swap_status WHERE user_id = $1),
                            FALSE
                        )
                    ",
                    &[&self.identity, &refresh_timestamp],
                )
                .await
                .map_err(map_err)?;
            (row.get(0), row.get(1))
        };

        if has_active_swap || swap_completed_during_refresh {
            info!(
                "leaf_lifecycle set_leaves: SKIP active_swap={} swap_completed_during_refresh={} refresh_timestamp={:?}",
                has_active_swap, swap_completed_during_refresh, refresh_timestamp
            );
            // Skip the potentially-inconsistent refresh but commit the stale-
            // reservation cleanup, so every backend converges on the same state.
            tx.commit().await.map_err(map_err)?;
            return Ok(());
        }

        self.cleanup_spent_markers(&tx, refresh_timestamp).await?;

        let spent_ids: HashSet<String> = {
            let rows = tx
                .query(
                    "SELECT leaf_id FROM brz_tree_spent_leaves \
                     WHERE user_id = $1 AND spent_at >= $2",
                    &[&self.identity, &refresh_timestamp],
                )
                .await
                .map_err(map_err)?;
            rows.iter().map(|r| r.get(0)).collect()
        };
        info!(
            "leaf_lifecycle set_leaves: PROCEED refresh_timestamp={:?} active_spent_ids={} (ids={:?})",
            refresh_timestamp,
            spent_ids.len(),
            spent_ids
        );

        // Delete non-reserved leaves that were added BEFORE refresh started.
        // The advisory lock acquired at the start of this transaction prevents deadlocks.
        // Includes leaves released earlier in this transaction by cleanup_stale_reservations
        // (FK ON DELETE SET NULL) - those rows kept their old added_at, so they are
        // dropped here and re-fetched from the operator response in the upsert below.
        let deleted_ids: Vec<String> = tx
            .query(
                "DELETE FROM brz_tree_leaves \
                 WHERE user_id = $1 AND reservation_id IS NULL AND added_at < $2 \
                 RETURNING id",
                &[&self.identity, &refresh_timestamp],
            )
            .await
            .map_err(map_err)?
            .iter()
            .map(|row| row.get(0))
            .collect();

        // A chain is only ever removed with its leaf. A leaf the refresh reports
        // is re-inserted below, so only an id this refresh does not bring back is
        // truly gone: matching in Rust keeps the id set off the wire, and in the
        // steady state (nothing departed) there is no statement to run at all.
        let fresh_ids: HashSet<String> = leaves
            .iter()
            .chain(missing_operators_leaves.iter())
            .map(|leaf| leaf.id.to_string())
            .collect();
        let departed: Vec<String> = deleted_ids
            .into_iter()
            .filter(|id| !fresh_ids.contains(id))
            .collect();
        if !departed.is_empty() {
            tx.execute(
                "DELETE FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)",
                &[&self.identity, &departed],
            )
            .await
            .map_err(map_err)?;
        }

        // Upsert all leaves. batch_upsert_leaves handles spent filtering via skip_ids,
        // and its ON CONFLICT clause preserves reservation_id (not in the UPDATE SET list).
        // Reserved leaves are also immune to timestamp-based deletion (WHERE reservation_id IS NULL).
        self.batch_upsert_leaves(&tx, leaves.iter(), false, Some(&spent_ids))
            .await?;
        self.batch_upsert_leaves(&tx, missing_operators_leaves.iter(), true, Some(&spent_ids))
            .await?;

        tx.commit().await.map_err(map_err)?;
        self.notify_balance_change();
        Ok(())
    }

    async fn cancel_reservation(
        &self,
        id: &LeavesReservationId,
        leaves_to_keep: &[TreeNode],
    ) -> Result<(), TreeServiceError> {
        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;
        // Serialize with set_leaves/finalize_reservation: re-inserting the kept
        // leaves must not interleave with a concurrent refresh mutating the same
        // leaf and ancestor rows.
        self.acquire_write_lock(&tx).await?;
        // Return leaves_to_keep to the pool even when the reservation is already
        // gone (e.g. released by stale cleanup): dropping them here would lose the
        // leaves until the next refresh. The deletes below no-op in that case.
        let prior_leaf_ids: Vec<String> = tx
            .query(
                "SELECT id FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
                &[&self.identity, id],
            )
            .await
            .map_err(map_err)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let keep_ids: Vec<String> = leaves_to_keep.iter().map(|l| l.id.to_string()).collect();
        let dropped_ids: Vec<String> = prior_leaf_ids
            .iter()
            .filter(|id| !keep_ids.contains(id))
            .cloned()
            .collect();
        info!(
            "leaf_lifecycle cancel: reservation={} prior_leaves={:?} keeping={:?} dropping={:?}",
            id, prior_leaf_ids, keep_ids, dropped_ids
        );

        // A dropped leaf leaves the pool for good, so its ancestor rows go with
        // it; a kept leaf's ancestor rows are left untouched, having stayed in
        // the store the whole time it was reserved.
        if !dropped_ids.is_empty() {
            tx.execute(
                "DELETE FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)",
                &[&self.identity, &dropped_ids],
            )
            .await
            .map_err(map_err)?;
        }

        tx.execute(
            "DELETE FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
            &[&self.identity, id],
        )
        .await
        .map_err(map_err)?;

        let reservation_existed = tx
            .execute(
                "DELETE FROM brz_tree_reservations WHERE user_id = $1 AND id = $2",
                &[&self.identity, id],
            )
            .await
            .map_err(map_err)?
            > 0;

        // Only the leaves are re-inserted: their ancestors stayed in the ancestor
        // table the whole time they were reserved.
        let returned = leaves_to_keep
            .iter()
            .filter(|leaf| !reservation_existed || prior_leaf_ids.contains(&leaf.id.to_string()));
        self.batch_upsert_leaves(&tx, returned, false, None).await?;

        tx.commit().await.map_err(map_err)?;
        self.notify_balance_change();
        Ok(())
    }

    async fn finalize_reservation(
        &self,
        id: &LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError> {
        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;

        // Serialize against `set_leaves` so its `brz_tree_spent_leaves` snapshot
        // and the upsert that consumes it cannot interleave with this
        // transaction's spent-marker write — otherwise the snapshot would miss
        // our marker and the upsert would write the just-spent leaf back as
        // Available.
        self.acquire_write_lock(&tx).await?;

        // Check if reservation exists and get its purpose
        let reservation = tx
            .query_opt(
                "SELECT id, purpose FROM brz_tree_reservations WHERE user_id = $1 AND id = $2",
                &[&self.identity, id],
            )
            .await
            .map_err(map_err)?;

        let (is_swap, reserved_leaf_ids) = if let Some(row) = reservation {
            let is_swap = row.get::<_, String>("purpose") == "Swap";
            let leaf_ids: Vec<String> = tx
                .query(
                    "SELECT id FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
                    &[&self.identity, id],
                )
                .await
                .map_err(map_err)?
                .iter()
                .map(|r| r.get(0))
                .collect();
            (is_swap, leaf_ids)
        } else {
            (false, Vec::new())
        };

        info!(
            "leaf_lifecycle finalize: reservation={} is_swap={} marking_spent={:?} new_leaves={}",
            id,
            is_swap,
            reserved_leaf_ids,
            new_leaves.map_or(0, <[TreeNode]>::len)
        );
        self.batch_insert_spent_leaves(&tx, &reserved_leaf_ids)
            .await?;

        // The reserved leaves are permanently spent; their ancestor rows go
        // with them.
        tx.execute(
            "DELETE FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)",
            &[&self.identity, &reserved_leaf_ids],
        )
        .await
        .map_err(map_err)?;

        tx.execute(
            "DELETE FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
            &[&self.identity, id],
        )
        .await
        .map_err(map_err)?;

        tx.execute(
            "DELETE FROM brz_tree_reservations WHERE user_id = $1 AND id = $2",
            &[&self.identity, id],
        )
        .await
        .map_err(map_err)?;

        if let Some(new_leaves) = new_leaves {
            for l in new_leaves {
                trace!(
                    "leaf_lifecycle finalize: adding new leaf={} value={} reservation={}",
                    l.id, l.value, id
                );
            }
            self.batch_upsert_leaves(&tx, new_leaves.iter(), false, None)
                .await?;
        }

        // If this was a swap with new leaves, update last_completed_at.
        // This is used to detect if a refresh started before a swap finished,
        // which would cause stale data to be applied. UPSERT so a tenant
        // that joined after migration 3 (and thus has no row) gets one created.
        if is_swap && new_leaves.is_some() {
            tx.execute(
                "INSERT INTO brz_tree_swap_status (user_id, last_completed_at) \
                 VALUES ($1, NOW()) \
                 ON CONFLICT (user_id) DO UPDATE SET last_completed_at = EXCLUDED.last_completed_at",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;
        }

        tx.commit().await.map_err(map_err)?;
        trace!("Finalized reservation: {id}");
        self.notify_balance_change();
        Ok(())
    }

    #[allow(clippy::arithmetic_side_effects, clippy::too_many_lines)]
    async fn try_reserve_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
    ) -> Result<ReserveResult, TreeServiceError> {
        let total_start = Instant::now();
        let target_amount = target_amounts.map_or(0, TargetAmounts::total_sats);
        let max_target = Self::slim_max_target(target_amounts);
        let reservation_id = Uuid::now_v7().to_string();

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;

        // Acquire advisory lock to prevent deadlocks with concurrent operations
        self.acquire_write_lock(&tx).await?;

        // True total available across ALL eligible leaves — required for the
        // WaitForPending decision. Must NOT be derived from the prefiltered
        // slim set since the prefilter excludes big leaves.
        let total_row = tx
            .query_one(
                r"
                SELECT COALESCE(SUM(value), 0)::bigint AS total
                FROM brz_tree_leaves
                WHERE user_id = $1
                  AND status = 'Available'
                  AND is_missing_from_operators = FALSE
                  AND reservation_id IS NULL
                ",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;
        let available: u64 = u64::try_from(total_row.get::<_, i64>("total")).unwrap_or(0);

        let max_target_signed: i64 = i64::try_from(max_target).unwrap_or(i64::MAX);
        let slim_rows = tx
            .query(
                SLIM_LEAF_CANDIDATES_SQL,
                &[&self.identity, &max_target_signed],
            )
            .await
            .map_err(map_err)?;

        let slim: Vec<SlimLeaf> = slim_rows
            .iter()
            .map(|r| {
                let value = u64::try_from(r.get::<_, i64>("value")).unwrap_or(0);
                SlimLeaf {
                    id: r.get("id"),
                    value,
                }
            })
            .collect();

        // Calculate pending balance within the same transaction for consistency
        let pending = self.calculate_pending_balance(&tx).await?;

        // Try exact selection on the slim set — uses the same generic
        // `select_helper` algorithm as the in-memory store.
        let selected_exact = select_leaves_by_target_amounts(&slim, target_amounts);

        let result = match selected_exact {
            Ok(target_leaves) => {
                let selected_ids: Vec<String> = target_leaves
                    .amount_leaves
                    .iter()
                    .chain(target_leaves.fee_leaves.iter().flatten())
                    .map(|l| l.id.clone())
                    .collect();
                if selected_ids.is_empty() {
                    return Err(TreeServiceError::NonReservableLeaves);
                }
                let selected_leaves = self.resolve_full_leaves(&tx, &selected_ids).await?;
                self.create_reservation(&tx, &reservation_id, &selected_leaves, purpose, 0)
                    .await?;
                tx.commit().await.map_err(map_err)?;
                self.notify_balance_change();
                Ok(ReserveResult::Success(LeavesReservation::new(
                    selected_leaves,
                    reservation_id,
                )))
            }
            Err(_) if !exact_only => {
                if let Ok(Some(min_slim)) = select_leaves_by_minimum_amount(&slim, target_amount) {
                    let min_ids: Vec<String> = min_slim.iter().map(|l| l.id.clone()).collect();
                    let selected_leaves = self.resolve_full_leaves(&tx, &min_ids).await?;
                    let reserved_amount: u64 = selected_leaves.iter().map(|l| l.value).sum();
                    let pending_change = if reserved_amount > target_amount && target_amount > 0 {
                        reserved_amount - target_amount
                    } else {
                        0
                    };

                    self.create_reservation(
                        &tx,
                        &reservation_id,
                        &selected_leaves,
                        purpose,
                        pending_change,
                    )
                    .await?;
                    tx.commit().await.map_err(map_err)?;
                    self.notify_balance_change();
                    Ok(ReserveResult::Success(LeavesReservation::new(
                        selected_leaves,
                        reservation_id,
                    )))
                } else if available + pending >= target_amount {
                    Ok(ReserveResult::WaitForPending {
                        needed: target_amount,
                        available,
                        pending,
                    })
                } else {
                    Ok(ReserveResult::InsufficientFunds)
                }
            }
            Err(_) => {
                if available + pending >= target_amount {
                    Ok(ReserveResult::WaitForPending {
                        needed: target_amount,
                        available,
                        pending,
                    })
                } else {
                    Ok(ReserveResult::InsufficientFunds)
                }
            }
        };

        let outcome = match &result {
            Ok(ReserveResult::Success(r)) => format!("success(leaves={})", r.leaves.len()),
            Ok(ReserveResult::WaitForPending { .. }) => "waitForPending".to_string(),
            Ok(ReserveResult::InsufficientFunds) => "insufficientFunds".to_string(),
            Err(e) => format!("err({e:?})"),
        };
        info!(
            "PostgresTreeStore::try_reserve_leaves: {} (slim_candidates={}, max_target={}, exact_only={}, took {:?})",
            outcome,
            slim.len(),
            max_target,
            exact_only,
            total_start.elapsed()
        );
        result
    }

    async fn try_select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        let target_amount = target_amounts.map_or(0, TargetAmounts::total_sats);
        let max_target = Self::slim_max_target(target_amounts);
        let max_target_signed: i64 = i64::try_from(max_target).unwrap_or(i64::MAX);

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;

        let slim_rows = tx
            .query(
                SLIM_LEAF_CANDIDATES_SQL,
                &[&self.identity, &max_target_signed],
            )
            .await
            .map_err(map_err)?;

        let slim: Vec<SlimLeaf> = slim_rows
            .iter()
            .map(|r| {
                let value = u64::try_from(r.get::<_, i64>("value")).unwrap_or(0);
                SlimLeaf {
                    id: r.get("id"),
                    value,
                }
            })
            .collect();

        match select_leaves_by_target_amounts(&slim, target_amounts) {
            Ok(target_leaves) => {
                let selected_ids: Vec<String> = target_leaves
                    .amount_leaves
                    .iter()
                    .chain(target_leaves.fee_leaves.iter().flatten())
                    .map(|l| l.id.clone())
                    .collect();
                if selected_ids.is_empty() {
                    return Err(TreeServiceError::InsufficientFunds);
                }
                let selected_leaves = self.resolve_full_leaves(&tx, &selected_ids).await?;
                Ok(LeafSelection::Exact(selected_leaves))
            }
            Err(_) => {
                if let Ok(Some(min_slim)) = select_leaves_by_minimum_amount(&slim, target_amount) {
                    let min_ids: Vec<String> = min_slim.iter().map(|l| l.id.clone()).collect();
                    let selected_leaves = self.resolve_full_leaves(&tx, &min_ids).await?;
                    Ok(LeafSelection::SwapNeeded(selected_leaves))
                } else {
                    Err(TreeServiceError::InsufficientFunds)
                }
            }
        }
    }

    async fn try_reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        if leaf_ids.is_empty() {
            return Err(TreeServiceError::NonReservableLeaves);
        }
        let reservation_id = Uuid::now_v7().to_string();
        let ids: Vec<String> = leaf_ids.iter().map(ToString::to_string).collect();

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;
        self.acquire_write_lock(&tx).await?;

        // Every requested leaf must be available and unreserved; otherwise
        // reserve nothing (the transaction is dropped without commit).
        let available = tx
            .query(
                r"
                SELECT id FROM brz_tree_leaves
                WHERE user_id = $1
                  AND id = ANY($2)
                  AND status = 'Available'
                  AND is_missing_from_operators = FALSE
                  AND reservation_id IS NULL
                ",
                &[&self.identity, &ids],
            )
            .await
            .map_err(map_err)?;
        if available.len() != ids.len() {
            return Err(TreeServiceError::NonReservableLeaves);
        }

        let selected_leaves = self.resolve_full_leaves(&tx, &ids).await?;
        self.create_reservation(&tx, &reservation_id, &selected_leaves, purpose, 0)
            .await?;
        tx.commit().await.map_err(map_err)?;
        self.notify_balance_change();

        Ok(LeavesReservation::new(selected_leaves, reservation_id))
    }

    async fn now(&self) -> Result<SystemTime, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;
        let row = client
            .query_one("SELECT NOW()", &[])
            .await
            .map_err(map_err)?;
        let now: chrono::DateTime<chrono::Utc> = row.get(0);
        Ok(now.into())
    }

    fn subscribe_balance_changes(&self) -> watch::Receiver<()> {
        self.balance_changed_rx.clone()
    }

    async fn update_reservation(
        &self,
        reservation_id: &LeavesReservationId,
        reserved_leaves: &[TreeNode],
        change_leaves: &[TreeNode],
    ) -> Result<LeavesReservation, TreeServiceError> {
        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;
        // Serialize with set_leaves/finalize_reservation: this marks old reserved
        // leaves spent and upserts change leaves + ancestors, which must not race a
        // concurrent refresh's spent-check.
        self.acquire_write_lock(&tx).await?;

        let reservation = tx
            .query_opt(
                "SELECT id FROM brz_tree_reservations WHERE user_id = $1 AND id = $2",
                &[&self.identity, reservation_id],
            )
            .await
            .map_err(map_err)?;

        if reservation.is_none() {
            return Err(TreeServiceError::Generic(format!(
                "Reservation {reservation_id} not found"
            )));
        }

        // Get old reserved leaf IDs and mark them as spent (they were consumed by the swap)
        let old_reserved_leaf_ids: Vec<String> = {
            let rows = tx
                .query(
                    "SELECT id FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
                    &[&self.identity, reservation_id],
                )
                .await
                .map_err(map_err)?;
            rows.iter().map(|r| r.get(0)).collect()
        };

        // Mark old leaves as spent and delete them (they no longer exist after the swap)
        self.batch_insert_spent_leaves(&tx, &old_reserved_leaf_ids)
            .await?;
        // The old reserved leaves are permanently gone; their ancestor rows go
        // with them.
        tx.execute(
            "DELETE FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)",
            &[&self.identity, &old_reserved_leaf_ids],
        )
        .await
        .map_err(map_err)?;
        tx.execute(
            "DELETE FROM brz_tree_leaves WHERE user_id = $1 AND reservation_id = $2",
            &[&self.identity, reservation_id],
        )
        .await
        .map_err(map_err)?;

        // Batch upsert change leaves to available pool with fresh timestamp (race condition fix)
        self.batch_upsert_leaves(&tx, change_leaves.iter(), false, None)
            .await?;

        // Batch upsert reserved leaves with fresh timestamp
        self.batch_upsert_leaves(&tx, reserved_leaves.iter(), false, None)
            .await?;

        // Set reservation_id on reserved leaves
        let leaf_ids: Vec<String> = reserved_leaves.iter().map(|l| l.id.to_string()).collect();
        self.batch_set_reservation_id(&tx, reservation_id, &leaf_ids)
            .await?;

        // Clear pending change amount
        tx.execute(
            "UPDATE brz_tree_reservations SET pending_change_amount = 0 \
             WHERE user_id = $1 AND id = $2",
            &[&self.identity, reservation_id],
        )
        .await
        .map_err(map_err)?;

        tx.commit().await.map_err(map_err)?;

        trace!(
            "Updated reservation {}: reserved {} leaves, added {} change leaves",
            reservation_id,
            reserved_leaves.len(),
            change_leaves.len()
        );

        self.notify_balance_change();
        Ok(LeavesReservation::new(
            reserved_leaves.to_vec(),
            reservation_id.clone(),
        ))
    }
}

impl PostgresTreeStore {
    /// Creates a new `PostgresTreeStore` from a configuration.
    ///
    /// This creates its own connection pool and runs tree store migrations.
    /// `identity` is the 33-byte secp256k1 pubkey of the tenant.
    pub async fn from_config(
        config: PostgresStorageConfig,
        identity: &[u8],
    ) -> Result<Self, PostgresError> {
        let run_migration = config.run_migration;
        let pool = create_pool(&config)?;
        Self::from_pool(pool, identity, run_migration).await
    }

    /// Creates a new `PostgresTreeStore` from an existing connection pool.
    ///
    /// Useful when sharing a pool with other components (e.g., `PostgresStorage`).
    /// When `run_migration` is `false`, initialization trusts the existing
    /// schema and skips tree store migrations entirely.
    pub async fn from_pool(
        pool: Pool,
        identity: &[u8],
        run_migration: bool,
    ) -> Result<Self, PostgresError> {
        let (balance_changed_tx, balance_changed_rx) = watch::channel(());

        let store = Self {
            pool,
            identity: identity.to_vec(),
            lock_key: identity_lock_key(TREE_STORE_LOCK_PREFIX, identity),
            reservation_timeout: Some(DEFAULT_RESERVATION_TIMEOUT),
            balance_changed_tx: Arc::new(balance_changed_tx),
            balance_changed_rx,
        };

        if run_migration {
            store.migrate().await?;
        }
        store.notify_balance_change();

        Ok(store)
    }

    /// Sets how long a reservation may exist before `set_leaves` treats it as stale
    /// and releases it. The default is five minutes. With `None`, a reservation is
    /// never released this way and only ends when it is finalized or cancelled.
    #[must_use]
    pub fn with_reservation_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.reservation_timeout = timeout;
        self
    }

    /// Runs database migrations for tree store tables.
    async fn migrate(&self) -> Result<(), PostgresError> {
        run_migrations(
            &self.pool,
            TREE_MIGRATIONS_TABLE,
            &Self::migrations(&self.identity),
            Some(&SCHEMA_RENAMES),
        )
        .await
    }

    /// Returns the list of migrations for the tree store.
    fn migrations(identity: &[u8]) -> Vec<Vec<String>> {
        vec![
            // Migration 1: Initial tree tables
            vec![
                "CREATE TABLE IF NOT EXISTS brz_tree_reservations (
                    id TEXT PRIMARY KEY,
                    purpose TEXT NOT NULL,
                    pending_change_amount BIGINT NOT NULL DEFAULT 0,
                    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
                )".to_string(),
                "CREATE TABLE IF NOT EXISTS brz_tree_leaves (
                    id TEXT PRIMARY KEY,
                    status TEXT NOT NULL,
                    is_missing_from_operators BOOLEAN NOT NULL DEFAULT FALSE,
                    reservation_id TEXT REFERENCES brz_tree_reservations(id) ON DELETE SET NULL,
                    data JSONB NOT NULL,
                    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                    added_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
                )".to_string(),
                "CREATE TABLE IF NOT EXISTS brz_tree_spent_leaves (
                    leaf_id TEXT PRIMARY KEY,
                    spent_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
                )".to_string(),
                "CREATE INDEX IF NOT EXISTS brz_idx_tree_leaves_available ON brz_tree_leaves(status, is_missing_from_operators)
                    WHERE status = 'Available' AND is_missing_from_operators = FALSE".to_string(),
                "CREATE INDEX IF NOT EXISTS brz_idx_tree_leaves_reservation ON brz_tree_leaves(reservation_id)
                    WHERE reservation_id IS NOT NULL".to_string(),
                "CREATE INDEX IF NOT EXISTS brz_idx_tree_leaves_added_at ON brz_tree_leaves(added_at)".to_string(),
            ],
            // Migration 2: Add swap status tracking for race condition fix
            vec![
                "CREATE TABLE IF NOT EXISTS brz_tree_swap_status (
                    id INTEGER PRIMARY KEY DEFAULT 1 CHECK (id = 1),
                    last_completed_at TIMESTAMPTZ
                )".to_string(),
                "INSERT INTO brz_tree_swap_status (id) VALUES (1) ON CONFLICT DO NOTHING".to_string(),
            ],
            // Migration 3: Multi-tenant scoping. Adds user_id to every tree-store
            // table, backfills with the connecting tenant's identity, and rewrites
            // primary keys / FKs / indexes to lead with user_id. The
            // `brz_tree_swap_status` singleton is restructured the same way as
            // `sync_revision` in the SDK-core storage. See `multi_tenant_migration`
            // for the SQL.
            tree_store_multi_tenant_migration(identity),
            // Migration 4: Ancestor chain. Intermediate nodes a leaf's exit chain
            // walks through, kept separate from the spendable leaf pool and carrying
            // no pool metadata. Each row is owned by the leaf it belongs to (rather
            // than deduplicated into a pool shared by every leaf under a node), so a
            // node id can appear once per owning leaf. Multi-tenant from creation.
            vec![
                "CREATE TABLE IF NOT EXISTS brz_tree_ancestors (
                    user_id BYTEA NOT NULL,
                    leaf_id TEXT NOT NULL,
                    id TEXT NOT NULL,
                    parent_node_id TEXT,
                    status TEXT NOT NULL,
                    value BIGINT NOT NULL DEFAULT 0,
                    verifying_public_key TEXT NOT NULL DEFAULT '',
                    data JSONB NOT NULL,
                    PRIMARY KEY (user_id, leaf_id, id)
                )"
                .to_string(),
            ],
            // Migration 5: Promote the four queried fields (value, parent,
            // verifying key, signing key) out of the JSON `data` blob into real
            // columns on the deployed leaf table, backfilling every existing row
            // from the blob so queries stop parsing JSON per row.
            vec![
                "ALTER TABLE brz_tree_leaves ADD COLUMN IF NOT EXISTS value BIGINT NOT NULL DEFAULT 0"
                    .to_string(),
                "ALTER TABLE brz_tree_leaves ADD COLUMN IF NOT EXISTS parent_node_id TEXT"
                    .to_string(),
                "ALTER TABLE brz_tree_leaves \
                 ADD COLUMN IF NOT EXISTS verifying_public_key TEXT NOT NULL DEFAULT ''"
                    .to_string(),
                "ALTER TABLE brz_tree_leaves \
                 ADD COLUMN IF NOT EXISTS signing_public_key TEXT NOT NULL DEFAULT ''"
                    .to_string(),
                "UPDATE brz_tree_leaves SET \
                    value = (data->>'value')::bigint, \
                    parent_node_id = data->>'parent_node_id', \
                    verifying_public_key = data->>'verifying_public_key', \
                    signing_public_key = data->'signing_keyshare'->>'public_key'"
                    .to_string(),
            ],
            // Migration 6: Index the leaves outside the `Available` status, so
            // reading them by status does not scan the spendable pool. Mirrored
            // in crates/breez-sdk/wasm/js/postgres-tree-store/migrations.cjs.
            vec![
                "CREATE INDEX IF NOT EXISTS brz_idx_tree_leaves_user_unavailable \
                 ON brz_tree_leaves(user_id, status) WHERE status <> 'Available'"
                    .to_string(),
            ],
        ]
    }

    /// Notifies balance change watchers that a balance change occurred.
    /// Sends an empty notification - subscribers only use this as a trigger
    /// to re-check the balance, not the actual value.
    fn notify_balance_change(&self) {
        // Just send a notification without calculating the balance.
        // This saves a database query and pool connection.
        let _ = self.balance_changed_tx.send(());
    }

    /// Calculates the pending balance from in-flight swaps within a transaction.
    async fn calculate_pending_balance(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
    ) -> Result<u64, TreeServiceError> {
        let row = tx
            .query_one(
                "SELECT COALESCE(SUM(pending_change_amount), 0)::BIGINT \
                 FROM brz_tree_reservations WHERE user_id = $1",
                &[&self.identity],
            )
            .await
            .map_err(map_err)?;

        let pending: i64 = row.get(0);
        Ok(u64::try_from(pending).unwrap_or(0))
    }

    /// Serializes a `TreeNode` to JSON.
    fn serialize_node(node: &TreeNode) -> Result<serde_json::Value, TreeServiceError> {
        serde_json::to_value(node)
            .map_err(|e| TreeServiceError::Generic(format!("Failed to serialize TreeNode: {e}")))
    }

    /// Deserializes a `TreeNode` from JSON.
    fn deserialize_node(data: serde_json::Value) -> Result<TreeNode, TreeServiceError> {
        serde_json::from_value(data)
            .map_err(|e| TreeServiceError::Generic(format!("Failed to deserialize TreeNode: {e}")))
    }

    async fn add_leaves_inner(
        &self,
        leaves: &[TreeNode],
        unreserve_changed_copies: bool,
    ) -> Result<(), TreeServiceError> {
        if leaves.is_empty() {
            return Ok(());
        }

        for leaf in leaves {
            trace!(
                "leaf_lifecycle add_leaves: leaf={} value={}",
                leaf.id, leaf.value
            );
        }

        let mut client = self.pool.get().await.map_err(map_err)?;
        let tx = client.transaction().await.map_err(map_err)?;

        if unreserve_changed_copies {
            self.acquire_write_lock(&tx).await?;
            self.unreserve_changed_copies(&tx, leaves).await?;
        }

        // Remove these leaves from spent_leaves table - when we receive a leaf through
        // add_leaves (e.g., from a claimed transfer), it's no longer "spent" from
        // our perspective. This handles the case where the same leaf returns to us
        // after we sent it to someone else.
        let leaf_ids: Vec<String> = leaves.iter().map(|l| l.id.to_string()).collect();
        self.batch_remove_spent_leaves(&tx, &leaf_ids).await?;

        // Batch insert all leaves (no filtering needed since we just removed any
        // that were in spent_leaves)
        self.batch_upsert_leaves(&tx, leaves.iter(), false, None)
            .await?;

        tx.commit().await.map_err(map_err)?;
        tracing::trace!(
            "PostgresTreeStore::add_leaves: committed {} leaves",
            leaves.len()
        );
        self.notify_balance_change();
        Ok(())
    }

    async fn unreserve_changed_copies(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        leaves: &[TreeNode],
    ) -> Result<(), TreeServiceError> {
        let leaf_ids: Vec<String> = leaves.iter().map(|l| l.id.to_string()).collect();
        let reserved = tx
            .query(
                r"
                SELECT id, data, reservation_id FROM brz_tree_leaves
                WHERE user_id = $2 AND id = ANY($1) AND reservation_id IS NOT NULL
                FOR UPDATE
                ",
                &[&leaf_ids, &self.identity],
            )
            .await
            .map_err(map_err)?;
        let mut stored_by_id: HashMap<String, (TreeNode, String)> =
            HashMap::with_capacity(reserved.len());
        for row in reserved {
            let node = Self::deserialize_node(row.get("data"))?;
            stored_by_id.insert(row.get("id"), (node, row.get("reservation_id")));
        }
        let mut changed_ids: Vec<String> = Vec::new();
        for leaf in leaves {
            let id = leaf.id.to_string();
            if let Some((stored, reservation_id)) = stored_by_id.get(&id)
                && copies_differ(stored, leaf)
            {
                info!(
                    "leaf_lifecycle add_received_leaves: leaf={id} unreserved from reservation={reservation_id}"
                );
                changed_ids.push(id);
            }
        }
        if changed_ids.is_empty() {
            return Ok(());
        }
        tx.execute(
            r"
            UPDATE brz_tree_leaves SET reservation_id = NULL
            WHERE user_id = $2 AND id = ANY($1)
            ",
            &[&changed_ids, &self.identity],
        )
        .await
        .map_err(map_err)?;
        Ok(())
    }

    /// Batch upserts leaves into `brz_tree_leaves` table using UNNEST.
    /// Optionally skips leaves whose IDs are in the `skip_ids` set.
    /// Uses ON CONFLICT DO UPDATE to replace existing leaves (matching `InMemoryTreeStore` behavior).
    async fn batch_upsert_leaves<'a>(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        leaves: impl IntoIterator<Item = &'a TreeNode>,
        is_missing_from_operators: bool,
        skip_ids: Option<&HashSet<String>>,
    ) -> Result<(), TreeServiceError> {
        let filtered: Vec<&TreeNode> = if let Some(skip) = skip_ids {
            let mut kept = Vec::new();
            for leaf in leaves {
                let id_str = leaf.id.to_string();
                if skip.contains(&id_str) {
                    trace!(
                        "leaf_lifecycle batch_upsert: skipped leaf={} (in spent_ids) is_missing_from_operators={}",
                        id_str, is_missing_from_operators
                    );
                } else {
                    kept.push(leaf);
                }
            }
            kept
        } else {
            leaves.into_iter().collect()
        };

        if filtered.is_empty() {
            return Ok(());
        }

        let chunk_len = filtered.len().min(LEAF_UPSERT_CHUNK_SIZE);
        let mut ids: Vec<String> = Vec::with_capacity(chunk_len);
        let mut statuses: Vec<String> = Vec::with_capacity(chunk_len);
        let mut missing_flags: Vec<bool> = Vec::with_capacity(chunk_len);
        let mut data_values: Vec<serde_json::Value> = Vec::with_capacity(chunk_len);
        let mut values: Vec<i64> = Vec::with_capacity(chunk_len);
        let mut parents: Vec<Option<String>> = Vec::with_capacity(chunk_len);
        let mut verifyings: Vec<String> = Vec::with_capacity(chunk_len);
        let mut signings: Vec<String> = Vec::with_capacity(chunk_len);

        // Prepared once for the whole loop: passing the SQL as a string would
        // make tokio-postgres re-prepare it per chunk, doubling the round trips
        // taken while holding the write lock.
        let stmt = tx
            .prepare(
                r"
                INSERT INTO brz_tree_leaves
                    (user_id, id, status, is_missing_from_operators, data,
                     value, parent_node_id, verifying_public_key, signing_public_key, added_at)
                SELECT $9, id, status, missing, data,
                       value, parent_node_id, verifying_public_key, signing_public_key, NOW()
                FROM UNNEST($1::text[], $2::text[], $3::bool[], $4::jsonb[],
                            $5::bigint[], $6::text[], $7::text[], $8::text[])
                    AS t(id, status, missing, data,
                         value, parent_node_id, verifying_public_key, signing_public_key)
                ON CONFLICT (user_id, id) DO UPDATE SET
                    status = EXCLUDED.status,
                    is_missing_from_operators = EXCLUDED.is_missing_from_operators,
                    data = EXCLUDED.data,
                    value = EXCLUDED.value,
                    parent_node_id = EXCLUDED.parent_node_id,
                    verifying_public_key = EXCLUDED.verifying_public_key,
                    signing_public_key = EXCLUDED.signing_public_key,
                    added_at = NOW()
                ",
            )
            .await
            .map_err(map_err)?;

        // All chunks run inside the caller's transaction, and `NOW()` is the
        // transaction timestamp, so every row still lands atomically with one
        // shared `added_at`.
        for chunk in filtered.chunks(LEAF_UPSERT_CHUNK_SIZE) {
            ids.clear();
            statuses.clear();
            missing_flags.clear();
            data_values.clear();
            values.clear();
            parents.clear();
            verifyings.clear();
            signings.clear();

            for &leaf in chunk {
                ids.push(leaf.id.to_string());
                statuses.push(leaf.status.to_string());
                missing_flags.push(is_missing_from_operators);
                data_values.push(Self::serialize_node(leaf)?);
                #[allow(clippy::cast_possible_wrap)]
                values.push(leaf.value as i64);
                parents.push(leaf.parent_node_id.as_ref().map(ToString::to_string));
                verifyings.push(leaf.verifying_public_key.to_string());
                signings.push(leaf.signing_keyshare.public_key.to_string());
            }

            tx.execute(
                &stmt,
                &[
                    &ids,
                    &statuses,
                    &missing_flags,
                    &data_values,
                    &values,
                    &parents,
                    &verifyings,
                    &signings,
                    &self.identity,
                ],
            )
            .await
            .map_err(map_err)?;
        }

        Ok(())
    }

    /// Upserts each pedigree's ancestors under its own leaf id. An empty
    /// ancestor list means the chain is unknown, not that the leaf has none, so
    /// it leaves any already-stored chain alone; a non-empty list replaces that
    /// leaf's stored rows wholesale, so a leaf reparented onto a new branch
    /// does not keep nodes it no longer descends from.
    /// Ids among `pedigrees` whose leaf the pool still holds, reserved or not.
    async fn existing_leaf_ids(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        pedigrees: &[LeafPedigree],
    ) -> Result<HashSet<String>, TreeServiceError> {
        let ids: Vec<String> = pedigrees
            .iter()
            .map(|pedigree| pedigree.leaf.id.to_string())
            .collect();
        let rows = tx
            .query(
                "SELECT id FROM brz_tree_leaves WHERE user_id = $1 AND id = ANY($2)",
                &[&self.identity, &ids],
            )
            .await
            .map_err(map_err)?;
        Ok(rows.iter().map(|row| row.get::<_, String>(0)).collect())
    }

    async fn upsert_pedigree_ancestors(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        pedigrees: &[LeafPedigree],
        skip_ids: Option<&HashSet<String>>,
    ) -> Result<(), TreeServiceError> {
        // A chain is only ever removed with its leaf, so writing one for a leaf
        // the caller is about to skip as spent would leave it behind for good.
        let with_ancestors: Vec<&LeafPedigree> = pedigrees
            .iter()
            .filter(|p| !p.ancestors.is_empty())
            .filter(|p| !skip_ids.is_some_and(|skip| skip.contains(&p.leaf.id.to_string())))
            .collect();
        if with_ancestors.is_empty() {
            return Ok(());
        }

        let mut rows: Vec<(String, &TreeNode)> = Vec::new();
        for pedigree in &with_ancestors {
            let leaf_id = pedigree.leaf.id.to_string();
            for ancestor in &pedigree.ancestors {
                rows.push((leaf_id.clone(), ancestor));
            }
        }
        let leaf_ids: Vec<String> = with_ancestors
            .iter()
            .map(|p| p.leaf.id.to_string())
            .collect();
        tx.execute(
            "DELETE FROM brz_tree_ancestors WHERE user_id = $1 AND leaf_id = ANY($2)",
            &[&self.identity, &leaf_ids],
        )
        .await
        .map_err(map_err)?;

        self.batch_insert_ancestors(tx, &rows).await
    }

    /// Batch inserts ancestor rows into `brz_tree_ancestors` using UNNEST, one
    /// row per `(leaf_id, node)` pair. Callers delete any prior rows for the
    /// same leaf ids first, so this is a plain insert rather than an upsert.
    async fn batch_insert_ancestors(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        rows: &[(String, &TreeNode)],
    ) -> Result<(), TreeServiceError> {
        if rows.is_empty() {
            return Ok(());
        }

        let mut leaf_ids: Vec<String> = Vec::with_capacity(rows.len());
        let mut ids: Vec<String> = Vec::with_capacity(rows.len());
        let mut parents: Vec<Option<String>> = Vec::with_capacity(rows.len());
        let mut statuses: Vec<String> = Vec::with_capacity(rows.len());
        let mut data_values: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
        let mut values: Vec<i64> = Vec::with_capacity(rows.len());
        let mut verifyings: Vec<String> = Vec::with_capacity(rows.len());
        for (leaf_id, node) in rows {
            leaf_ids.push(leaf_id.clone());
            ids.push(node.id.to_string());
            parents.push(node.parent_node_id.as_ref().map(ToString::to_string));
            statuses.push(node.status.to_string());
            data_values.push(Self::serialize_node(node)?);
            #[allow(clippy::cast_possible_wrap)]
            values.push(node.value as i64);
            verifyings.push(node.verifying_public_key.to_string());
        }

        tx.execute(
            r"
            INSERT INTO brz_tree_ancestors
                (user_id, leaf_id, id, parent_node_id, status, data, value, verifying_public_key)
            SELECT $8, leaf_id, id, parent_node_id, status, data, value, verifying_public_key
            FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::jsonb[], $6::bigint[], $7::text[])
                AS t(leaf_id, id, parent_node_id, status, data, value, verifying_public_key)
            ",
            &[
                &leaf_ids,
                &ids,
                &parents,
                &statuses,
                &data_values,
                &values,
                &verifyings,
                &self.identity,
            ],
        )
        .await
        .map_err(map_err)?;
        Ok(())
    }

    /// Batch sets `reservation_id` on leaves using UNNEST.
    async fn batch_set_reservation_id(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        reservation_id: &str,
        leaf_ids: &[String],
    ) -> Result<(), TreeServiceError> {
        if leaf_ids.is_empty() {
            return Ok(());
        }

        tx.execute(
            r"
            UPDATE brz_tree_leaves
            SET reservation_id = $1
            WHERE user_id = $3 AND id = ANY($2)
            ",
            &[&reservation_id, &leaf_ids, &self.identity],
        )
        .await
        .map_err(map_err)?;

        Ok(())
    }

    /// Batch inserts spent leaf markers using UNNEST.
    async fn batch_insert_spent_leaves(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        leaf_ids: &[String],
    ) -> Result<(), TreeServiceError> {
        if leaf_ids.is_empty() {
            return Ok(());
        }

        tx.execute(
            r"
            INSERT INTO brz_tree_spent_leaves (user_id, leaf_id)
            SELECT $2, leaf_id FROM UNNEST($1::text[]) AS t(leaf_id)
            ON CONFLICT DO NOTHING
            ",
            &[&leaf_ids, &self.identity],
        )
        .await
        .map_err(map_err)?;

        Ok(())
    }

    /// Batch removes spent leaf markers using UNNEST.
    /// This is called when receiving a leaf back (e.g., from a claimed transfer)
    /// to clear the "spent" status from when we previously sent it.
    async fn batch_remove_spent_leaves(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        leaf_ids: &[String],
    ) -> Result<(), TreeServiceError> {
        if leaf_ids.is_empty() {
            return Ok(());
        }

        let result = tx
            .execute(
                r"
                DELETE FROM brz_tree_spent_leaves
                WHERE user_id = $2 AND leaf_id = ANY($1)
                ",
                &[&leaf_ids, &self.identity],
            )
            .await
            .map_err(map_err)?;

        if result > 0 {
            trace!(
                "Removed {} leaves from spent_leaves (receiving them back)",
                result
            );
        }

        Ok(())
    }

    fn slim_max_target(target_amounts: Option<&TargetAmounts>) -> u64 {
        match target_amounts {
            Some(TargetAmounts::AmountAndFee {
                amount_sats,
                fee_sats,
            }) => amount_sats.saturating_add(fee_sats.unwrap_or(0)),
            Some(TargetAmounts::ExactDenominations { denominations }) => denominations
                .iter()
                .copied()
                .try_fold(0u64, u64::checked_add)
                .unwrap_or(u64::MAX),
            None => u64::MAX,
        }
    }

    /// Pull the full `TreeNode` JSON only for the leaves the slim selection
    /// picked, preserving the algorithm's selection order. Typically 1-3 rows
    /// even when the slim candidate set was thousands.
    async fn resolve_full_leaves(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        ids: &[String],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = tx
            .query(
                "SELECT id, data FROM brz_tree_leaves WHERE user_id = $2 AND id = ANY($1)",
                &[&ids, &self.identity],
            )
            .await
            .map_err(map_err)?;
        let mut by_id: HashMap<String, TreeNode> = HashMap::with_capacity(rows.len());
        for r in &rows {
            let id: String = r.get("id");
            let node = Self::deserialize_node(r.get("data"))?;
            by_id.insert(id, node);
        }
        let ordered: Vec<TreeNode> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        if ordered.len() != ids.len() {
            return Err(TreeServiceError::Generic(format!(
                "Could not resolve full data for all selected leaves (wanted {}, got {})",
                ids.len(),
                ordered.len()
            )));
        }
        Ok(ordered)
    }

    /// Acquires an exclusive advisory lock for write operations.
    /// Per-tenant: keyed by `lock_key` (64-bit hash of a tree-store domain
    /// prefix + identity) so concurrent writes from different tenants do not
    /// block each other. Same-tenant writes still serialize on the same lock.
    /// The lock is automatically released when the transaction commits or rolls back.
    async fn acquire_write_lock(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
    ) -> Result<(), TreeServiceError> {
        tx.execute("SELECT pg_advisory_xact_lock($1)", &[&self.lock_key])
            .await
            .map_err(map_err)?;
        Ok(())
    }

    /// Deletes reservations that have exceeded the timeout.
    /// Called during `set_leaves` to clean up stale reservations from crashed clients.
    /// Releases the leaves by clearing their `reservation_id` first, then deletes
    /// the parent reservations. The composite FK uses NO ACTION (the default)
    /// because PG-only column-list `SET NULL (reservation_id)` is PG15+ and a
    /// whole-row SET NULL would try to null `user_id` (NOT NULL).
    async fn cleanup_stale_reservations(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
    ) -> Result<u64, TreeServiceError> {
        let Some(timeout) = self.reservation_timeout else {
            return Ok(0);
        };
        let timeout_secs = timeout.as_secs_f64();

        // Release leaves still pointing at any soon-to-be-deleted reservation,
        // matching the previous `ON DELETE SET NULL` behavior.
        tx.execute(
            r"UPDATE brz_tree_leaves SET reservation_id = NULL
              WHERE user_id = $2
                AND reservation_id IN (
                    SELECT id FROM brz_tree_reservations
                    WHERE user_id = $2
                      AND created_at < NOW() - make_interval(secs => $1)
                )",
            &[&timeout_secs, &self.identity],
        )
        .await
        .map_err(map_err)?;

        let result = tx
            .execute(
                r"DELETE FROM brz_tree_reservations
                  WHERE user_id = $2
                    AND created_at < NOW() - make_interval(secs => $1)",
                &[&timeout_secs, &self.identity],
            )
            .await
            .map_err(map_err)?;

        if result > 0 {
            trace!("Cleaned up {} stale reservations", result);
        }

        Ok(result)
    }

    /// Cleans up old spent markers that are older than the cleanup threshold.
    /// We keep spent markers for a threshold period to support multiple SDK instances
    /// sharing the same postgres database. During `set_leaves`, spent markers where
    /// `spent_at < refresh_timestamp` are ignored (treated as deleted) but not actually
    /// removed until they exceed this threshold.
    async fn cleanup_spent_markers(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        refresh_timestamp: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, TreeServiceError> {
        let threshold = chrono::Duration::milliseconds(SPENT_MARKER_CLEANUP_THRESHOLD_MS);
        let cleanup_cutoff = refresh_timestamp
            .checked_sub_signed(threshold)
            .unwrap_or(refresh_timestamp);

        let result = tx
            .execute(
                r"DELETE FROM brz_tree_spent_leaves WHERE user_id = $2 AND spent_at < $1",
                &[&cleanup_cutoff, &self.identity],
            )
            .await
            .map_err(map_err)?;

        if result > 0 {
            trace!("Cleaned up {} spent markers", result);
        }

        Ok(result)
    }
}

impl PostgresTreeStore {
    /// Creates a reservation with the given leaves.
    async fn create_reservation(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        reservation_id: &str,
        leaves: &[TreeNode],
        purpose: ReservationPurpose,
        pending_change: u64,
    ) -> Result<(), TreeServiceError> {
        #[allow(clippy::cast_possible_wrap)]
        let pending_i64 = pending_change as i64;

        tx.execute(
            "INSERT INTO brz_tree_reservations (user_id, id, purpose, pending_change_amount) \
             VALUES ($1, $2, $3, $4)",
            &[
                &self.identity,
                &reservation_id,
                &purpose.to_string(),
                &pending_i64,
            ],
        )
        .await
        .map_err(map_err)?;

        let leaf_ids: Vec<String> = leaves.iter().map(|l| l.id.to_string()).collect();
        debug!(
            "leaf_lifecycle reserve: reservation={} purpose={:?} leaf_ids={:?}",
            reservation_id, purpose, leaf_ids
        );
        self.batch_set_reservation_id(tx, reservation_id, &leaf_ids)
            .await?;

        Ok(())
    }
}

/// Maps any error to `TreeServiceError`.
fn map_err<E: std::fmt::Display>(e: E) -> TreeServiceError {
    TreeServiceError::Generic(e.to_string())
}

/// Creates a `PostgresTreeStore` instance from a configuration.
///
/// Creates its own connection pool. For sharing a pool, use
/// [`create_postgres_tree_store_from_pool`] instead.
///
/// # Arguments
///
/// * `config` - Configuration for the `PostgreSQL` connection pool
/// * `identity` - 33-byte secp256k1 pubkey scoping all reads and writes
pub async fn create_postgres_tree_store(
    config: PostgresStorageConfig,
    identity: &[u8],
) -> Result<Arc<dyn TreeStore>, PostgresError> {
    Ok(Arc::new(
        PostgresTreeStore::from_config(config, identity).await?,
    ))
}

/// Creates a `PostgresTreeStore` instance from an existing connection pool.
///
/// Useful when sharing a pool with other components.
///
/// # Arguments
///
/// * `pool` - An existing deadpool-postgres connection pool
/// * `identity` - 33-byte secp256k1 pubkey scoping all reads and writes
/// * `run_migration` - Whether to run tree store migrations. Set to `false`
///   when the embedding service owns the schema.
pub async fn create_postgres_tree_store_from_pool(
    pool: Pool,
    identity: &[u8],
    run_migration: bool,
) -> Result<Arc<dyn TreeStore>, PostgresError> {
    Ok(Arc::new(
        PostgresTreeStore::from_pool(pool, identity, run_migration).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spark_wallet::tree_store_tests as shared_tests;
    use std::sync::Arc;
    use testcontainers::{ContainerAsync, runners::AsyncRunner};
    use testcontainers_modules::postgres::Postgres;

    /// Fixed 33-byte test identity. Tests run in their own ephemeral container,
    /// so a single shared identity is fine — the schema still gets exercised.
    const TEST_IDENTITY: [u8; 33] = [
        0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
        0x1e, 0x1f, 0x20,
    ];

    /// Helper struct that holds the container and store together.
    /// The container must be kept alive for the duration of the test.
    struct PostgresTreeStoreTestFixture {
        store: PostgresTreeStore,
        #[allow(dead_code)]
        container: ContainerAsync<Postgres>,
    }

    impl PostgresTreeStoreTestFixture {
        async fn new() -> Self {
            let container = Postgres::default()
                .start()
                .await
                .expect("Failed to start PostgreSQL container");

            let host_port = container
                .get_host_port_ipv4(5432)
                .await
                .expect("Failed to get host port");

            let connection_string = format!(
                "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
            );

            let store = PostgresTreeStore::from_config(
                PostgresStorageConfig::with_defaults(connection_string),
                &TEST_IDENTITY,
            )
            .await
            .expect("Failed to create PostgresTreeStore");

            Self { store, container }
        }
    }

    fn create_test_tree_node(id: &str, value: u64) -> TreeNode {
        shared_tests::create_test_tree_node(id, value)
    }

    /// Helper function to reserve leaves in tests.
    /// Wraps `try_reserve_leaves` and expects success.
    async fn reserve_leaves(
        store: &PostgresTreeStore,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        shared_tests::reserve_leaves(store, target_amounts, exact_only, purpose).await
    }

    // ==================== Shared tests ====================

    #[tokio::test]
    async fn test_new() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_new(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_verified_leaf_keys() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_verified_leaf_keys(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_upsert_and_get_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_upsert_and_get_leaf(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_exit_chains() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_exit_chains(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_exit_chain_missing_ancestor() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_exit_chain_missing_ancestor(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_incomplete_pedigree_still_spendable() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_incomplete_pedigree_still_spendable(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_exit_chain_after_swap_update() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_exit_chain_after_swap_update(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_exit_chain_after_cancel_reparent() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_exit_chain_after_cancel_reparent(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_node_update_in_place() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_node_update_in_place(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_leaf_reparented_by_renewal() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_leaf_reparented_by_renewal(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_ancestor_not_returned_as_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_ancestor_not_returned_as_leaf(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_store_ancestors_backfills_chain() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_store_ancestors_backfills_chain(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(&fixture.store)
            .await;
    }

    #[tokio::test]
    async fn test_store_ancestors_does_not_revive_spent_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_store_ancestors_does_not_revive_spent_leaf(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_store_ancestors_for_absent_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_store_ancestors_for_absent_leaf(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_leaves_missing_exit_chains() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_leaves_missing_exit_chains(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_stored_chain_survives_refresh() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_stored_chain_survives_refresh(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reparented_leaf_needs_its_chain_again() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reparented_leaf_needs_its_chain_again(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_unshared_ancestor_deleted_with_leaf() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_unshared_ancestor_deleted_with_leaf(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_shared_ancestor_survives_leaf_deletion() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_shared_ancestor_survives_leaf_deletion(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_empty_pedigree_keeps_stored_chain() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_empty_pedigree_keeps_stored_chain(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_stored_chain_replaces_previous() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_stored_chain_replaces_previous(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_duplicate_ids() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_duplicate_ids(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_leaves_by_ids() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_leaves_by_ids(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_leaves_by_ids_preserves_order() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_leaves_by_ids_preserves_order(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_leaves_by_ids_not_available() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_leaves_by_ids_not_available(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_select_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_select_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_drops_unkept_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_drops_unkept_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_drops_all_when_keep_empty() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_drops_all_when_keep_empty(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_nonexistent() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_nonexistent(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_nonexistent_keeps_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_nonexistent_keeps_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_finalize_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_finalize_reservation(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_finalize_reservation_nonexistent() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_finalize_reservation_nonexistent(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_multiple_reservations() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_multiple_reservations(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reservation_ids_are_unique() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reservation_ids_are_unique(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_non_reservable_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_non_reservable_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_leaves_empty() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_leaves_empty(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_swap_reservation_included_in_balance() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_swap_reservation_included_in_balance(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_payment_reservation_excluded_from_balance() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_payment_reservation_excluded_from_balance(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_reserve_success() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_success(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_reserve_insufficient_funds() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_insufficient_funds(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_reserve_wait_for_pending() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_wait_for_pending(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_reserve_fail_immediately_when_insufficient() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_fail_immediately_when_insufficient(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_try_reserve_min_amount_exact_denominations_above_individual(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_balance_change_notification() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_balance_change_notification(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_pending_cleared_on_cancel() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_pending_cleared_on_cancel(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_pending_cleared_on_finalize() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_pending_cleared_on_finalize(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_notification_after_swap_with_exact_amount() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_notification_after_swap_with_exact_amount(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_notification_on_pending_balance_change() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_notification_on_pending_balance_change(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_across_chunk_boundary() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_across_chunk_boundary(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_with_reservations() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_with_reservations(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(&fixture.store)
            .await;
    }

    #[tokio::test]
    async fn test_spent_leaves_not_restored_by_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_spent_leaves_not_restored_by_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_skips_chains_of_spent_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_skips_chains_of_spent_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_not_deleted_by_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_not_deleted_by_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_old_leaves_deleted_by_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_old_leaves_deleted_by_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_change_leaves_from_swap_protected() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_change_leaves_from_swap_protected(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_finalize_with_new_leaves_protected() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_finalize_with_new_leaves_protected(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_clears_spent_status() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_clears_spent_status(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_received_leaves_unreserves_returned_copy_under_swap_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_received_leaves_unreserves_returned_copy_under_swap_reservation(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_add_received_leaves_counts_returned_copy_under_payment_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_received_leaves_counts_returned_copy_under_payment_reservation(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_add_received_leaves_keeps_reservation_of_identical_copy() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_received_leaves_keeps_reservation_of_identical_copy(&fixture.store)
            .await;
    }

    #[tokio::test]
    async fn test_add_received_leaves_clears_spent_marker() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_received_leaves_clears_spent_marker(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_received_leaves_handles_a_mixed_batch() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_received_leaves_handles_a_mixed_batch(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_keeps_reservation_of_changed_copy() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_keeps_reservation_of_changed_copy(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_keeps_returned_leaf_in_new_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_keeps_returned_leaf_in_new_reservation(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_cancel_reservation_skips_returned_leaf_spent_by_new_reservation() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_cancel_reservation_skips_returned_leaf_spent_by_new_reservation(
            &fixture.store,
        )
        .await;
    }

    #[tokio::test]
    async fn test_set_leaves_skipped_during_active_swap() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_skipped_during_active_swap(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(&fixture.store)
            .await;
    }

    #[tokio::test]
    async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(&fixture.store)
            .await;
    }

    #[tokio::test]
    async fn test_payment_reservation_does_not_block_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_payment_reservation_does_not_block_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_update_reservation_basic() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_update_reservation_basic(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_update_reservation_nonexistent() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_update_reservation_nonexistent(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_update_reservation_clears_pending() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_update_reservation_clears_pending(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_update_reservation_preserves_purpose() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_update_reservation_preserves_purpose(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_leaves_not_available() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_leaves_not_available(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_leaves_with_status() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_leaves_with_status(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_get_leaves_missing_operators_filters_spent() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_get_leaves_missing_operators_filters_spent(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_missing_operators_replaced_on_set_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_missing_operators_replaced_on_set_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_clears_missing_from_operators() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_clears_missing_from_operators(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_missing_from_operators_leaves_are_not_selectable() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_missing_from_operators_leaves_are_not_selectable(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_missing_from_operators_leaf_not_available() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_missing_from_operators_leaf_not_available(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_with_none_target_reserves_all() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_with_none_target_reserves_all(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_reserve_skips_non_available_leaves() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_reserve_skips_non_available_leaves(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_add_leaves_empty_slice() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_add_leaves_empty_slice(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_full_payment_cycle() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_full_payment_cycle(&fixture.store).await;
    }

    #[tokio::test]
    async fn test_set_leaves_replaces_fully() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        shared_tests::test_set_leaves_replaces_fully(&fixture.store).await;
    }

    // ==================== Postgres-Specific Tests ====================

    // ==================== Stale Reservation Cleanup ====================

    #[tokio::test]
    async fn test_stale_reservation_cleanup() {
        // Test that stale reservations are cleaned up during set_leaves
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        fixture.store.add_leaves(&leaves).await.unwrap();

        // Create a reservation
        let reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

        // Verify the reservation exists
        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert_eq!(all_leaves.reserved_for_payment.len(), 1);
        assert_eq!(all_leaves.available.len(), 1);

        // Manually update the reservation's created_at to be older than the timeout
        // (DEFAULT_RESERVATION_TIMEOUT = 5 minutes)
        let client = fixture.store.pool.get().await.unwrap();
        client
            .execute(
                "UPDATE brz_tree_reservations SET created_at = NOW() - INTERVAL '10 minutes' WHERE id = $1",
                &[&reservation.id],
            )
            .await
            .unwrap();

        // Call set_leaves which should trigger cleanup of stale reservations
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let refresh_start = SystemTime::now();
        let refresh_leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        fixture
            .store
            .set_leaves(&refresh_leaves, &[], refresh_start)
            .await
            .unwrap();

        // Verify the stale reservation was cleaned up and leaves are available again
        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert!(
            all_leaves.reserved_for_payment.is_empty(),
            "Stale reservation should be cleaned up"
        );
        assert_eq!(
            all_leaves.available.len(),
            2,
            "Previously reserved leaf should be available again"
        );
        assert!(
            all_leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "node1")
        );
        assert!(
            all_leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "node2")
        );
    }

    #[tokio::test]
    async fn test_stale_reservation_kept_without_timeout() {
        let PostgresTreeStoreTestFixture {
            store,
            container: _container,
        } = PostgresTreeStoreTestFixture::new().await;
        let store = store.with_reservation_timeout(None);
        let leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        store.add_leaves(&leaves).await.unwrap();
        let reservation = reserve_leaves(
            &store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();
        let client = store.pool.get().await.unwrap();
        client
            .execute(
                "UPDATE brz_tree_reservations SET created_at = NOW() - INTERVAL '10 minutes' WHERE id = $1",
                &[&reservation.id],
            )
            .await
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        store
            .set_leaves(&leaves, &[], SystemTime::now())
            .await
            .unwrap();

        let all_leaves = store.get_leaves().await.unwrap();
        assert_eq!(all_leaves.reserved_for_payment.len(), 1);
        assert_eq!(all_leaves.available.len(), 1);
        store
            .finalize_reservation(&reservation.id, None)
            .await
            .unwrap();
        assert_eq!(store.get_leaves().await.unwrap().leaf_ids().len(), 1);
    }

    #[tokio::test]
    async fn test_fresh_reservation_not_cleaned_up() {
        // Test that fresh (non-stale) reservations are NOT cleaned up during set_leaves
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        fixture.store.add_leaves(&leaves).await.unwrap();

        // Create a reservation (this will have a fresh created_at timestamp)
        let _reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

        // Verify the reservation exists
        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert_eq!(all_leaves.reserved_for_payment.len(), 1);

        // Call set_leaves - should NOT clean up fresh reservation
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let refresh_start = SystemTime::now();
        let refresh_leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        fixture
            .store
            .set_leaves(&refresh_leaves, &[], refresh_start)
            .await
            .unwrap();

        // Verify the fresh reservation was NOT cleaned up
        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert_eq!(
            all_leaves.reserved_for_payment.len(),
            1,
            "Fresh reservation should NOT be cleaned up"
        );
        assert_eq!(all_leaves.available.len(), 1);
    }

    #[tokio::test]
    async fn test_stale_swap_reservation_does_not_block_set_leaves() {
        // Regression test: a stale Swap reservation must be cleaned up before
        // has_active_swap is evaluated, otherwise the reservation pins itself in
        // place — set_leaves early-returns on has_active_swap, never reaches the
        // cleanup, and the wallet's leaf set freezes at the snapshot when the swap
        // started.
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ];
        fixture.store.add_leaves(&leaves).await.unwrap();

        let reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Swap,
        )
        .await
        .unwrap();

        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert_eq!(all_leaves.reserved_for_swap.len(), 1);
        assert_eq!(all_leaves.available.len(), 1);

        // Backdate the swap reservation past the 5-minute timeout.
        let client = fixture.store.pool.get().await.unwrap();
        client
            .execute(
                "UPDATE brz_tree_reservations SET created_at = NOW() - INTERVAL '10 minutes' WHERE id = $1",
                &[&reservation.id],
            )
            .await
            .unwrap();

        // set_leaves brings fresh data from the operator that includes both leaves
        // plus a new one. Pre-fix: skipped on has_active_swap, the new leaf is lost
        // and the reservation lingers forever. Post-fix: cleanup runs first, the
        // stale reservation is dropped, has_active_swap is false, set_leaves applies.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let refresh_start = SystemTime::now();
        let refresh_leaves = vec![
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
            create_test_tree_node("node3", 300),
        ];
        fixture
            .store
            .set_leaves(&refresh_leaves, &[], refresh_start)
            .await
            .unwrap();

        let all_leaves = fixture.store.get_leaves().await.unwrap();
        assert!(
            all_leaves.reserved_for_swap.is_empty(),
            "Stale swap reservation should be cleaned up"
        );
        assert_eq!(
            all_leaves.available.len(),
            3,
            "set_leaves should have proceeded and applied the operator's view (3 leaves)"
        );
        assert!(
            all_leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "node3"),
            "node3 from the refresh should be present"
        );
    }

    // ==================== Concurrency Stress Tests ====================

    #[tokio::test]
    #[allow(clippy::arithmetic_side_effects)]
    async fn test_concurrent_reserve_and_finalize() {
        // Test that concurrent reserve and finalize operations don't deadlock.
        // Uses a JoinSet to wait for any task to complete, avoiding sequential waiting issues.
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let store = Arc::new(fixture.store);

        // Add many leaves
        let mut leaves = Vec::new();
        for i in 0..50 {
            leaves.push(create_test_tree_node(&format!("node{i}"), 10));
        }
        store.add_leaves(&leaves).await.unwrap();

        // Spawn concurrent reserve operations using JoinSet
        let mut join_set = tokio::task::JoinSet::new();
        for i in 0..10 {
            let store_clone = Arc::clone(&store);
            join_set.spawn(async move {
                let result = store_clone
                    .try_reserve_leaves(
                        Some(&TargetAmounts::new_amount_and_fee(10, None)),
                        true,
                        ReservationPurpose::Payment,
                    )
                    .await;

                match result {
                    Ok(ReserveResult::Success(reservation)) => {
                        // Finalize the reservation
                        store_clone
                            .finalize_reservation(&reservation.id, None)
                            .await
                            .map(|()| (i, "reserved and finalized"))
                    }
                    Ok(ReserveResult::InsufficientFunds) => Ok((i, "insufficient funds")),
                    Ok(ReserveResult::WaitForPending { .. }) => Ok((i, "wait for pending")),
                    Err(e) => Err(e),
                }
            });
        }

        // Wait for all with global timeout
        let mut successes = 0;
        let timeout = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while let Some(result) = join_set.join_next().await {
                match result {
                    Ok(Ok((i, msg))) => {
                        tracing::info!("Task {i}: {msg}");
                        if msg.contains("finalized") {
                            successes += 1;
                        }
                    }
                    Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                    Err(e) => panic!("Task panicked: {e:?}"),
                }
            }
            successes
        })
        .await
        .expect("Test timed out - possible deadlock");

        // At least some should succeed
        assert!(timeout > 0, "Expected at least one successful reservation");
    }

    #[tokio::test]
    async fn test_concurrent_reserve_cancel_cycle() {
        // Test rapid reserve/cancel cycles don't deadlock
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let store = Arc::new(fixture.store);

        // Add leaves
        let mut leaves = Vec::new();
        for i in 0..20 {
            leaves.push(create_test_tree_node(&format!("node{i}"), 10));
        }
        store.add_leaves(&leaves).await.unwrap();

        // Spawn concurrent reserve/cancel cycles using JoinSet
        let mut join_set = tokio::task::JoinSet::new();
        for i in 0..5 {
            let store_clone = Arc::clone(&store);
            join_set.spawn(async move {
                for cycle in 0..3 {
                    let result = store_clone
                        .try_reserve_leaves(
                            Some(&TargetAmounts::new_amount_and_fee(10, None)),
                            true,
                            ReservationPurpose::Payment,
                        )
                        .await?;

                    if let ReserveResult::Success(reservation) = result {
                        store_clone
                            .cancel_reservation(&reservation.id, &reservation.leaves)
                            .await?;
                    }
                    tracing::debug!("Task {i} cycle {cycle} complete");
                }
                Ok::<_, TreeServiceError>((i, "completed cycles"))
            });
        }

        // Wait for all with global timeout
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while let Some(result) = join_set.join_next().await {
                match result {
                    Ok(Ok((i, msg))) => tracing::info!("Task {i}: {msg}"),
                    Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                    Err(e) => panic!("Task panicked: {e:?}"),
                }
            }
        })
        .await
        .expect("Test timed out - possible deadlock");
    }

    #[tokio::test]
    async fn test_concurrent_set_leaves_and_reserve() {
        // Test that concurrent set_leaves and reserve operations don't deadlock
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let store = Arc::new(fixture.store);

        // Add initial leaves
        let mut leaves = Vec::new();
        for i in 0..50 {
            leaves.push(create_test_tree_node(&format!("node{i}"), 10));
        }
        store.add_leaves(&leaves).await.unwrap();

        // Small delay to ensure leaves are added
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // Spawn concurrent operations using JoinSet
        let mut join_set = tokio::task::JoinSet::new();

        // Spawn set_leaves tasks
        for i in 0..2 {
            let store_clone = Arc::clone(&store);
            join_set.spawn(async move {
                let refresh_start = SystemTime::now();
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;

                let mut new_leaves = Vec::new();
                for j in 0..50 {
                    new_leaves.push(create_test_tree_node(&format!("node{j}"), 10));
                }

                store_clone
                    .set_leaves(&new_leaves, &[], refresh_start)
                    .await
                    .map(|()| (i, "set_leaves complete"))
            });
        }

        // Spawn reserve tasks
        for i in 0..5 {
            let store_clone = Arc::clone(&store);
            join_set.spawn(async move {
                let result = store_clone
                    .try_reserve_leaves(
                        Some(&TargetAmounts::new_amount_and_fee(10, None)),
                        true,
                        ReservationPurpose::Payment,
                    )
                    .await;

                match result {
                    Ok(ReserveResult::Success(reservation)) => {
                        store_clone
                            .cancel_reservation(&reservation.id, &reservation.leaves)
                            .await?;
                        Ok((100 + i, "reserve success"))
                    }
                    Ok(_) => Ok((100 + i, "no leaves available")),
                    Err(e) => Err(e),
                }
            });
        }

        // Wait for all with global timeout
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while let Some(result) = join_set.join_next().await {
                match result {
                    Ok(Ok((i, msg))) => tracing::info!("Task {i}: {msg}"),
                    Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                    Err(e) => panic!("Task panicked: {e:?}"),
                }
            }
        })
        .await
        .expect("Test timed out - possible deadlock");
    }

    #[tokio::test]
    #[allow(clippy::arithmetic_side_effects)]
    async fn test_high_concurrency_reserve_finalize() {
        // Stress test: 50 concurrent payment-like operations (reserve -> finalize)
        // This simulates the parallel_perf benchmark scenario.
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let store = Arc::new(fixture.store);

        // Add many small leaves
        let mut leaves = Vec::new();
        for i in 0..200 {
            leaves.push(create_test_tree_node(&format!("leaf{i}"), 1));
        }
        store.add_leaves(&leaves).await.unwrap();

        // Spawn 50 concurrent reserve->finalize operations
        let start_time = std::time::Instant::now();
        let mut join_set: tokio::task::JoinSet<Result<(i32, &'static str), TreeServiceError>> =
            tokio::task::JoinSet::new();
        for i in 0..50 {
            let store_clone = Arc::clone(&store);
            join_set.spawn(async move {
                // Reserve 1 sat
                let result = store_clone
                    .try_reserve_leaves(
                        Some(&TargetAmounts::new_amount_and_fee(1, None)),
                        true,
                        ReservationPurpose::Payment,
                    )
                    .await?;

                match result {
                    ReserveResult::Success(reservation) => {
                        // Finalize immediately (simulating successful payment)
                        store_clone
                            .finalize_reservation(&reservation.id, None)
                            .await?;
                        Ok((i, "success"))
                    }
                    ReserveResult::InsufficientFunds => Ok((i, "insufficient")),
                    ReserveResult::WaitForPending { .. } => Ok((i, "wait_pending")),
                }
            });
        }

        // Wait for all with timeout
        let mut successes = 0;
        let mut insufficient = 0;
        let timeout_result = tokio::time::timeout(std::time::Duration::from_secs(2 * 60), async {
            while let Some(result) = join_set.join_next().await {
                match result {
                    Ok(Ok((i, status))) => {
                        tracing::debug!("Task {i}: {status}");
                        if status == "success" {
                            successes += 1;
                        } else if status == "insufficient" {
                            insufficient += 1;
                        }
                    }
                    Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                    Err(e) => panic!("Task panicked: {e:?}"),
                }
            }
            (successes, insufficient)
        })
        .await
        .expect("Test timed out after 120s - possible deadlock");

        let elapsed = start_time.elapsed();
        eprintln!(
            "50 concurrent reserve+finalize completed in {:?} ({} successes, {} insufficient)",
            elapsed, timeout_result.0, timeout_result.1
        );

        // With 200 leaves and 50 concurrent requests for 1 sat each,
        // we should have at least some successes
        assert!(
            timeout_result.0 > 0,
            "Expected at least one successful reservation"
        );
    }

    #[tokio::test]
    async fn test_finalize_reservation_blocked_by_write_lock() {
        // Regression: `finalize_reservation` must acquire the same advisory
        // lock as `set_leaves` to serialize them. Without the lock, a
        // concurrent set_leaves could read the spent_leaves snapshot before
        // finalize commits, then upsert the just-spent leaf back as Available.
        //
        // We assert the lock is acquired by holding it manually on a separate
        // connection and verifying that finalize blocks until we release.
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaf = create_test_tree_node("locked_leaf", 100);
        fixture
            .store
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        let reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

        // Hold the advisory lock on a separate connection so finalize must wait.
        // Must use the same key as `acquire_write_lock`.
        let lock_key = fixture.store.lock_key;
        let mut holder = fixture.store.pool.get().await.unwrap();
        let holder_tx = holder.transaction().await.unwrap();
        holder_tx
            .execute("SELECT pg_advisory_xact_lock($1)", &[&lock_key])
            .await
            .unwrap();

        // Spawn finalize — should block on the advisory lock.
        let store = Arc::new(fixture.store);
        let store_for_task = store.clone();
        let res_id = reservation.id.clone();
        let finalize_task =
            tokio::spawn(async move { store_for_task.finalize_reservation(&res_id, None).await });

        // Give finalize a generous chance to acquire the (held) lock. Without
        // the fix it would complete almost instantly; with the fix it must wait.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !finalize_task.is_finished(),
            "finalize_reservation completed while advisory lock was held — \
             the lock is not being acquired"
        );

        // Release the lock.
        holder_tx.commit().await.unwrap();

        // Now finalize should complete shortly.
        tokio::time::timeout(std::time::Duration::from_secs(5), finalize_task)
            .await
            .expect("finalize_reservation did not complete after lock released")
            .unwrap()
            .unwrap();

        // Sanity: leaf is no longer Available (it's been spent).
        let leaves = store.get_leaves().await.unwrap();
        assert!(
            !leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "locked_leaf"),
            "Spent leaf should not be Available"
        );
    }

    #[tokio::test]
    async fn test_add_received_leaves_blocked_by_write_lock() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaf = create_test_tree_node("locked_leaf", 100);

        let lock_key = fixture.store.lock_key;
        let mut holder = fixture.store.pool.get().await.unwrap();
        let holder_tx = holder.transaction().await.unwrap();
        holder_tx
            .execute("SELECT pg_advisory_xact_lock($1)", &[&lock_key])
            .await
            .unwrap();

        let store = Arc::new(fixture.store);
        let store_for_task = store.clone();
        let add_task = tokio::spawn(async move {
            store_for_task
                .add_received_leaves(std::slice::from_ref(&leaf))
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !add_task.is_finished(),
            "add_received_leaves completed while the advisory lock was held"
        );

        holder_tx.commit().await.unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(5), add_task)
            .await
            .expect("add_received_leaves did not complete after the lock was released")
            .unwrap()
            .unwrap();

        let leaves = store.get_leaves().await.unwrap();
        assert!(
            leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "locked_leaf")
        );
    }

    #[tokio::test]
    async fn test_cancel_reservation_blocked_by_write_lock() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaf = create_test_tree_node("locked_leaf", 100);
        fixture
            .store
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        let reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

        let lock_key = fixture.store.lock_key;
        let mut holder = fixture.store.pool.get().await.unwrap();
        let holder_tx = holder.transaction().await.unwrap();
        holder_tx
            .execute("SELECT pg_advisory_xact_lock($1)", &[&lock_key])
            .await
            .unwrap();

        let store = Arc::new(fixture.store);
        let store_for_task = store.clone();
        let res_id = reservation.id.clone();
        let leaves_to_keep = reservation.leaves.clone();
        let cancel_task = tokio::spawn(async move {
            store_for_task
                .cancel_reservation(&res_id, &leaves_to_keep)
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !cancel_task.is_finished(),
            "cancel_reservation completed while advisory lock was held — \
             the lock is not being acquired"
        );

        holder_tx.commit().await.unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(5), cancel_task)
            .await
            .expect("cancel_reservation did not complete after lock released")
            .unwrap()
            .unwrap();

        let leaves = store.get_leaves().await.unwrap();
        assert!(
            leaves
                .available
                .iter()
                .any(|l| l.id.to_string() == "locked_leaf"),
            "Cancelled leaf should be Available again"
        );
    }

    #[tokio::test]
    async fn test_update_reservation_blocked_by_write_lock() {
        let fixture = PostgresTreeStoreTestFixture::new().await;
        let leaf = create_test_tree_node("locked_leaf", 100);
        fixture
            .store
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        let reservation = reserve_leaves(
            &fixture.store,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Swap,
        )
        .await
        .unwrap();

        let lock_key = fixture.store.lock_key;
        let mut holder = fixture.store.pool.get().await.unwrap();
        let holder_tx = holder.transaction().await.unwrap();
        holder_tx
            .execute("SELECT pg_advisory_xact_lock($1)", &[&lock_key])
            .await
            .unwrap();

        let store = Arc::new(fixture.store);
        let store_for_task = store.clone();
        let res_id = reservation.id.clone();
        let swap_output = create_test_tree_node("swap_output", 100);
        let update_task = tokio::spawn(async move {
            store_for_task
                .update_reservation(&res_id, std::slice::from_ref(&swap_output), &[])
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !update_task.is_finished(),
            "update_reservation completed while advisory lock was held — \
             the lock is not being acquired"
        );

        holder_tx.commit().await.unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(5), update_task)
            .await
            .expect("update_reservation did not complete after lock released")
            .unwrap()
            .unwrap();

        let leaves = store.get_leaves().await.unwrap();
        assert!(
            leaves
                .reserved_for_swap
                .iter()
                .any(|l| l.id.to_string() == "swap_output"),
            "Swap output should be reserved"
        );
    }

    // ==================== Multi-tenant isolation ====================

    /// A second 33-byte test identity (must differ from `TEST_IDENTITY`).
    const TEST_IDENTITY_B: [u8; 33] = [
        0x03, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae,
        0xaf, 0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd,
        0xbe, 0xbf, 0xc0,
    ];

    /// Two `PostgresTreeStore` instances with distinct identities sharing one
    /// connection pool / DB. The container must be kept alive for the test.
    struct TwoTenantTreeFixture {
        a: PostgresTreeStore,
        b: PostgresTreeStore,
        #[allow(dead_code)]
        container: ContainerAsync<Postgres>,
    }

    impl TwoTenantTreeFixture {
        async fn new() -> Self {
            let container = Postgres::default()
                .start()
                .await
                .expect("Failed to start PostgreSQL container");

            let host_port = container
                .get_host_port_ipv4(5432)
                .await
                .expect("Failed to get host port");

            let connection_string = format!(
                "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
            );

            let config = PostgresStorageConfig::with_defaults(connection_string);
            let pool = create_pool(&config).expect("Failed to create pool");

            let a = PostgresTreeStore::from_pool(pool.clone(), &TEST_IDENTITY, true)
                .await
                .expect("Failed to create tenant A");
            let b = PostgresTreeStore::from_pool(pool, &TEST_IDENTITY_B, true)
                .await
                .expect("Failed to create tenant B");

            Self { a, b, container }
        }
    }

    /// End-to-end isolation: every `TreeStore` method must keep tenants A and B
    /// from observing each other's data. Exercises leaves, reservations, the
    /// finalize→spent path, and the per-tenant swap-status row, asserting that
    /// writes by A are invisible to B (and vice versa). Uses identical leaf
    /// IDs across tenants to also confirm the composite primary keys land.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn test_two_tenant_isolation() {
        let fx = TwoTenantTreeFixture::new().await;

        // --- add_leaves: same IDs, different per-tenant values ---
        let leaves_a = vec![
            create_test_tree_node("shared_leaf_1", 100),
            create_test_tree_node("shared_leaf_2", 200),
        ];
        let leaves_b = vec![
            create_test_tree_node("shared_leaf_1", 1_000),
            create_test_tree_node("shared_leaf_2", 2_000),
            create_test_tree_node("only_b_leaf", 500),
        ];
        fx.a.add_leaves(&leaves_a).await.unwrap();
        fx.b.add_leaves(&leaves_b).await.unwrap();

        // get_leaves only returns the calling tenant's rows.
        let view_a = fx.a.get_leaves().await.unwrap();
        let view_b = fx.b.get_leaves().await.unwrap();
        assert_eq!(view_a.available.len(), 2, "A sees its 2 leaves");
        assert_eq!(view_b.available.len(), 3, "B sees its 3 leaves");
        assert!(
            !view_a
                .available
                .iter()
                .any(|l| l.id.to_string() == "only_b_leaf")
        );
        assert_eq!(
            view_a.available.iter().map(|l| l.value).sum::<u64>(),
            300,
            "A's total reflects A's amounts only"
        );
        assert_eq!(
            view_b.available.iter().map(|l| l.value).sum::<u64>(),
            3_500,
            "B's total reflects B's amounts only"
        );

        // get_available_balance respects scoping.
        assert_eq!(fx.a.get_available_balance().await.unwrap(), 300);
        assert_eq!(fx.b.get_available_balance().await.unwrap(), 3_500);

        // --- reserve_leaves on A must not consume B's leaves ---
        let res_a = reserve_leaves(
            &fx.a,
            Some(&TargetAmounts::new_amount_and_fee(100, None)),
            true,
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();
        assert_eq!(res_a.leaves.len(), 1);

        // B sees no reservations and its full balance is intact.
        let view_b = fx.b.get_leaves().await.unwrap();
        assert!(view_b.reserved_for_payment.is_empty());
        assert_eq!(view_b.available.len(), 3);
        assert_eq!(fx.b.get_available_balance().await.unwrap(), 3_500);

        // A sees its reservation; available is reduced.
        let view_a = fx.a.get_leaves().await.unwrap();
        assert_eq!(view_a.reserved_for_payment.len(), 1);
        assert_eq!(view_a.available.len(), 1);

        // --- finalize on A (spent marker) does not touch B's identical-ID leaf ---
        fx.a.finalize_reservation(&res_a.id, None).await.unwrap();

        // The just-spent leaf is gone from A but still present in B (different
        // composite PK, different spent-marker scope).
        let view_a = fx.a.get_leaves().await.unwrap();
        assert!(
            !view_a
                .available
                .iter()
                .any(|l| l.id.to_string() == "shared_leaf_1")
        );
        let view_b = fx.b.get_leaves().await.unwrap();
        assert!(
            view_b
                .available
                .iter()
                .any(|l| l.id.to_string() == "shared_leaf_1"),
            "B's shared_leaf_1 must survive A's finalize"
        );

        // --- set_leaves on A must not touch B's data ---
        let refresh_start = SystemTime::now();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let refresh_a = vec![create_test_tree_node("a_only_post_refresh", 42)];
        fx.a.set_leaves(&refresh_a, &[], refresh_start)
            .await
            .unwrap();

        let view_a = fx.a.get_leaves().await.unwrap();
        assert_eq!(view_a.available.len(), 1);
        assert_eq!(view_a.available[0].id.to_string(), "a_only_post_refresh");
        let view_b = fx.b.get_leaves().await.unwrap();
        assert_eq!(view_b.available.len(), 3, "B unaffected by A's set_leaves");

        // --- B can perform a swap-finalize without A's swap-status row ever
        // existing (lazy upsert per tenant). B's reservation must not block A. ---
        let res_b_swap = reserve_leaves(
            &fx.b,
            Some(&TargetAmounts::new_amount_and_fee(1_000, None)),
            true,
            ReservationPurpose::Swap,
        )
        .await
        .unwrap();
        let view_a = fx.a.get_leaves().await.unwrap();
        assert!(
            view_a.reserved_for_swap.is_empty(),
            "A must not see B's swap reservation"
        );
        let new_b_leaf = create_test_tree_node("b_swap_change", 600);
        fx.b.finalize_reservation(&res_b_swap.id, Some(&[new_b_leaf]))
            .await
            .unwrap();

        // A is still entirely unaffected.
        let view_a = fx.a.get_leaves().await.unwrap();
        assert_eq!(view_a.available.len(), 1);
        assert_eq!(view_a.available[0].id.to_string(), "a_only_post_refresh");
    }
}
