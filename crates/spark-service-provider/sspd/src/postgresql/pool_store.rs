#![allow(clippy::needless_raw_string_hashes)]

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use bitcoin::{OutPoint, Txid};
use chrono::{DateTime, Utc};
use deadpool_postgres::Pool;
use spark::tree::{LeafPedigree, TreeNode, TreeNodeId};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use super::{LeafStoreError, PostgresLeafStore, execute, query, query_opt};

use crate::leaves::LeafSigningKeys;
use crate::pool::repository::{DepositTree, DepositTx, FundingBump, TreeNodes};
use crate::wallet::onchain::record_spends;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

struct DepositTreeRow {
    txid: String,
    raw_tx: Vec<u8>,
    fee_sats: i64,
    stored_height: i64,
    bump_tx: Option<Vec<u8>>,
    bump_fee_sats: Option<i64>,
    bump_height: Option<i64>,
    vout: Option<i32>,
    deposit_address: Option<String>,
    denomination: Option<i64>,
    leaf_count: Option<i32>,
}

impl TryFrom<&Row> for DepositTreeRow {
    type Error = tokio_postgres::Error;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            txid: row.try_get("txid")?,
            raw_tx: row.try_get("raw_tx")?,
            fee_sats: row.try_get("fee_sats")?,
            stored_height: row.try_get("stored_height")?,
            bump_tx: row.try_get("bump_tx")?,
            bump_fee_sats: row.try_get("bump_fee_sats")?,
            bump_height: row.try_get("bump_height")?,
            vout: row.try_get("vout")?,
            deposit_address: row.try_get("deposit_address")?,
            denomination: row.try_get("denomination")?,
            leaf_count: row.try_get("leaf_count")?,
        })
    }
}

pub struct PoolRepository {
    pool: Arc<Pool>,
}

impl PoolRepository {
    pub fn new(pool: Arc<Pool>) -> Self {
        Self { pool }
    }

    /// Stores a funding transaction, its trees, the wallet coins it spends and the id
    /// each leaf's signing key derives from, in one database transaction.
    pub async fn insert_deposit(
        &self,
        deposit: &DepositTx,
        nodes: &[TreeNodes],
        signing_leaf_ids: &[(TreeNodeId, TreeNodeId)],
    ) -> Result<(), BoxError> {
        let txid = deposit.tx.compute_txid();
        let mut client = self.pool.get().await?;
        let db = client.transaction().await?;
        execute(
            &db,
            r#"INSERT INTO brz_ssp_spark_pool_deposit_txs (txid, raw_tx, fee_sats, stored_height)
               VALUES ($1, $2, $3, $4)"#,
            &[
                &txid.to_string(),
                &bitcoin::consensus::serialize(&deposit.tx),
                &deposit.fee_sats.cast_signed(),
                &deposit.stored_height.cast_signed(),
            ],
        )
        .await?;
        let trees: Vec<_> = deposit.trees.iter().zip(nodes).collect();
        let vouts: Vec<i32> = trees
            .iter()
            .map(|(tree, _)| tree.outpoint.vout.cast_signed())
            .collect();
        let addresses: Vec<&str> = trees
            .iter()
            .map(|(tree, _)| tree.deposit_address.as_str())
            .collect();
        let denominations: Vec<i64> = trees
            .iter()
            .map(|(tree, _)| tree.denomination.cast_signed())
            .collect();
        let leaf_counts: Vec<i32> = trees
            .iter()
            .map(|(tree, _)| tree.leaf_count.cast_signed())
            .collect();
        let leaves: Vec<_> = trees.iter().map(|(_, n)| Json(&n.leaves)).collect();
        let branches: Vec<_> = trees.iter().map(|(_, n)| Json(&n.branches)).collect();
        execute(
            &db,
            r#"INSERT INTO brz_ssp_spark_pool_deposit_trees
               (txid, vout, deposit_address, denomination, leaf_count, leaves, branches)
               SELECT $1, tree.*
               FROM UNNEST($2::int[], $3::text[], $4::bigint[], $5::int[], $6::jsonb[],
                           $7::jsonb[])
                    AS tree (vout, deposit_address, denomination, leaf_count, leaves, branches)"#,
            &[
                &txid.to_string(),
                &vouts,
                &addresses,
                &denominations,
                &leaf_counts,
                &leaves,
                &branches,
            ],
        )
        .await?;
        let (node_ids, deposit_leaf_ids): (Vec<String>, Vec<String>) = signing_leaf_ids
            .iter()
            .map(|(node_id, leaf_id)| (node_id.to_string(), leaf_id.to_string()))
            .unzip();
        execute(
            &db,
            r#"INSERT INTO brz_ssp_spark_leaf_id_map (node_id, deposit_leaf_id)
               SELECT * FROM UNNEST($1::text[], $2::text[])"#,
            &[&node_ids, &deposit_leaf_ids],
        )
        .await?;
        let inputs: Vec<OutPoint> = deposit.tx.input.iter().map(|i| i.previous_output).collect();
        record_spends(&db, &txid, &inputs).await?;
        db.commit().await?;
        Ok(())
    }

    /// Every funding transaction with a tree not yet in the pool or fee bump children
    /// not yet settled, carrying only those trees and its latest child.
    pub async fn open_deposits(&self) -> Result<Vec<DepositTx>, BoxError> {
        let rows = query(
            &self.pool.get().await?,
            r#"SELECT t.txid, t.raw_tx, t.fee_sats, t.stored_height,
                      b.raw_tx AS bump_tx, b.fee_sats AS bump_fee_sats, b.height AS bump_height,
                      d.vout, d.deposit_address, d.denomination, d.leaf_count
                   FROM brz_ssp_spark_pool_deposit_txs t
                   LEFT JOIN brz_ssp_spark_pool_deposit_trees d ON d.txid = t.txid AND NOT d.pooled
                   LEFT JOIN LATERAL (
                       SELECT raw_tx, fee_sats, height
                       FROM brz_ssp_spark_pool_funding_bumps
                       WHERE funding_txid = t.txid
                       ORDER BY created_at DESC
                       LIMIT 1
                   ) b ON TRUE
                   WHERE d.txid IS NOT NULL OR t.bump_pending
                   ORDER BY t.created_at, d.vout"#,
            &[],
        )
        .await?;

        let mut deposits: Vec<DepositTx> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for row in &rows {
            let row = DepositTreeRow::try_from(row)?;
            let position = if let Some(position) = index.get(&row.txid) {
                *position
            } else {
                let position = deposits.len();
                let latest_bump = match (row.bump_tx, row.bump_fee_sats, row.bump_height) {
                    (Some(tx), Some(fee_sats), Some(height)) => Some(FundingBump {
                        tx: bitcoin::consensus::deserialize(&tx)?,
                        fee_sats: fee_sats.cast_unsigned(),
                        height: height.cast_unsigned(),
                    }),
                    _ => None,
                };
                index.insert(row.txid.clone(), position);
                deposits.push(DepositTx {
                    tx: bitcoin::consensus::deserialize(&row.raw_tx)?,
                    fee_sats: row.fee_sats.cast_unsigned(),
                    stored_height: row.stored_height.cast_unsigned(),
                    latest_bump,
                    trees: Vec::new(),
                });
                position
            };
            if let (Some(vout), Some(deposit_address), Some(denomination), Some(leaf_count)) = (
                row.vout,
                row.deposit_address,
                row.denomination,
                row.leaf_count,
            ) && let Some(deposit) = deposits.get_mut(position)
            {
                deposit.trees.push(DepositTree {
                    outpoint: OutPoint {
                        txid: Txid::from_str(&row.txid)?,
                        vout: vout.cast_unsigned(),
                    },
                    deposit_address,
                    denomination: denomination.cast_unsigned(),
                    leaf_count: leaf_count.cast_unsigned(),
                });
            }
        }
        Ok(deposits)
    }

    /// Stores a fee bump child of funding transaction `funding_txid` with the wallet
    /// coins it spends. Earlier children keep theirs: any of them can still confirm.
    pub async fn add_bump(&self, funding_txid: &Txid, bump: &FundingBump) -> Result<(), BoxError> {
        let txid = bump.tx.compute_txid();
        let mut client = self.pool.get().await?;
        let db = client.transaction().await?;
        execute(
            &db,
            r#"INSERT INTO brz_ssp_spark_pool_funding_bumps (txid, funding_txid, raw_tx, fee_sats, height)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT DO NOTHING"#,
            &[
                &txid.to_string(),
                &funding_txid.to_string(),
                &bitcoin::consensus::serialize(&bump.tx),
                &bump.fee_sats.cast_signed(),
                &bump.height.cast_signed(),
            ],
        )
        .await?;
        execute(
            &db,
            r#"UPDATE brz_ssp_spark_pool_deposit_txs SET bump_pending = TRUE WHERE txid = $1"#,
            &[&funding_txid.to_string()],
        )
        .await?;
        let inputs: Vec<OutPoint> = bump.tx.input.iter().map(|i| i.previous_output).collect();
        record_spends(&db, &txid, &inputs).await?;
        db.commit().await?;
        Ok(())
    }

    /// Drops every fee bump child of `funding_txid` but `confirmed`, and frees the
    /// wallet coins only they spend.
    pub async fn settle_bumps(
        &self,
        funding_txid: &Txid,
        confirmed: &Txid,
    ) -> Result<(), BoxError> {
        let mut client = self.pool.get().await?;
        let db = client.transaction().await?;
        let lost = query(
            &db,
            r#"DELETE FROM brz_ssp_spark_pool_funding_bumps
               WHERE funding_txid = $1 AND txid <> $2
               RETURNING txid"#,
            &[&funding_txid.to_string(), &confirmed.to_string()],
        )
        .await?
        .iter()
        .map(|row| row.try_get(0))
        .collect::<Result<Vec<String>, _>>()?;
        execute(
            &db,
            r#"DELETE FROM brz_ssp_onchain_wallet_spends WHERE spending_txid = ANY($1)"#,
            &[&lost],
        )
        .await?;
        execute(
            &db,
            r#"UPDATE brz_ssp_spark_pool_deposit_txs SET bump_pending = FALSE WHERE txid = $1"#,
            &[&funding_txid.to_string()],
        )
        .await?;
        db.commit().await?;
        Ok(())
    }

    /// Deletes a funding transaction, its trees and its fee bump children, and frees
    /// the wallet coins they spend.
    pub async fn retire_deposit(&self, deposit: &DepositTx) -> Result<(), BoxError> {
        let txid = deposit.tx.compute_txid().to_string();
        let mut client = self.pool.get().await?;
        let db = client.transaction().await?;
        execute(
            &db,
            r#"DELETE FROM brz_ssp_onchain_wallet_spends
               WHERE spending_txid = $1
               OR spending_txid IN (SELECT txid FROM brz_ssp_spark_pool_funding_bumps WHERE funding_txid = $1)"#,
            &[&txid],
        )
        .await?;
        execute(
            &db,
            r#"DELETE FROM brz_ssp_spark_pool_deposit_trees WHERE txid = $1"#,
            &[&txid],
        )
        .await?;
        execute(
            &db,
            r#"DELETE FROM brz_ssp_spark_pool_deposit_txs WHERE txid = $1"#,
            &[&txid],
        )
        .await?;
        db.commit().await?;
        Ok(())
    }

    /// Returns `None` when the store has no tree on `outpoint`.
    pub async fn tree_nodes(&self, outpoint: &OutPoint) -> Result<Option<TreeNodes>, BoxError> {
        let row = query_opt(
            &self.pool.get().await?,
            r#"SELECT leaves, branches FROM brz_ssp_spark_pool_deposit_trees WHERE txid = $1 AND vout = $2"#,
            &[&outpoint.txid.to_string(), &outpoint.vout.cast_signed()],
        )
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Json(leaves) = row.try_get(0)?;
        let Json(branches) = row.try_get(1)?;
        Ok(Some(TreeNodes { leaves, branches }))
    }

    /// Returns the leaves of the trees the SSP created, and then the leaves of
    /// the other trees.
    pub async fn partition_by_creator(
        &self,
        leaves: Vec<LeafPedigree>,
    ) -> Result<(Vec<LeafPedigree>, Vec<LeafPedigree>), BoxError> {
        let funding: Vec<OutPoint> = leaves.iter().filter_map(funding_output).collect();
        let created = self.trees_among(&funding).await?;
        Ok(leaves
            .into_iter()
            .partition(|leaf| funding_output(leaf).is_some_and(|output| created.contains(&output))))
    }

    async fn trees_among(&self, outputs: &[OutPoint]) -> Result<HashSet<OutPoint>, BoxError> {
        let txids: Vec<String> = outputs.iter().map(|o| o.txid.to_string()).collect();
        let vouts: Vec<i32> = outputs.iter().map(|o| o.vout.cast_signed()).collect();
        let rows = query(
            &self.pool.get().await?,
            r#"SELECT tree.txid, tree.vout
               FROM brz_ssp_spark_pool_deposit_trees tree
               JOIN UNNEST($1::text[], $2::int[]) AS output (txid, vout)
                 ON output.txid = tree.txid AND output.vout = tree.vout"#,
            &[&txids, &vouts],
        )
        .await?;
        rows.iter()
            .map(|row| {
                let txid: &str = row.try_get(0)?;
                let vout: i32 = row.try_get(1)?;
                Ok(OutPoint::new(Txid::from_str(txid)?, vout.cast_unsigned()))
            })
            .collect()
    }

    /// Returns `false`, and changes nothing, for a tree that is pooled already.
    pub async fn pool_tree(
        &self,
        outpoint: &OutPoint,
        leaf_store: &PostgresLeafStore,
        leaves: &[LeafPedigree],
        queried_at: DateTime<Utc>,
    ) -> Result<bool, LeafStoreError> {
        let mut client = self.pool.get().await?;
        let db = client.transaction().await?;
        let marked = execute(
            &db,
            r#"UPDATE brz_ssp_spark_pool_deposit_trees SET pooled = TRUE
               WHERE txid = $1 AND vout = $2 AND NOT pooled"#,
            &[&outpoint.txid.to_string(), &outpoint.vout.cast_signed()],
        )
        .await?;
        if marked == 0 {
            return Ok(false);
        }
        leaf_store.insert_leaves(&db, leaves).await?;
        let reported: Vec<TreeNode> = leaves.iter().map(|leaf| leaf.leaf.clone()).collect();
        leaf_store.observe(&db, &reported, queried_at).await?;
        db.commit().await?;
        leaf_store.wake_spend_check();
        Ok(true)
    }
}

/// The output that the node transaction of the tree's root spends.
fn funding_output(leaf: &LeafPedigree) -> Option<OutPoint> {
    let root = leaf.ancestors.last().unwrap_or(&leaf.leaf);
    root.node_tx
        .input
        .first()
        .map(|input| input.previous_output)
}

#[async_trait::async_trait]
impl LeafSigningKeys for PoolRepository {
    async fn mark_signing_under_node_id(&self, node_ids: &[String]) -> Result<(), String> {
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"DELETE FROM brz_ssp_spark_leaf_id_map WHERE node_id = ANY($1)"#,
            &[&node_ids],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn get_signing_leaf_ids(
        &self,
        node_ids: &[String],
    ) -> Result<HashMap<String, String>, String> {
        let rows = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT node_id, deposit_leaf_id FROM brz_ssp_spark_leaf_id_map
               WHERE node_id = ANY($1)"#,
            &[&node_ids],
        )
        .await
        .map_err(|e| e.to_string())?;
        rows.iter()
            .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
            .collect::<Result<_, tokio_postgres::Error>>()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests;
