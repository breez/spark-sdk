#![allow(clippy::needless_raw_string_hashes)]

use std::collections::HashMap;
use std::sync::Arc;

use bitcoin::{Address, Amount, BlockHash, Network, OutPoint, TxOut, address::NetworkUnchecked};
use deadpool_postgres::{GenericClient, Pool, PoolError};
use tokio_postgres::Row;
use tracing::instrument;

use super::{execute, query, query_opt};
use crate::chain::{self, AddressUtxo, BlockHeader, ChainRepositoryError, SpentTxo, Txo};
use crate::wakeup::Wakeup;

#[derive(Debug)]
pub struct ChainRepository {
    network: Network,
    pub(super) pool: Arc<Pool>,
    pub(super) watched: Wakeup,
}

impl ChainRepository {
    pub fn new(pool: Arc<Pool>, network: Network) -> Self {
        Self {
            network,
            pool,
            watched: Wakeup::new(),
        }
    }

    #[instrument(level = "trace", skip(self, tx))]
    async fn add_utxos(
        &self,
        tx: &impl GenericClient,
        tx_outputs: &[AddressUtxo],
    ) -> Result<(), ChainRepositoryError> {
        let tx_ids: Vec<_> = tx_outputs
            .iter()
            .map(|u| u.utxo.outpoint.txid.to_string())
            .collect();
        let output_indices: Vec<_> = tx_outputs
            .iter()
            .map(|u| u.utxo.outpoint.vout.cast_signed())
            .collect();
        let addresses: Vec<_> = tx_outputs.iter().map(|u| u.address.to_string()).collect();
        let amounts: Vec<_> = tx_outputs
            .iter()
            .map(|u| u.utxo.tx_out.value.to_sat().cast_signed())
            .collect();
        execute(
            tx,
            r#"INSERT INTO brz_ssp_chain_tx_outputs (
                   tx_id
               ,   output_index
               ,   address
               ,   amount)
               SELECT t.tx_id, t.output_index, t.address, t.amount
               FROM UNNEST(
                   $1::text[]
               ,   $2::int[]
               ,   $3::text[]
               ,   $4::bigint[]
               ) AS t(tx_id, output_index, address, amount)
               ON CONFLICT DO NOTHING"#,
            &[&tx_ids, &output_indices, &addresses, &amounts],
        )
        .await?;

        Ok(())
    }

    async fn first_block(
        &self,
        query: &'static str,
    ) -> Result<Option<BlockHeader>, ChainRepositoryError> {
        let row = query_opt(&self.pool.get().await?, query, &[]).await?;
        row.map(|row| {
            let hash: String = row.try_get(0)?;
            let height: i64 = row.try_get(1)?;
            Ok(BlockHeader {
                hash: hash.parse()?,
                height: height.cast_unsigned(),
            })
        })
        .transpose()
    }

    fn map_txo(address: &Address, row: &Row) -> Result<Txo, ChainRepositoryError> {
        let tx_id: String = row.try_get("tx_id")?;
        let output_index: i32 = row.try_get("output_index")?;
        let amount: i64 = row.try_get("amount")?;
        let height: i64 = row.try_get("height")?;
        Ok(Txo {
            block_height: height.cast_unsigned(),
            outpoint: OutPoint::new(tx_id.parse()?, output_index.cast_unsigned()),
            tx_out: TxOut {
                value: Amount::from_sat(amount.cast_unsigned()),
                script_pubkey: address.script_pubkey(),
            },
        })
    }

    async fn mark_watched_outputs_spent(
        &self,
        tx: &impl GenericClient,
        block: &BlockHeader,
        txos: &[SpentTxo],
    ) -> Result<(), ChainRepositoryError> {
        let tx_ids: Vec<_> = txos.iter().map(|u| u.outpoint.txid.to_string()).collect();
        let output_indices: Vec<_> = txos.iter().map(|u| u.outpoint.vout.cast_signed()).collect();
        let spending_tx_ids: Vec<_> = txos.iter().map(|u| u.spending_tx.to_string()).collect();
        execute(
            tx,
            r#"INSERT INTO brz_ssp_chain_spent_outputs (
                   tx_id
               ,   output_index
               ,   spending_tx_id
               ,   block_hash
               ,   height)
               SELECT i.tx_id
               ,      i.output_index
               ,      i.spending_tx_id
               ,      $4
               ,      $5
               FROM UNNEST(
                   $1::text[]
               ,   $2::int[]
               ,   $3::text[]
               ) AS i (
                   tx_id
               ,   output_index
               ,   spending_tx_id)
               INNER JOIN brz_ssp_chain_watch_outputs w
                   ON w.tx_id = i.tx_id AND w.output_index = i.output_index
               ON CONFLICT DO NOTHING"#,
            &[
                &tx_ids,
                &output_indices,
                &spending_tx_ids,
                &block.hash.to_string(),
                &block.height.cast_signed(),
            ],
        )
        .await?;

        Ok(())
    }

    #[instrument(level = "trace", skip(self, tx))]
    async fn mark_spent(
        &self,
        tx: &impl GenericClient,
        txos: &[SpentTxo],
    ) -> Result<(), ChainRepositoryError> {
        let tx_ids: Vec<_> = txos.iter().map(|u| u.outpoint.txid.to_string()).collect();
        let tx_output_indices: Vec<_> =
            txos.iter().map(|u| u.outpoint.vout.cast_signed()).collect();
        let spending_tx_ids: Vec<_> = txos.iter().map(|u| u.spending_tx.to_string()).collect();
        let spending_tx_input_indices: Vec<_> = txos
            .iter()
            .map(|u| u.spending_input_index.cast_signed())
            .collect();

        execute(
            tx,
            r#"INSERT INTO brz_ssp_chain_tx_inputs (
                   tx_id
               ,   output_index
               ,   spending_tx_id
               ,   spending_input_index)
               SELECT i.tx_id
               ,      i.output_index
               ,      i.spending_tx_id
               ,      i.spending_input_index
               FROM UNNEST(
                   $1::text[]
               ,   $2::int[]
               ,   $3::text[]
               ,   $4::int[]
               ) AS i (
                   tx_id
               ,   output_index
               ,   spending_tx_id
               ,   spending_input_index)
               INNER JOIN brz_ssp_chain_tx_outputs o
                   ON i.tx_id = o.tx_id AND i.output_index = o.output_index
               ON CONFLICT DO NOTHING"#,
            &[
                &tx_ids,
                &tx_output_indices,
                &spending_tx_ids,
                &spending_tx_input_indices,
            ],
        )
        .await?;

        Ok(())
    }
}

#[async_trait::async_trait]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
impl chain::ChainRepository for ChainRepository {
    #[instrument(level = "trace", skip(self))]
    async fn add_block(
        &self,
        block: &BlockHeader,
        tx_outputs: &[AddressUtxo],
        tx_inputs: &[SpentTxo],
    ) -> Result<(), ChainRepositoryError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        execute(
            &tx,
            r#"INSERT INTO brz_ssp_chain_blocks (block_hash, height)
               VALUES ($1, $2)
               ON CONFLICT DO NOTHING"#,
            &[&block.hash.to_string(), &block.height.cast_signed()],
        )
        .await?;

        self.add_utxos(&tx, tx_outputs).await?;

        self.mark_spent(&tx, tx_inputs).await?;
        self.mark_watched_outputs_spent(&tx, block, tx_inputs)
            .await?;

        let txns: Vec<_> = tx_outputs
            .iter()
            .map(|o| o.utxo.outpoint.txid.to_string())
            .chain(tx_inputs.iter().map(|i| i.spending_tx.to_string()))
            .collect();
        let block_hashes: Vec<_> = txns.iter().map(|_| block.hash.to_string()).collect();
        execute(
            &tx,
            r#"INSERT INTO brz_ssp_chain_tx_blocks
               SELECT i.tx_id
               ,      i.block_hash
               FROM UNNEST(
                   $1::text[]
               ,   $2::text[]
               ) AS i (
                   tx_id
               ,   block_hash)
               WHERE EXISTS (SELECT 1
                             FROM brz_ssp_chain_tx_outputs o
                             WHERE o.tx_id = i.tx_id)
                   OR EXISTS (SELECT 1
                              FROM brz_ssp_chain_tx_inputs ti
                              WHERE ti.spending_tx_id = i.tx_id)
               ON CONFLICT DO NOTHING"#,
            &[&txns, &block_hashes],
        )
        .await?;

        tx.commit().await?;
        Ok(())
    }

    #[instrument(level = "trace", skip(self))]
    async fn add_watch_addresses(&self, addresses: &[Address]) -> Result<(), ChainRepositoryError> {
        let addresses: Vec<String> = addresses.iter().map(ToString::to_string).collect();
        execute(
            &self.pool.get().await?,
            r#"INSERT INTO brz_ssp_chain_watch_addresses (address)
               SELECT * FROM UNNEST($1::text[])
               ON CONFLICT DO NOTHING"#,
            &[&addresses],
        )
        .await?;

        Ok(())
    }

    #[instrument(level = "trace", skip(self))]
    async fn filter_watch_addresses(
        &self,
        addresses: &[Address],
    ) -> Result<Vec<Address>, ChainRepositoryError> {
        let addresses: Vec<String> = addresses.iter().map(ToString::to_string).collect();
        let rows = query(
            &self.pool.get().await?,
            r#"SELECT address
               FROM brz_ssp_chain_watch_addresses
               WHERE address = ANY($1)"#,
            &[&addresses],
        )
        .await?;

        let mut result: Vec<Address> = Vec::new();
        for row in rows {
            let address: String = row.try_get("address")?;
            let address = address
                .parse::<Address<NetworkUnchecked>>()?
                .require_network(self.network)?;
            result.push(address);
        }
        Ok(result)
    }

    #[instrument(level = "trace", skip(self))]
    async fn get_block_hashes(&self, height: u64) -> Result<Vec<BlockHash>, ChainRepositoryError> {
        let rows = query(
            &self.pool.get().await?,
            "SELECT block_hash FROM brz_ssp_chain_blocks WHERE height = $1",
            &[&height.cast_signed()],
        )
        .await?;
        rows.iter()
            .map(|row| Ok(row.try_get::<_, &str>(0)?.parse()?))
            .collect()
    }

    #[instrument(level = "trace", skip(self))]
    async fn get_tip(&self) -> Result<Option<BlockHeader>, ChainRepositoryError> {
        self.first_block(
            "SELECT block_hash, height FROM brz_ssp_chain_blocks ORDER BY height DESC LIMIT 1",
        )
        .await
    }

    #[instrument(level = "trace", skip(self))]
    async fn get_base(&self) -> Result<Option<BlockHeader>, ChainRepositoryError> {
        self.first_block(
            "SELECT block_hash, height FROM brz_ssp_chain_blocks ORDER BY height LIMIT 1",
        )
        .await
    }

    #[instrument(level = "trace", skip(self))]
    async fn get_txos_for_addresses(
        &self,
        addresses: &[Address],
    ) -> Result<Vec<Txo>, ChainRepositoryError> {
        let by_text: HashMap<String, &Address> = addresses
            .iter()
            .map(|address| (address.to_string(), address))
            .collect();
        let texts: Vec<&str> = by_text.keys().map(String::as_str).collect();
        let rows = query(
            &self.pool.get().await?,
            r#"SELECT o.address
            ,         o.tx_id
            ,         o.output_index
            ,         o.amount
            ,         b.height
            FROM brz_ssp_chain_tx_outputs o
            INNER JOIN brz_ssp_chain_tx_blocks tb ON tb.tx_id = o.tx_id
            INNER JOIN brz_ssp_chain_blocks b ON tb.block_hash = b.block_hash
            WHERE o.address = ANY($1)
            ORDER BY b.height, o.tx_id, o.output_index"#,
            &[&texts],
        )
        .await?;

        let mut result: Vec<Txo> = Vec::new();
        for row in rows {
            let address: String = row.try_get("address")?;
            if let Some(address) = by_text.get(&address) {
                result.push(Self::map_txo(address, &row)?);
            }
        }
        Ok(result)
    }

    #[instrument(level = "trace", skip(self))]
    async fn get_spenders(
        &self,
        outpoints: &[OutPoint],
    ) -> Result<Vec<chain::Spender>, ChainRepositoryError> {
        if outpoints.is_empty() {
            return Ok(Vec::new());
        }
        let tx_ids: Vec<String> = outpoints.iter().map(|o| o.txid.to_string()).collect();
        let output_indices: Vec<i32> = outpoints.iter().map(|o| o.vout.cast_signed()).collect();

        let rows = query(
            &self.pool.get().await?,
            r#"SELECT i.tx_id
               ,      i.output_index
               ,      i.spending_tx_id
               ,      b.height
               FROM brz_ssp_chain_tx_inputs i
               INNER JOIN brz_ssp_chain_tx_blocks tb ON tb.tx_id = i.spending_tx_id
               INNER JOIN brz_ssp_chain_blocks b ON b.block_hash = tb.block_hash
               INNER JOIN UNNEST($1::text[], $2::int[]) AS o(tx_id, output_index)
                   ON o.tx_id = i.tx_id AND o.output_index = i.output_index"#,
            &[&tx_ids, &output_indices],
        )
        .await?;

        rows.iter()
            .map(|row| {
                let tx_id: &str = row.try_get(0)?;
                let output_index: i32 = row.try_get(1)?;
                let spending_tx_id: &str = row.try_get(2)?;
                let height: i64 = row.try_get(3)?;
                Ok(chain::Spender {
                    outpoint: OutPoint::new(tx_id.parse()?, output_index.cast_unsigned()),
                    txid: spending_tx_id.parse()?,
                    block_height: height.cast_unsigned(),
                })
            })
            .collect()
    }

    #[instrument(level = "trace", skip(self))]
    async fn undo_block(&self, hash: BlockHash) -> Result<(), ChainRepositoryError> {
        execute(
            &self.pool.get().await?,
            "DELETE FROM brz_ssp_chain_blocks WHERE block_hash = $1",
            &[&hash.to_string()],
        )
        .await?;
        Ok(())
    }
}

impl From<bitcoin::address::ParseError> for ChainRepositoryError {
    fn from(value: bitcoin::address::ParseError) -> Self {
        ChainRepositoryError::General(Box::new(value))
    }
}

impl From<bitcoin::hashes::hex::HexToArrayError> for ChainRepositoryError {
    fn from(value: bitcoin::hashes::hex::HexToArrayError) -> Self {
        ChainRepositoryError::General(Box::new(value))
    }
}

impl From<tokio_postgres::Error> for ChainRepositoryError {
    fn from(value: tokio_postgres::Error) -> Self {
        ChainRepositoryError::General(Box::new(value))
    }
}

impl From<PoolError> for ChainRepositoryError {
    fn from(value: PoolError) -> Self {
        ChainRepositoryError::General(Box::new(value))
    }
}

#[cfg(test)]
mod tests;
