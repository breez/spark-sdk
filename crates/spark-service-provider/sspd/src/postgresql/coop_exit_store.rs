#![allow(clippy::needless_raw_string_hashes)]

use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use bitcoin::secp256k1::PublicKey;
use deadpool_postgres::Pool;
use spark::services::TransferId;
use tokio_postgres::Row;
use uuid::Uuid;

use super::{execute, query, query_one, query_opt, transfer_uuid};
use crate::coop_exit::repository::{CoopExitRecord, CoopExitStore};
use crate::wallet::onchain::record_spends;

struct CoopExitRow {
    id: String,
    user_identity_public_key: Vec<u8>,
    user_transfer_id: Uuid,
    withdrawal_address: String,
    amount_sats: i64,
    fee_sats: i64,
    raw_coop_exit_tx: Vec<u8>,
    raw_connector_tx: Vec<u8>,
    coop_exit_txid: String,
    prevouts: String,
    completed: bool,
    broadcast_txid: Option<String>,
    leaves_claimed: bool,
    settled: bool,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl TryFrom<&Row> for CoopExitRow {
    type Error = tokio_postgres::Error;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            user_identity_public_key: row.try_get("user_identity_public_key")?,
            user_transfer_id: row.try_get("user_transfer_id")?,
            withdrawal_address: row.try_get("withdrawal_address")?,
            amount_sats: row.try_get("amount_sats")?,
            fee_sats: row.try_get("fee_sats")?,
            raw_coop_exit_tx: row.try_get("raw_coop_exit_tx")?,
            raw_connector_tx: row.try_get("raw_connector_tx")?,
            coop_exit_txid: row.try_get("coop_exit_txid")?,
            prevouts: row.try_get("prevouts")?,
            completed: row.try_get("completed")?,
            broadcast_txid: row.try_get("broadcast_txid")?,
            leaves_claimed: row.try_get("leaves_claimed")?,
            settled: row.try_get("settled")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

impl TryFrom<CoopExitRow> for CoopExitRecord {
    type Error = String;

    fn try_from(row: CoopExitRow) -> Result<Self, String> {
        Ok(CoopExitRecord {
            id: row.id,
            user_identity_public_key: PublicKey::from_slice(&row.user_identity_public_key)
                .map_err(|e| format!("invalid user public key: {e}"))?,
            user_transfer_id: TransferId::from_str(&row.user_transfer_id.to_string())
                .map_err(|e| format!("invalid transfer id: {e}"))?,
            withdrawal_address: row.withdrawal_address,
            amount_sats: u64::try_from(row.amount_sats)
                .map_err(|e| format!("invalid amount: {e}"))?,
            fee_sats: u64::try_from(row.fee_sats).map_err(|e| format!("invalid fee: {e}"))?,
            raw_coop_exit_tx: row.raw_coop_exit_tx,
            raw_connector_tx: row.raw_connector_tx,
            coop_exit_txid: row.coop_exit_txid,
            prevouts: serde_json::from_str(&row.prevouts)
                .map_err(|e| format!("invalid prevouts json: {e}"))?,
            completed: row.completed,
            broadcast_txid: row.broadcast_txid,
            leaves_claimed: row.leaves_claimed,
            settled: row.settled,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

fn sats_to_i64(sats: u64) -> Result<i64, String> {
    i64::try_from(sats).map_err(|e| format!("amount exceeds i64: {e}"))
}

fn coop_exit(row: &Row) -> Result<CoopExitRecord, String> {
    CoopExitRow::try_from(row)
        .map_err(|e| e.to_string())?
        .try_into()
}

pub struct PostgresCoopExitStore {
    pool: Arc<Pool>,
}

impl PostgresCoopExitStore {
    pub fn new(pool: Arc<Pool>) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl CoopExitStore for PostgresCoopExitStore {
    async fn insert(&self, record: &CoopExitRecord, leaf_ids: &[String]) -> Result<(), String> {
        let prevouts_json = serde_json::to_string(&record.prevouts)
            .map_err(|e| format!("failed to serialize prevouts: {e}"))?;
        let txid = bitcoin::Txid::from_str(&record.coop_exit_txid)
            .map_err(|e| format!("invalid coop exit txid: {e}"))?;
        let outpoints = record
            .prevouts
            .iter()
            .map(|p| {
                Ok(bitcoin::OutPoint {
                    txid: bitcoin::Txid::from_str(&p.txid)
                        .map_err(|e| format!("invalid prevout txid: {e}"))?,
                    vout: p.vout,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut client = self.pool.get().await.map_err(|e| e.to_string())?;
        let db = client.transaction().await.map_err(|e| e.to_string())?;
        execute(
            &db,
            r#"INSERT INTO brz_ssp_coop_exit_requests
               (id, user_identity_public_key, user_transfer_id, withdrawal_address,
                amount_sats, fee_sats, raw_coop_exit_tx, raw_connector_tx, coop_exit_txid,
                prevouts)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)"#,
            &[
                &record.id,
                &record.user_identity_public_key.serialize().to_vec(),
                &transfer_uuid(&record.user_transfer_id),
                &record.withdrawal_address,
                &sats_to_i64(record.amount_sats)?,
                &sats_to_i64(record.fee_sats)?,
                &record.raw_coop_exit_tx.as_slice(),
                &record.raw_connector_tx.as_slice(),
                &record.coop_exit_txid,
                &prevouts_json,
            ],
        )
        .await
        .map_err(|e| e.to_string())?;
        record_spends(&db, &txid, &outpoints)
            .await
            .map_err(|e| e.to_string())?;
        // The connector tx's spend is recorded too: if the wallet spent the exit's
        // connector output, the connector tx and the leaf refunds built on it could
        // never confirm.
        let connector = connector_tx(&record.raw_connector_tx)?;
        let connector_inputs: Vec<bitcoin::OutPoint> = connector
            .input
            .iter()
            .map(|input| input.previous_output)
            .collect();
        record_spends(&db, &connector.compute_txid(), &connector_inputs)
            .await
            .map_err(|e| e.to_string())?;
        execute(
            &db,
            r#"INSERT INTO brz_ssp_coop_exit_leaves (leaf_id, request_id)
               SELECT UNNEST($1::text[]), $2"#,
            &[&leaf_ids, &record.id],
        )
        .await
        .map_err(|e| e.to_string())?;
        db.commit().await.map_err(|e| e.to_string())
    }

    async fn any_leaf_in_open_request(&self, leaf_ids: &[String]) -> Result<bool, String> {
        query_one(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT EXISTS (SELECT 1 FROM brz_ssp_coop_exit_leaves WHERE leaf_id = ANY($1))"#,
            &[&leaf_ids],
        )
        .await
        .and_then(|row| row.try_get(0))
        .map_err(|e| e.to_string())
    }

    async fn abandon(&self, id: &str) -> Result<(), String> {
        let mut client = self.pool.get().await.map_err(|e| e.to_string())?;
        let db = client.transaction().await.map_err(|e| e.to_string())?;
        // Deleting the request first locks its row, so a concurrent completion
        // either lands first and keeps the request and its coins, or finds the
        // request gone.
        let abandoned: Option<(String, Vec<u8>)> = query_opt(
            &db,
            r#"DELETE FROM brz_ssp_coop_exit_requests WHERE id = $1 AND NOT completed
               RETURNING coop_exit_txid, raw_connector_tx"#,
            &[&id],
        )
        .await
        .and_then(|row| {
            row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
                .transpose()
        })
        .map_err(|e| e.to_string())?;
        if let Some((txid, raw_connector_tx)) = abandoned {
            let connector_txid = connector_tx(&raw_connector_tx)?.compute_txid().to_string();
            execute(
                &db,
                r#"DELETE FROM brz_ssp_onchain_wallet_spends WHERE spending_txid = ANY($1)"#,
                &[&vec![txid, connector_txid]],
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        db.commit().await.map_err(|e| e.to_string())
    }

    async fn get_by_transfer_id(
        &self,
        transfer_id: &TransferId,
    ) -> Result<Option<CoopExitRecord>, String> {
        query_opt(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests WHERE user_transfer_id = $1"#,
            &[&transfer_uuid(transfer_id)],
        )
        .await
        .map_err(|e| e.to_string())?
        .as_ref()
        .map(coop_exit)
        .transpose()
    }

    async fn get_by_transfer_ids(
        &self,
        transfer_ids: &[TransferId],
    ) -> Result<Vec<CoopExitRecord>, String> {
        let ids: Vec<Uuid> = transfer_ids.iter().map(transfer_uuid).collect();
        query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests
               WHERE user_transfer_id = ANY($1)"#,
            &[&ids],
        )
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(coop_exit)
        .collect()
    }

    async fn incomplete_before(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<CoopExitRecord>, String> {
        query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests
               WHERE NOT completed AND created_at < $1
               ORDER BY created_at"#,
            &[&cutoff],
        )
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(coop_exit)
        .collect()
    }

    async fn set_completed(&self, id: &str) -> Result<(), String> {
        let mut client = self.pool.get().await.map_err(|e| e.to_string())?;
        let db = client.transaction().await.map_err(|e| e.to_string())?;
        execute(
            &db,
            r#"UPDATE brz_ssp_coop_exit_requests SET completed = TRUE, updated_at = NOW() WHERE id = $1"#,
            &[&id],
        )
        .await
        .map_err(|e| e.to_string())?;
        execute(
            &db,
            r#"DELETE FROM brz_ssp_coop_exit_leaves WHERE request_id = $1"#,
            &[&id],
        )
        .await
        .map_err(|e| e.to_string())?;
        db.commit().await.map_err(|e| e.to_string())
    }

    async fn set_settled(&self, id: &str) -> Result<(), String> {
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"UPDATE brz_ssp_coop_exit_requests SET settled = TRUE, updated_at = NOW() WHERE id = $1"#,
            &[&id],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn set_broadcast_txid(&self, id: &str, txid: &str) -> Result<(), String> {
        execute(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"UPDATE brz_ssp_coop_exit_requests SET broadcast_txid = $2, updated_at = NOW() WHERE id = $1"#,
            &[&id, &txid],
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn set_leaves_claimed(&self, id: &str) -> Result<(), String> {
        let mut client = self.pool.get().await.map_err(|e| e.to_string())?;
        let db = client.transaction().await.map_err(|e| e.to_string())?;
        let raw_connector_tx: Option<Vec<u8>> = query_opt(
            &db,
            r#"UPDATE brz_ssp_coop_exit_requests SET leaves_claimed = TRUE, updated_at = NOW()
               WHERE id = $1 RETURNING raw_connector_tx"#,
            &[&id],
        )
        .await
        .and_then(|row| row.map(|row| row.try_get(0)).transpose())
        .map_err(|e| e.to_string())?;
        if let Some(raw_connector_tx) = raw_connector_tx {
            execute(
                &db,
                r#"DELETE FROM brz_ssp_onchain_wallet_spends WHERE spending_txid = $1"#,
                &[&connector_tx(&raw_connector_tx)?.compute_txid().to_string()],
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        db.commit().await.map_err(|e| e.to_string())
    }

    async fn get(&self, id: &str) -> Result<Option<CoopExitRecord>, String> {
        query_opt(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests WHERE id = $1"#,
            &[&id],
        )
        .await
        .map_err(|e| e.to_string())?
        .as_ref()
        .map(coop_exit)
        .transpose()
    }

    async fn pending(&self) -> Result<Vec<CoopExitRecord>, String> {
        query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests
               WHERE completed AND NOT settled
               ORDER BY created_at"#,
            &[],
        )
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(coop_exit)
        .collect()
    }

    async fn list(&self, limit: u32) -> Result<Vec<CoopExitRecord>, String> {
        query(
            &self.pool.get().await.map_err(|e| e.to_string())?,
            r#"SELECT * FROM brz_ssp_coop_exit_requests
               ORDER BY created_at DESC
               LIMIT $1"#,
            &[&i64::from(limit)],
        )
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(coop_exit)
        .collect()
    }
}

fn connector_tx(raw: &[u8]) -> Result<bitcoin::Transaction, String> {
    bitcoin::consensus::deserialize(raw).map_err(|e| format!("invalid connector tx: {e}"))
}

#[cfg(test)]
mod tests;
