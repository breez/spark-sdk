#![allow(clippy::needless_raw_string_hashes)]

use std::collections::HashMap;
use std::sync::Arc;

use deadpool_postgres::Pool;
use spark::services::TransferId;
use tokio_postgres::Row;
use uuid::Uuid;

use super::{execute, query, query_one, query_opt, transfer_uuid};
use crate::swap::SwapStore;
use crate::swap::repository::{SwapDetail, SwapLeaf, SwapRecord};

const DIRECTION_OUTBOUND: &str = "outbound";
const DIRECTION_INBOUND: &str = "inbound";

pub struct SwapRepository {
    pool: Arc<Pool>,
}

impl SwapRepository {
    pub fn new(pool: Arc<Pool>) -> Self {
        Self { pool }
    }
}

const SWAP_COLUMNS: &str = "id, user_identity_public_key, user_transfer_id, counter_transfer_id, \
     total_amount_sats, target_amount_sats, fee_sats";

fn swap_record(row: &Row) -> Result<SwapRecord, tokio_postgres::Error> {
    let user_transfer_id: Uuid = row.try_get(2)?;
    let counter_transfer_id: Uuid = row.try_get(3)?;
    Ok(SwapRecord {
        id: row.try_get(0)?,
        user_identity_public_key: row.try_get(1)?,
        user_transfer_id: TransferId::from_bytes(user_transfer_id.into_bytes()),
        counter_transfer_id: TransferId::from_bytes(counter_transfer_id.into_bytes()),
        total_amount_sats: row.try_get(4)?,
        target_amount_sats: row.try_get(5)?,
        fee_sats: row.try_get(6)?,
    })
}

fn swap_records(rows: &[Row]) -> Result<Vec<SwapRecord>, String> {
    rows.iter()
        .map(swap_record)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}

fn leaf_columns(leaves: &[SwapLeaf]) -> (Vec<&str>, Vec<i64>) {
    leaves
        .iter()
        .map(|leaf| (leaf.leaf_id.as_str(), leaf.value_sats))
        .unzip()
}

impl SwapRepository {
    async fn with_leaves(&self, swaps: Vec<SwapRecord>) -> Result<Vec<SwapDetail>, String> {
        let ids: Vec<&str> = swaps.iter().map(|swap| swap.id.as_str()).collect();
        let leaves: Vec<(String, String, String, i64)> = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT swap_id, direction, leaf_id, value_sats FROM brz_ssp_swap_leaves
               WHERE swap_id = ANY($1)
               ORDER BY swap_id, direction, leaf_id"#,
            &[&ids],
        )
        .await
        .and_then(|rows| {
            rows.iter()
                .map(|row| {
                    Ok((
                        row.try_get(0)?,
                        row.try_get(1)?,
                        row.try_get(2)?,
                        row.try_get(3)?,
                    ))
                })
                .collect()
        })
        .map_err(|e| e.to_string())?;
        let mut by_swap: HashMap<String, (Vec<SwapLeaf>, Vec<SwapLeaf>)> = HashMap::new();
        for (swap_id, direction, leaf_id, value_sats) in leaves {
            let (outbound, inbound) = by_swap.entry(swap_id).or_default();
            let leaf = SwapLeaf {
                leaf_id,
                value_sats,
            };
            if direction == DIRECTION_INBOUND {
                inbound.push(leaf);
            } else {
                outbound.push(leaf);
            }
        }
        Ok(swaps
            .into_iter()
            .map(|swap| {
                let (outbound, inbound) = by_swap.remove(&swap.id).unwrap_or_default();
                SwapDetail {
                    swap,
                    outbound,
                    inbound,
                }
            })
            .collect())
    }
}

#[async_trait::async_trait]
impl SwapStore for SwapRepository {
    async fn insert_swap(&self, swap: &SwapRecord) -> Result<(), String> {
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"INSERT INTO brz_ssp_swaps
               (id, user_identity_public_key, user_transfer_id, counter_transfer_id,
                total_amount_sats, target_amount_sats, fee_sats)
               VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            &[
                &swap.id,
                &swap.user_identity_public_key,
                &transfer_uuid(&swap.user_transfer_id),
                &transfer_uuid(&swap.counter_transfer_id),
                &swap.total_amount_sats,
                &swap.target_amount_sats,
                &swap.fee_sats,
            ],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn get_by_user_transfer_id(
        &self,
        user_transfer_id: &str,
    ) -> Result<Option<SwapRecord>, String> {
        let user_transfer_id = Uuid::parse_str(user_transfer_id).map_err(|e| e.to_string())?;
        let row = query_opt(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            &format!("SELECT {SWAP_COLUMNS} FROM brz_ssp_swaps WHERE user_transfer_id = $1"),
            &[&user_transfer_id],
        )
        .await
        .map_err(|e| e.to_string())?;
        row.as_ref()
            .map(swap_record)
            .transpose()
            .map_err(|e| e.to_string())
    }

    async fn get_by_user_transfer_ids(
        &self,
        user_transfer_ids: &[String],
    ) -> Result<Vec<SwapRecord>, String> {
        let user_transfer_ids: Vec<Uuid> = user_transfer_ids
            .iter()
            .filter_map(|id| Uuid::parse_str(id).ok())
            .collect();
        let rows = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            &format!("SELECT {SWAP_COLUMNS} FROM brz_ssp_swaps WHERE user_transfer_id = ANY($1)"),
            &[&user_transfer_ids],
        )
        .await
        .map_err(|e| e.to_string())?;
        swap_records(&rows)
    }

    async fn delete_swap(&self, swap_id: &str) -> Result<(), String> {
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"DELETE FROM brz_ssp_swaps WHERE id = $1"#,
            &[&swap_id],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn get_unclaimed_swaps(&self) -> Result<Vec<SwapRecord>, String> {
        let rows = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            &format!(
                "SELECT {SWAP_COLUMNS} FROM brz_ssp_swaps WHERE NOT claimed ORDER BY created_at"
            ),
            &[],
        )
        .await
        .map_err(|e| e.to_string())?;
        swap_records(&rows)
    }

    async fn has_unclaimed_swaps(&self) -> Result<bool, String> {
        query_one(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            "SELECT EXISTS (SELECT 1 FROM brz_ssp_swaps WHERE NOT claimed)",
            &[],
        )
        .await
        .and_then(|row| row.try_get(0))
        .map_err(|e| e.to_string())
    }

    async fn list_swaps(&self, limit: u32) -> Result<Vec<SwapDetail>, String> {
        let rows = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            &format!("SELECT {SWAP_COLUMNS} FROM brz_ssp_swaps ORDER BY created_at DESC LIMIT $1"),
            &[&i64::from(limit)],
        )
        .await
        .map_err(|e| e.to_string())?;
        self.with_leaves(swap_records(&rows)?).await
    }

    async fn counter_transfers_among(
        &self,
        transfer_ids: &[String],
    ) -> Result<std::collections::HashSet<String>, String> {
        let transfer_ids = transfer_ids
            .iter()
            .map(|id| Uuid::parse_str(id))
            .collect::<Result<Vec<Uuid>, _>>()
            .map_err(|e| e.to_string())?;
        let ids = query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            "SELECT counter_transfer_id::text FROM brz_ssp_swaps
             WHERE counter_transfer_id = ANY($1)",
            &[&transfer_ids],
        )
        .await
        .map_err(|e| e.to_string())?;
        ids.iter()
            .map(|row| row.try_get(0))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())
    }

    async fn record_outbound_leaves(
        &self,
        swap_id: &str,
        outbound_leaves: &[SwapLeaf],
    ) -> Result<(), String> {
        let (leaf_ids, values) = leaf_columns(outbound_leaves);
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"INSERT INTO brz_ssp_swap_leaves (swap_id, direction, leaf_id, value_sats)
               SELECT $1, $2, leaf.leaf_id, leaf.value_sats
               FROM UNNEST($3::text[], $4::bigint[]) AS leaf (leaf_id, value_sats)
               ON CONFLICT (swap_id, direction, leaf_id) DO NOTHING"#,
            &[&swap_id, &DIRECTION_OUTBOUND, &leaf_ids, &values],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn record_inbound_leaves(
        &self,
        swap_id: &str,
        inbound_leaves: &[SwapLeaf],
    ) -> Result<(), String> {
        let (leaf_ids, values) = leaf_columns(inbound_leaves);
        // Postgres stores the leaves and marks the swap claimed in one
        // statement, so it does both or neither.
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"WITH stored AS (
                   INSERT INTO brz_ssp_swap_leaves (swap_id, direction, leaf_id, value_sats)
                   SELECT $1, $2, leaf.leaf_id, leaf.value_sats
                   FROM UNNEST($3::text[], $4::bigint[]) AS leaf (leaf_id, value_sats)
                   ON CONFLICT (swap_id, direction, leaf_id) DO NOTHING
               )
               UPDATE brz_ssp_swaps SET claimed = TRUE WHERE id = $1"#,
            &[&swap_id, &DIRECTION_INBOUND, &leaf_ids, &values],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
