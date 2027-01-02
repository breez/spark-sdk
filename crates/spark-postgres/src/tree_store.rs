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
    ReservationPurpose, ReserveResult, StoreInstant, TargetAmounts, TreeNode, TreeNodeId,
    TreeNodeStatus, TreeServiceError, TreeStore, VerifiedLeafKeys, assemble_exit_chains,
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

    async fn reservation_ids(
        &self,
        purpose: ReservationPurpose,
    ) -> Result<Vec<LeavesReservationId>, TreeServiceError> {
        let client = self.pool.get().await.map_err(map_err)?;
        let rows = client
            .query(
                "SELECT id FROM brz_tree_reservations WHERE user_id = $1 AND purpose = $2",
                &[&self.identity, &purpose.to_string()],
            )
            .await
            .map_err(map_err)?;
        Ok(rows.into_iter().map(|row| row.get(0)).collect())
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
        refresh_started_at: StoreInstant,
    ) -> Result<(), TreeServiceError> {
        let refresh_timestamp: chrono::DateTime<chrono::Utc> =
            refresh_started_at.to_system_time().into();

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

        tx.execute(
            "DELETE FROM brz_tree_reservations WHERE user_id = $1 AND id = $2",
            &[&self.identity, id],
        )
        .await
        .map_err(map_err)?;

        // Only the leaves are re-inserted: their ancestors stayed in the ancestor
        // table the whole time they were reserved.
        self.batch_upsert_leaves(&tx, leaves_to_keep, false, None)
            .await?;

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

    async fn read_clock(&self) -> Result<SystemTime, TreeServiceError> {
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

    /// Batch inserts spent leaf markers using UNNEST. A leaf spent again keeps
    /// the later time: a refresh that started between the two spends still
    /// reports it.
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
            ON CONFLICT (user_id, leaf_id) DO UPDATE SET spent_at = NOW()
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
mod tests;
