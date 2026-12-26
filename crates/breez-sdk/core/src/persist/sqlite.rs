use std::path::{Path, PathBuf};

use macros::async_trait;
use rusqlite::{
    Connection, Row, ToSql, Transaction, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use rusqlite_migration::{M, Migrations, SchemaVersion};

use crate::{
    AssetFilter, Contact, ConversionDetails, ConversionInfo, ConversionStatus, DepositInfo,
    InstantClaimStatus, ListContactsRequest, LnurlPayInfo, LnurlReceiveMetadata, LnurlWithdrawInfo,
    MaxFee, PaymentDetails, PaymentMethod, PaymentStatus, RefundState, SparkHtlcDetails,
    SparkHtlcStatus, TokenTransactionType,
    error::DepositClaimError,
    persist::{
        ChainTransaction, LeafRecovery, PaymentMetadata, PaymentUpdate, SetLnurlMetadataItem,
        StorageListPaymentsRequest, StoragePaymentDetailsFilter, StoredCrossChainSwap,
        StoredWatchtowerExitOutput, UpdateDepositPayload, UpdateLeafRecovery,
        UpdateWatchedAddressPayload, WatchedDepositAddress, WatchtowerExitRecovery,
        parse_payment_status, payment_update,
    },
    sync_storage::{
        IncomingChange, OutgoingChange, Record, RecordChange, RecordId, UnversionedRecordChange,
    },
};

use std::collections::HashMap;

use tracing::warn;

use super::{Payment, Storage, StorageError};

const DEFAULT_DB_FILENAME: &str = "storage.sql";
/// SQLite-based storage implementation
pub struct SqliteStorage {
    db_dir: PathBuf,
}

impl SqliteStorage {
    /// Creates a new `SQLite` storage
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the `SQLite` database file
    ///
    /// # Returns
    ///
    /// A new `SqliteStorage` instance or an error
    pub fn new(path: &Path) -> Result<Self, StorageError> {
        let storage = Self {
            db_dir: path.to_path_buf(),
        };

        #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
        std::fs::create_dir_all(path)
            .map_err(|e| StorageError::InitializationError(e.to_string()))?;

        // The durable tree store shares this file and runs it in WAL. Opt into WAL
        // here too (it persists in the header) rather than inheriting it as a side
        // effect, so the journal mode is the same however the stores initialize.
        storage
            .get_connection()?
            .pragma_update(None, "journal_mode", "WAL")?;
        storage.migrate()?;
        Ok(storage)
    }

    pub(crate) fn get_connection(&self) -> Result<Connection, StorageError> {
        Ok(Connection::open(self.get_db_path())?)
    }

    pub(crate) fn get_db_path(&self) -> PathBuf {
        self.db_dir.join(DEFAULT_DB_FILENAME)
    }

    fn migrate(&self) -> Result<(), StorageError> {
        let migrations =
            Migrations::new(Self::current_migrations().into_iter().map(M::up).collect());
        let mut conn = self.get_connection()?;
        let previous_version = match migrations.current_version(&conn)? {
            SchemaVersion::Inside(previous_version) => previous_version.get(),
            _ => 0,
        };
        migrations.to_latest(&mut conn)?;

        if previous_version < 6 {
            Self::migrate_lnurl_metadata_description(&mut conn)?;
        }

        Ok(())
    }

    fn migrate_lnurl_metadata_description(conn: &mut Connection) -> Result<(), StorageError> {
        let mut stmt = conn.prepare("SELECT payment_id, lnurl_pay_info FROM payment_metadata")?;
        let pay_infos: Vec<_> = stmt
            .query_map([], |row| {
                let payment_id: String = row.get(0)?;
                let lnurl_pay_info: Option<LnurlPayInfo> = row.get(1)?;
                Ok((payment_id, lnurl_pay_info))
            })?
            .collect::<Result<_, _>>()?;
        let pay_infos = pay_infos
            .into_iter()
            .filter_map(|(payment_id, lnurl_pay_info)| {
                let pay_info = lnurl_pay_info?;
                let description = pay_info.extract_description()?;
                Some((payment_id, description))
            })
            .collect::<Vec<_>>();

        for pay_info in pay_infos {
            conn.execute(
                "UPDATE payment_metadata SET lnurl_description = ? WHERE payment_id = ?",
                params![pay_info.1, pay_info.0],
            )?;
        }

        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn current_migrations() -> Vec<&'static str> {
        vec![
            "CREATE TABLE IF NOT EXISTS payments (
              id TEXT PRIMARY KEY,
              payment_type TEXT NOT NULL,
              status TEXT NOT NULL,
              amount INTEGER NOT NULL,
              fees INTEGER NOT NULL,
              timestamp INTEGER NOT NULL,
              details TEXT,
              method TEXT
            );",
            "CREATE TABLE IF NOT EXISTS settings (
              key TEXT PRIMARY KEY,
              value TEXT NOT NULL
            );",
            "CREATE TABLE IF NOT EXISTS unclaimed_deposits (
              txid TEXT NOT NULL,
              vout INTEGER NOT NULL,
              amount_sats INTEGER,
              claim_error TEXT,
              refund_tx TEXT,
              refund_tx_id TEXT,
              PRIMARY KEY (txid, vout)
            );",
            "CREATE TABLE IF NOT EXISTS payment_metadata (
              payment_id TEXT PRIMARY KEY,
              lnurl_pay_info TEXT
            );",
            "CREATE TABLE IF NOT EXISTS deposit_refunds (
              deposit_tx_id TEXT NOT NULL,
              deposit_vout INTEGER NOT NULL,
              refund_tx TEXT NOT NULL,
              refund_tx_id TEXT NOT NULL,
              PRIMARY KEY (deposit_tx_id, deposit_vout)              
            );",
            "ALTER TABLE payment_metadata ADD COLUMN lnurl_description TEXT;",
            "
            ALTER TABLE payments ADD COLUMN withdraw_tx_id TEXT;
            ALTER TABLE payments ADD COLUMN deposit_tx_id TEXT;
            ALTER TABLE payments ADD COLUMN spark INTEGER;
            CREATE TABLE payment_details_lightning (
              payment_id TEXT PRIMARY KEY,
              invoice TEXT NOT NULL,
              payment_hash TEXT NOT NULL,
              destination_pubkey TEXT NOT NULL,
              description TEXT,
              preimage TEXT,
              FOREIGN KEY (payment_id) REFERENCES payments(id) ON DELETE CASCADE
            );
            INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey, description, preimage)
            SELECT id, json_extract(details, '$.Lightning.invoice'), json_extract(details, '$.Lightning.payment_hash'), 
                json_extract(details, '$.Lightning.destination_pubkey'), json_extract(details, '$.Lightning.description'), 
                json_extract(details, '$.Lightning.preimage') 
            FROM payments WHERE json_extract(details, '$.Lightning.invoice') IS NOT NULL;

            UPDATE payments SET withdraw_tx_id = json_extract(details, '$.Withdraw.tx_id')
            WHERE json_extract(details, '$.Withdraw.tx_id') IS NOT NULL;

            UPDATE payments SET deposit_tx_id = json_extract(details, '$.Deposit.tx_id')
            WHERE json_extract(details, '$.Deposit.tx_id') IS NOT NULL;

            ALTER TABLE payments DROP COLUMN details;

            CREATE INDEX idx_payment_details_lightning_invoice ON payment_details_lightning(invoice);
            ",
            "CREATE TABLE payment_details_token (
              payment_id TEXT PRIMARY KEY,
              metadata TEXT NOT NULL,
              tx_hash TEXT NOT NULL,
              FOREIGN KEY (payment_id) REFERENCES payments(id) ON DELETE CASCADE
            );",
            // Migration to change payments amount and fees from INTEGER to TEXT
            "CREATE TABLE payments_new (
              id TEXT PRIMARY KEY,
              payment_type TEXT NOT NULL,
              status TEXT NOT NULL,
              amount TEXT NOT NULL,
              fees TEXT NOT NULL,
              timestamp INTEGER NOT NULL,
              method TEXT,
              withdraw_tx_id TEXT,
              deposit_tx_id TEXT,
              spark INTEGER
            );",
            "INSERT INTO payments_new (id, payment_type, status, amount, fees, timestamp, method, withdraw_tx_id, deposit_tx_id, spark)
             SELECT id, payment_type, status, CAST(amount AS TEXT), CAST(fees AS TEXT), timestamp, method, withdraw_tx_id, deposit_tx_id, spark
             FROM payments;",
            "DROP TABLE payments;",
            "ALTER TABLE payments_new RENAME TO payments;",
            "CREATE TABLE payment_details_spark (
              payment_id TEXT NOT NULL PRIMARY KEY,
              invoice_details TEXT NOT NULL,
              FOREIGN KEY (payment_id) REFERENCES payments(id) ON DELETE CASCADE
            );
            ALTER TABLE payment_details_token ADD COLUMN invoice_details TEXT;",
            "ALTER TABLE payment_metadata ADD COLUMN lnurl_withdraw_info TEXT;",
            // sync_revision: tracks the last committed revision (from server-acknowledged
            // or server-received records). Does NOT include pending outgoing queue ids.
            // sync_outgoing.revision stores a local queue id for ordering/de-duplication only.
            "CREATE TABLE sync_revision (
                revision INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO sync_revision (revision) VALUES (0);
            CREATE TABLE sync_outgoing(
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time INTEGER NOT NULL,
                updated_fields_json TEXT NOT NULL,
                revision INTEGER NOT NULL
            );
            CREATE INDEX idx_sync_outgoing_data_id_record_type ON sync_outgoing(record_type, data_id);
            CREATE TABLE sync_state(
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time INTEGER NOT NULL,
                data TEXT NOT NULL,
                revision INTEGER NOT NULL,
                PRIMARY KEY(record_type, data_id)
            );",
            "CREATE TABLE sync_incoming(
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time INTEGER NOT NULL,
                data TEXT NOT NULL,
                revision INTEGER NOT NULL,
                PRIMARY KEY(record_type, data_id, revision)
            );
            CREATE INDEX idx_sync_incoming_revision ON sync_incoming(revision);",
            "ALTER TABLE payment_details_spark RENAME TO tmp_payment_details_spark;
            CREATE TABLE payment_details_spark (
              payment_id TEXT NOT NULL PRIMARY KEY,
              invoice_details TEXT,
              htlc_details TEXT,
              FOREIGN KEY (payment_id) REFERENCES payments(id) ON DELETE CASCADE
            );
            INSERT INTO payment_details_spark (payment_id, invoice_details)
             SELECT payment_id, invoice_details FROM tmp_payment_details_spark;
            DROP TABLE tmp_payment_details_spark;",
            "CREATE TABLE lnurl_receive_metadata (
                payment_hash TEXT NOT NULL PRIMARY KEY,
                nostr_zap_request TEXT,
                nostr_zap_receipt TEXT,
                sender_comment TEXT
            );",
            // Delete all unclaimed deposits to clear old claim_error JSON format.
            // Deposits will be recovered on next sync.
            "DELETE FROM unclaimed_deposits;",
            // Clear all sync tables due to BreezSigner signature change.
            // This forces users to sync from scratch to the sync server.
            // Also delete the sync_initial_complete flag to force re-populating
            // all payment metadata for outgoing sync using the new key.
            "DELETE FROM sync_outgoing;
             DELETE FROM sync_incoming;
             DELETE FROM sync_state;
             UPDATE sync_revision SET revision = 0;
             DELETE FROM settings WHERE key = 'sync_initial_complete';",
            "ALTER TABLE payment_metadata ADD COLUMN token_conversion_info TEXT;",
            "ALTER TABLE payment_metadata ADD COLUMN parent_payment_id TEXT;",
            "
            ALTER TABLE payment_metadata DROP COLUMN token_conversion_info;
            ALTER TABLE payment_metadata ADD COLUMN conversion_info TEXT;
            ",
            // Add tx_type column with a default value of 'transfer'.
            // Reset only the token sync position (not bitcoin offset) to trigger token re-sync.
            // This will update all token payment records with the correct tx_type values.
            // Note: This intentionally couples to the CachedSyncInfo schema at migration time.
            "ALTER TABLE payment_details_token ADD COLUMN tx_type TEXT NOT NULL DEFAULT 'transfer';
            UPDATE settings
            SET value = json_set(value, '$.last_synced_final_token_payment_id', NULL)
            WHERE key = 'sync_offset' AND json_valid(value) AND json_type(value, '$.last_synced_final_token_payment_id') IS NOT NULL;",
            "DELETE FROM sync_outgoing;
             DELETE FROM sync_incoming;
             DELETE FROM sync_state;
             UPDATE sync_revision SET revision = 0;
             DELETE FROM settings WHERE key = 'sync_initial_complete';",
            "ALTER TABLE payment_details_lightning ADD COLUMN htlc_status TEXT NOT NULL DEFAULT 'WaitingForPreimage';
             ALTER TABLE payment_details_lightning ADD COLUMN htlc_expiry_time INTEGER NOT NULL DEFAULT 0;",
            // Backfill htlc_status for existing Lightning payments where it's NULL.
            // After this migration, htlc_status is required for all Lightning payments.
            // Also reset the bitcoin sync offset to trigger a full resync, which will
            // correct the backfilled expiry_time values.
            "UPDATE payment_details_lightning
             SET htlc_status = CASE
                     WHEN (SELECT status FROM payments WHERE id = payment_id) = 'completed' THEN 'PreimageShared'
                     WHEN (SELECT status FROM payments WHERE id = payment_id) = 'pending' THEN 'WaitingForPreimage'
                     ELSE 'Returned'
                 END;
             UPDATE settings
             SET value = json_set(value, '$.offset', 0)
             WHERE key = 'sync_offset' AND json_valid(value);",
            // Add preimage column for LUD-21 and NIP-57 support
            "ALTER TABLE lnurl_receive_metadata ADD COLUMN preimage TEXT;",
            // Clear the lnurl_metadata_updated_after setting to force re-sync
            // This ensures clients get the new preimage field from the server
            "DELETE FROM settings WHERE key = 'lnurl_metadata_updated_after';",
            // Clear cached lightning address - schema changed from string to LnurlInfo struct
            "DELETE FROM settings WHERE key = 'lightning_address';",
            // Add index on payment_hash for JOIN with lnurl_receive_metadata
            "CREATE INDEX IF NOT EXISTS idx_payment_details_lightning_payment_hash ON payment_details_lightning(payment_hash);",
            "CREATE TABLE contacts (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                payment_identifier TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
            // Drop preimage column from lnurl_receive_metadata - no longer needed
            // since the server handles preimage tracking via webhooks.
            "ALTER TABLE lnurl_receive_metadata DROP COLUMN preimage;",
            // Clear cached lightning address - format changed to CachedLightningAddress wrapper
            "DELETE FROM settings WHERE key = 'lightning_address';",
            "ALTER TABLE unclaimed_deposits ADD COLUMN is_mature INTEGER NOT NULL DEFAULT 1;",
            // Add conversion_status to payment_metadata
            "ALTER TABLE payment_metadata ADD COLUMN conversion_status TEXT;",
            // Move deposit details into their own table so vout can be NOT NULL and
            // the schema matches payment_details_lightning / _token / _spark. We
            // can't safely backfill the new table from the dropped deposit_tx_id
            // column: we never stored the original SSP output_index, and vout=0
            // is a valid output index, so defaulting would silently mislabel. Drop
            // the column and leave the payments row in place. The read path sees
            // an unjoined deposit row as `details: None` until the resync re-fetches
            // the SSP user_request and the upsert inserts the new details row.
            "CREATE TABLE payment_details_deposit (
                payment_id TEXT PRIMARY KEY,
                tx_id TEXT NOT NULL,
                vout INTEGER NOT NULL,
                FOREIGN KEY (payment_id) REFERENCES payments(id) ON DELETE CASCADE
             );
             ALTER TABLE payments DROP COLUMN deposit_tx_id;
             UPDATE settings
             SET value = json_set(value, '$.offset', 0)
             WHERE key = 'sync_offset' AND json_valid(value);",
            // Backfill the `type` discriminator on existing conversion_info
            // rows so the new `ConversionInfo` enum (tagged with
            // `#[serde(tag = "type")]`) deserializes correctly. All existing
            // rows are AMM conversions.
            "UPDATE payment_metadata
             SET conversion_info = json_set(conversion_info, '$.type', 'amm')
             WHERE conversion_info IS NOT NULL
               AND json_extract(conversion_info, '$.type') IS NULL;",
            // Cross-chain swap rows, synced for cross-instance recovery. Shared
            // across providers, discriminated by the `provider` column. `data`
            // is provider-opaque JSON; `secrets` is provider-opaque ciphertext
            // (empty when the provider has none).
            "CREATE TABLE cross_chain_swaps (
                provider TEXT NOT NULL,
                id TEXT NOT NULL,
                is_terminal INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                data TEXT NOT NULL,
                secrets TEXT NOT NULL,
                PRIMARY KEY (provider, id)
            );
            CREATE INDEX idx_cross_chain_swaps_provider_is_terminal
                ON cross_chain_swaps(provider, is_terminal);",
            // Track the state of a 0-conf instant claim as a JSON-encoded
            // InstantClaimStatus (NULL when no instant claim has been attempted).
            "ALTER TABLE unclaimed_deposits ADD COLUMN instant_claim_status TEXT;",
            // Only the Declined shape changed, and clearing it costs at most one
            // extra quote. Submitted rows are left alone: their shape is unchanged
            // and they are the only guard against re-claiming a UTXO whose earlier
            // claim is still settling.
            "UPDATE unclaimed_deposits SET instant_claim_status = NULL \
             WHERE LOWER(instant_claim_status) LIKE '%declined%';",
            // Track how far a refund has got towards the network as a JSON-encoded
            // RefundState. NULL on refunds created before this column existed, which
            // is read as BroadcastPending.
            "ALTER TABLE unclaimed_deposits ADD COLUMN refund_state TEXT;",
            // Deposit addresses polled on-chain for deposits still in the mempool.
            // Rows are removed once watching them can no longer lead to an early
            // claim, so the table holds only the live watch set.
            "CREATE TABLE IF NOT EXISTS watched_deposit_addresses (
                address TEXT PRIMARY KEY,
                issued_at INTEGER NOT NULL,
                seen INTEGER NOT NULL DEFAULT 0
            );",
            // The fee ceiling standing for one deposit as a JSON-encoded MaxFee,
            // overriding the configured one. NULL when the configured one applies.
            "ALTER TABLE unclaimed_deposits ADD COLUMN max_claim_fee TEXT;",
            // Leaf recoveries. What the chain service reported about leaves with
            // funds to recover on-chain, and the recoveries the operators co-signed.
            // Every block height is in chain_transactions, keyed by txid.
            "CREATE TABLE IF NOT EXISTS leaf_recoveries (
                leaf_id TEXT NOT NULL PRIMARY KEY,
                chain_checked_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS chain_transactions (
                txid TEXT NOT NULL PRIMARY KEY,
                block_height INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS watchtower_exit_outputs (
                leaf_id TEXT NOT NULL PRIMARY KEY,
                txid TEXT NOT NULL,
                vout INTEGER NOT NULL,
                amount_sats INTEGER NOT NULL,
                script_pubkey TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS watchtower_exit_recoveries (
                leaf_id TEXT NOT NULL,
                txid TEXT NOT NULL,
                transaction_hex TEXT NOT NULL,
                output_amount_sats INTEGER NOT NULL,
                PRIMARY KEY (leaf_id, txid)
            );
            CREATE TABLE IF NOT EXISTS watchtower_exit_spends (
                leaf_id TEXT NOT NULL PRIMARY KEY,
                txid TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS unilateral_exit_sweeps (
                leaf_id TEXT NOT NULL PRIMARY KEY,
                txid TEXT NOT NULL
            );",
            // The destination address and output index of a withdrawal. With the
            // sync offset at 0, the SDK re-fetches every transfer on its next sync
            // and fills in both columns for past withdrawals.
            "ALTER TABLE payments ADD COLUMN withdraw_vout INTEGER;
             ALTER TABLE payments ADD COLUMN withdraw_destination_address TEXT;
             UPDATE settings
             SET value = json_set(value, '$.offset', 0)
             WHERE key = 'sync_offset' AND json_valid(value);",
            "ALTER TABLE lnurl_receive_metadata ADD COLUMN lightning_address TEXT;",
            // Clear the lnurl_metadata_updated_after setting so the SDK fetches the
            // Lightning address of payments it already synced.
            "DELETE FROM settings WHERE key = 'lnurl_metadata_updated_after';",
            // Lets list_payments read a page in its timestamp, then id, order
            // instead of sorting every payment.
            "CREATE INDEX IF NOT EXISTS idx_payments_timestamp_id ON payments(timestamp, id);",
        ]
    }
}

fn set_chain_transaction(
    tx: &Transaction,
    txid: &str,
    block_height: u32,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO chain_transactions (txid, block_height) VALUES (?1, ?2)
         ON CONFLICT(txid) DO UPDATE SET block_height = excluded.block_height",
        params![txid, block_height],
    )?;
    Ok(())
}

/// Maps a `cross_chain_swaps` row to a [`StoredCrossChainSwap`].
fn parse_cross_chain_swap_row(row: &Row) -> rusqlite::Result<StoredCrossChainSwap> {
    Ok(StoredCrossChainSwap {
        provider: row.get(0)?,
        id: row.get(1)?,
        is_terminal: row.get(2)?,
        updated_at: row.get(3)?,
        data: row.get(4)?,
        secrets: row.get(5)?,
    })
}

/// Maps a rusqlite error to the appropriate `StorageError`.
/// Database busy/locked errors are mapped to `Connection` (transient),
/// other errors are mapped to `Implementation`.
#[allow(clippy::needless_pass_by_value)]
fn map_sqlite_error(e: rusqlite::Error) -> StorageError {
    match e {
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::DatabaseBusy
                || err.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            StorageError::Connection(e.to_string())
        }
        _ => StorageError::Implementation(e.to_string()),
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        map_sqlite_error(value)
    }
}

impl From<rusqlite_migration::Error> for StorageError {
    fn from(value: rusqlite_migration::Error) -> Self {
        StorageError::Implementation(value.to_string())
    }
}

impl SqliteStorage {
    fn get_payment_status_in_tx(
        tx: &Transaction<'_>,
        payment_id: &str,
    ) -> Result<Option<PaymentStatus>, StorageError> {
        match tx.query_row(
            "SELECT status FROM payments WHERE id = ?",
            params![payment_id],
            |row| row.get::<_, String>(0),
        ) {
            Ok(status) => Ok(Some(parse_payment_status(&status)?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn insert_payment_in_tx(tx: &Transaction<'_>, payment: Payment) -> Result<(), StorageError> {
        // Compute detail columns for the main payments row
        let (withdraw_tx_id, withdraw_vout, withdraw_destination_address, spark) =
            match &payment.details {
                Some(PaymentDetails::Withdraw {
                    tx_id,
                    vout,
                    destination_address,
                }) => (
                    Some(tx_id.as_str()),
                    Some(*vout),
                    Some(destination_address.as_str()),
                    None,
                ),
                Some(PaymentDetails::Spark { .. }) => (None, None, None, Some(true)),
                Some(
                    PaymentDetails::Token { .. }
                    | PaymentDetails::Lightning { .. }
                    | PaymentDetails::Deposit { .. },
                )
                | None => (None, None, None, None),
            };

        // Insert or update main payment record (including detail columns atomically)
        tx.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method, withdraw_tx_id, withdraw_vout, withdraw_destination_address, spark)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                payment_type=excluded.payment_type,
                status=excluded.status,
                amount=excluded.amount,
                fees=excluded.fees,
                timestamp=excluded.timestamp,
                method=excluded.method,
                withdraw_tx_id=excluded.withdraw_tx_id,
                withdraw_vout=excluded.withdraw_vout,
                withdraw_destination_address=excluded.withdraw_destination_address,
                spark=excluded.spark",
            params![
                payment.id,
                payment.payment_type.to_string(),
                payment.status.to_string(),
                U128SqlWrapper(payment.amount),
                U128SqlWrapper(payment.fees),
                payment.timestamp,
                payment.method,
                withdraw_tx_id,
                withdraw_vout,
                withdraw_destination_address,
                spark,
            ],
        )?;

        match payment.details {
            Some(PaymentDetails::Spark {
                invoice_details,
                htlc_details,
                ..
            }) => {
                if invoice_details.is_some() || htlc_details.is_some() {
                    // Upsert both details together and avoid overwriting existing data with NULLs
                    tx.execute(
                        "INSERT INTO payment_details_spark (payment_id, invoice_details, htlc_details)
                         VALUES (?, ?, ?)
                         ON CONFLICT(payment_id) DO UPDATE SET
                            invoice_details=COALESCE(excluded.invoice_details, payment_details_spark.invoice_details),
                            htlc_details=COALESCE(excluded.htlc_details, payment_details_spark.htlc_details)",
                        params![
                            payment.id,
                            invoice_details.as_ref().map(serde_json::to_string).transpose()?,
                            htlc_details.as_ref().map(serde_json::to_string).transpose()?,
                        ],
                    )?;
                }
            }
            Some(PaymentDetails::Token {
                metadata,
                tx_hash,
                tx_type,
                invoice_details,
                ..
            }) => {
                tx.execute(
                    "INSERT INTO payment_details_token (payment_id, metadata, tx_hash, tx_type, invoice_details)
                     VALUES (?, ?, ?, ?, ?)
                     ON CONFLICT(payment_id) DO UPDATE SET
                        metadata=excluded.metadata,
                        tx_hash=excluded.tx_hash,
                        tx_type=excluded.tx_type,
                        invoice_details=COALESCE(excluded.invoice_details, payment_details_token.invoice_details)",
                    params![
                        payment.id,
                        serde_json::to_string(&metadata)?,
                        tx_hash,
                        tx_type.to_string(),
                        invoice_details.as_ref().map(serde_json::to_string).transpose()?,
                    ],
                )?;
            }
            Some(PaymentDetails::Lightning {
                invoice,
                destination_pubkey,
                description,
                htlc_details,
                ..
            }) => {
                tx.execute(
                    "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey, description, preimage, htlc_status, htlc_expiry_time)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(payment_id) DO UPDATE SET
                        invoice=excluded.invoice,
                        payment_hash=excluded.payment_hash,
                        destination_pubkey=excluded.destination_pubkey,
                        description=excluded.description,
                        preimage=COALESCE(excluded.preimage, payment_details_lightning.preimage),
                        htlc_status=COALESCE(excluded.htlc_status, payment_details_lightning.htlc_status),
                        htlc_expiry_time=COALESCE(excluded.htlc_expiry_time, payment_details_lightning.htlc_expiry_time)",
                    params![
                        payment.id,
                        invoice,
                        htlc_details.payment_hash,
                        destination_pubkey,
                        description,
                        htlc_details.preimage,
                        htlc_details.status.to_string(),
                        htlc_details.expiry_time,
                    ],
                )?;
            }
            Some(PaymentDetails::Deposit { tx_id, vout }) => {
                tx.execute(
                    "INSERT INTO payment_details_deposit (payment_id, tx_id, vout)
                     VALUES (?, ?, ?)
                     ON CONFLICT(payment_id) DO UPDATE SET
                        tx_id=excluded.tx_id,
                        vout=excluded.vout",
                    params![payment.id, tx_id, vout],
                )?;
            }
            Some(PaymentDetails::Withdraw { .. }) | None => {}
        }

        Ok(())
    }
}

#[async_trait]
impl Storage for SqliteStorage {
    #[allow(clippy::too_many_lines)]
    async fn list_payments(
        &self,
        request: StorageListPaymentsRequest,
    ) -> Result<Vec<Payment>, StorageError> {
        let connection = self.get_connection()?;

        // Build WHERE clauses based on filters
        let mut where_clauses = Vec::new();
        let mut params: Vec<Box<dyn ToSql>> = Vec::new();

        // Filter by payment type
        if let Some(ref type_filter) = request.type_filter
            && !type_filter.is_empty()
        {
            let placeholders = type_filter
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            where_clauses.push(format!("p.payment_type IN ({placeholders})"));
            for payment_type in type_filter {
                params.push(Box::new(payment_type.to_string()));
            }
        }

        // Filter by status
        if let Some(ref status_filter) = request.status_filter
            && !status_filter.is_empty()
        {
            let placeholders = status_filter
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            where_clauses.push(format!("p.status IN ({placeholders})"));
            for status in status_filter {
                params.push(Box::new(status.to_string()));
            }
        }

        if let Some(ref conversion_status_filter) = request.conversion_status_filter
            && !conversion_status_filter.is_empty()
        {
            let placeholders = conversion_status_filter
                .iter()
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            where_clauses.push(format!("pm.conversion_status IN ({placeholders})"));
            for status in conversion_status_filter {
                params.push(Box::new(status.to_string()));
            }
        }

        // Filter by timestamp range
        if let Some(from_timestamp) = request.from_timestamp {
            where_clauses.push("p.timestamp >= ?".to_string());
            params.push(Box::new(from_timestamp));
        }

        if let Some(to_timestamp) = request.to_timestamp {
            where_clauses.push("p.timestamp < ?".to_string());
            params.push(Box::new(to_timestamp));
        }

        // Filter by asset
        if let Some(ref asset_filter) = request.asset_filter {
            match asset_filter {
                AssetFilter::Bitcoin => {
                    where_clauses.push("t.metadata IS NULL".to_string());
                }
                AssetFilter::Token { token_identifier } => {
                    where_clauses.push("t.metadata IS NOT NULL".to_string());
                    if let Some(identifier) = token_identifier {
                        // Filter by specific token identifier
                        where_clauses
                            .push("json_extract(t.metadata, '$.identifier') = ?".to_string());
                        params.push(Box::new(identifier.clone()));
                    }
                }
            }
        }

        // Filter by payment details. If any filter matches, we include the payment
        if let Some(ref payment_details_filter) = request.payment_details_filter {
            let mut all_payment_details_clauses = Vec::new();
            for payment_details_filter in payment_details_filter {
                let mut payment_details_clauses = Vec::new();
                // Filter by HTLC status (Spark or Lightning)
                let htlc_filter = match payment_details_filter {
                    StoragePaymentDetailsFilter::Spark {
                        htlc_status: Some(s),
                        ..
                    } if !s.is_empty() => Some(("s", s)),
                    StoragePaymentDetailsFilter::Lightning {
                        htlc_status: Some(s),
                        ..
                    } if !s.is_empty() => Some(("l", s)),
                    _ => None,
                };
                if let Some((alias, htlc_statuses)) = htlc_filter {
                    let placeholders = htlc_statuses
                        .iter()
                        .map(|_| "?")
                        .collect::<Vec<_>>()
                        .join(", ");
                    if alias == "l" {
                        // Lightning: htlc_status is a direct column
                        payment_details_clauses.push(format!("l.htlc_status IN ({placeholders})"));
                    } else {
                        // Spark: htlc_details is still JSON
                        payment_details_clauses.push(format!(
                            "json_extract(s.htlc_details, '$.status') IN ({placeholders})"
                        ));
                    }
                    for htlc_status in htlc_statuses {
                        params.push(Box::new(htlc_status.to_string()));
                    }
                }
                // Payment type discriminator: restricts each filter to its own
                // payment kind even when no sub-filter is set.
                match payment_details_filter {
                    StoragePaymentDetailsFilter::Spark { .. } => {
                        payment_details_clauses.push("p.spark = 1".to_string());
                    }
                    StoragePaymentDetailsFilter::Token { .. } => {
                        payment_details_clauses
                            .push("p.spark IS NULL AND t.tx_hash IS NOT NULL".to_string());
                    }
                    StoragePaymentDetailsFilter::Lightning { .. } => {
                        payment_details_clauses.push("l.htlc_status IS NOT NULL".to_string());
                    }
                }

                // Filter by conversion info type + status
                let conversion_filter = match payment_details_filter {
                    StoragePaymentDetailsFilter::Spark {
                        conversion_filter: Some(cf),
                        ..
                    }
                    | StoragePaymentDetailsFilter::Token {
                        conversion_filter: Some(cf),
                        ..
                    }
                    | StoragePaymentDetailsFilter::Lightning {
                        conversion_filter: Some(cf),
                        ..
                    } => Some(cf),
                    _ => None,
                };
                if let Some(cf) = conversion_filter {
                    let status_clause = match cf {
                        crate::persist::ConversionFilter::AmmRefundNeeded => {
                            "json_extract(pm.conversion_info, '$.type') = 'amm' AND \
                             json_extract(pm.conversion_info, '$.status') = 'RefundNeeded'"
                        }
                        crate::persist::ConversionFilter::AmmUnsettled => {
                            "json_extract(pm.conversion_info, '$.type') = 'amm' AND \
                             json_extract(pm.conversion_info, '$.status') IN ('Pending', 'RefundNeeded')"
                        }
                        crate::persist::ConversionFilter::OrchestraPending => {
                            "json_extract(pm.conversion_info, '$.type') = 'orchestra' AND \
                             json_extract(pm.conversion_info, '$.status') NOT IN ('Completed', 'Failed', 'Refunded')"
                        }
                    };
                    payment_details_clauses.push(format!(
                        "pm.conversion_info IS NOT NULL AND {status_clause}"
                    ));
                }
                // Filter by token transaction hash
                if let StoragePaymentDetailsFilter::Token {
                    tx_hash: Some(tx_hash),
                    ..
                } = payment_details_filter
                {
                    payment_details_clauses.push("t.tx_hash = ?".to_string());
                    params.push(Box::new(tx_hash.clone()));
                }

                // Filter by token transaction type
                if let StoragePaymentDetailsFilter::Token {
                    tx_type: Some(tx_type),
                    ..
                } = payment_details_filter
                {
                    payment_details_clauses.push("t.tx_type = ?".to_string());
                    params.push(Box::new(tx_type.to_string()));
                }

                if !payment_details_clauses.is_empty() {
                    all_payment_details_clauses
                        .push(format!("({})", payment_details_clauses.join(" AND ")));
                }
            }

            if !all_payment_details_clauses.is_empty() {
                where_clauses.push(format!("({})", all_payment_details_clauses.join(" OR ")));
            }
        }

        // Exclude child payments (those with a parent_payment_id)
        // Child payments are accessed via the parent's related_payments field
        if !request.includes_nested() {
            where_clauses.push("pm.parent_payment_id IS NULL".to_string());
        }

        // Build the WHERE clause
        let where_sql = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };

        // Determine sort order
        let order_direction = if request.sort_ascending.unwrap_or(false) {
            "ASC"
        } else {
            "DESC"
        };

        let query = format!(
            "{SELECT_PAYMENT_SQL} {where_sql} ORDER BY p.timestamp {order_direction}, p.id {order_direction} LIMIT {} OFFSET {}",
            request.limit.unwrap_or(u32::MAX),
            request.offset.unwrap_or(0)
        );

        let mut stmt = connection.prepare(&query)?;
        let param_refs: Vec<&dyn ToSql> = params.iter().map(std::convert::AsRef::as_ref).collect();
        let payments = stmt
            .query_map(param_refs.as_slice(), map_payment)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(payments)
    }

    async fn apply_payment_update(&self, payment: Payment) -> Result<bool, StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored_status = Self::get_payment_status_in_tx(&tx, &payment.id)?;

        let emit = match payment_update(stored_status, payment.status) {
            PaymentUpdate::Skip => {
                warn!(
                    "Skipping payment update (would replace terminal status): id={} stored={stored_status:?} new={:?}",
                    payment.id, payment.status
                );
                tx.commit()?;
                return Ok(false);
            }
            PaymentUpdate::Write { emit } => emit,
        };
        if !emit {
            tracing::debug!(
                "Skipping redundant payment event: id={} status={:?}",
                payment.id,
                payment.status
            );
        }
        Self::insert_payment_in_tx(&tx, payment)?;
        tx.commit()?;
        Ok(emit)
    }

    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<(), StorageError> {
        let connection = self.get_connection()?;

        connection.execute(
            "INSERT INTO payment_metadata (payment_id, parent_payment_id, lnurl_pay_info, lnurl_withdraw_info, lnurl_description, conversion_info, conversion_status)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(payment_id) DO UPDATE SET
                parent_payment_id = COALESCE(excluded.parent_payment_id, parent_payment_id),
                lnurl_pay_info = COALESCE(excluded.lnurl_pay_info, lnurl_pay_info),
                lnurl_withdraw_info = COALESCE(excluded.lnurl_withdraw_info, lnurl_withdraw_info),
                lnurl_description = COALESCE(excluded.lnurl_description, lnurl_description),
                conversion_info = COALESCE(excluded.conversion_info, conversion_info),
                conversion_status = COALESCE(excluded.conversion_status, conversion_status)",
            params![
                payment_id,
                metadata.parent_payment_id,
                metadata.lnurl_pay_info,
                metadata.lnurl_withdraw_info,
                metadata.lnurl_description,
                metadata.conversion_info.as_ref().map(serde_json::to_string).transpose()?,
                metadata.conversion_status.as_ref().map(std::string::ToString::to_string),
            ],
        )?;

        Ok(())
    }

    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError> {
        let connection = self.get_connection()?;

        connection.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)",
            params![key, value],
        )?;

        Ok(())
    }

    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError> {
        let connection = self.get_connection()?;

        let mut stmt = connection.prepare("SELECT value FROM settings WHERE key = ?")?;

        let result = stmt.query_row(params![key], |row| {
            let value_str: String = row.get(0)?;
            Ok(value_str)
        });

        match result {
            Ok(value) => Ok(Some(value)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn delete_cached_item(&self, key: String) -> Result<(), StorageError> {
        let connection = self.get_connection()?;

        connection.execute("DELETE FROM settings WHERE key = ?", params![key])?;

        Ok(())
    }

    async fn get_payment_by_id(&self, id: String) -> Result<Payment, StorageError> {
        let connection = self.get_connection()?;
        let query = format!("{SELECT_PAYMENT_SQL} WHERE p.id = ?");
        let mut stmt = connection.prepare(&query)?;
        let payment = stmt.query_row(params![id], map_payment)?;
        Ok(payment)
    }

    async fn get_payment_by_invoice(
        &self,
        invoice: String,
    ) -> Result<Option<Payment>, StorageError> {
        let connection = self.get_connection()?;
        let query = format!("{SELECT_PAYMENT_SQL} WHERE l.invoice = ?");
        let mut stmt = connection.prepare(&query)?;
        let payment = stmt.query_row(params![invoice], map_payment);
        match payment {
            Ok(payment) => Ok(Some(payment)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn get_payments_by_parent_ids(
        &self,
        parent_payment_ids: Vec<String>,
    ) -> Result<HashMap<String, Vec<Payment>>, StorageError> {
        if parent_payment_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let connection = self.get_connection()?;

        // Early exit if no related payments exist
        let has_related: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM payment_metadata WHERE parent_payment_id IS NOT NULL LIMIT 1)",
            [],
            |row| row.get(0),
        )?;
        if !has_related {
            return Ok(HashMap::new());
        }

        // Build the IN clause with placeholders
        let placeholders: Vec<&str> = parent_payment_ids.iter().map(|_| "?").collect();
        let in_clause = placeholders.join(", ");

        let query = format!(
            "{SELECT_PAYMENT_SQL} WHERE pm.parent_payment_id IN ({in_clause}) ORDER BY p.timestamp ASC"
        );

        let mut stmt = connection.prepare(&query)?;
        let params: Vec<&dyn ToSql> = parent_payment_ids
            .iter()
            .map(|id| id as &dyn ToSql)
            .collect();
        let rows = stmt.query_map(params.as_slice(), |row| {
            let payment = map_payment(row)?;
            let parent_payment_id: String = row.get(35)?;
            Ok((parent_payment_id, payment))
        })?;

        let mut result: HashMap<String, Vec<Payment>> = HashMap::new();
        for row in rows {
            let (parent_id, related_payment) = row?;
            result.entry(parent_id).or_default().push(related_payment);
        }

        Ok(result)
    }

    async fn add_deposit(
        &self,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        connection.execute(
            "INSERT INTO unclaimed_deposits (txid, vout, amount_sats, is_mature)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(txid, vout) DO UPDATE SET is_mature = excluded.is_mature, amount_sats = excluded.amount_sats",
            params![txid, vout, amount_sats, is_mature],
        )?;
        Ok(())
    }

    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        connection.execute(
            "DELETE FROM unclaimed_deposits WHERE txid = ? AND vout = ?",
            params![txid, vout],
        )?;
        Ok(())
    }

    async fn list_deposits(&self) -> Result<Vec<DepositInfo>, StorageError> {
        let connection = self.get_connection()?;
        let mut stmt =
            connection.prepare("SELECT txid, vout, amount_sats, is_mature, claim_error, refund_tx, refund_tx_id, instant_claim_status, refund_state, max_claim_fee FROM unclaimed_deposits")?;
        let rows = stmt.query_map(params![], |row| {
            Ok(DepositInfo {
                txid: row.get(0)?,
                vout: row.get(1)?,
                amount_sats: row.get(2)?,
                is_mature: row.get(3)?,
                claim_error: row.get(4)?,
                refund_tx: row.get(5)?,
                refund_tx_id: row.get(6)?,
                instant_claim_status: row.get(7)?,
                refund_state: row.get(8)?,
                max_claim_fee: row.get(9)?,
            })
        })?;
        let mut deposits = Vec::new();
        for row in rows {
            deposits.push(row?);
        }
        Ok(deposits)
    }

    async fn update_deposit(
        &self,
        txid: String,
        vout: u32,
        payload: UpdateDepositPayload,
    ) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        match payload {
            UpdateDepositPayload::ClaimError { error } => {
                connection.execute(
                    "UPDATE unclaimed_deposits SET claim_error = ? WHERE txid = ? AND vout = ?",
                    params![error, txid, vout],
                )?;
            }
            UpdateDepositPayload::Refund {
                refund_txid,
                refund_tx,
                state,
            } => {
                connection.execute(
                    "UPDATE unclaimed_deposits SET refund_tx = ?, refund_tx_id = ?, refund_state = ?, claim_error = NULL WHERE txid = ? AND vout = ?",
                    params![refund_tx, refund_txid, state, txid, vout],
                )?;
            }
            UpdateDepositPayload::InstantClaim { status } => {
                connection.execute(
                    "UPDATE unclaimed_deposits SET instant_claim_status = ? WHERE txid = ? AND vout = ?",
                    params![status, txid, vout],
                )?;
            }
            UpdateDepositPayload::RefundBroadcastState { refund_txid, state } => {
                connection.execute(
                    "UPDATE unclaimed_deposits SET refund_state = ? WHERE txid = ? AND vout = ? AND refund_tx_id = ?",
                    params![state, txid, vout, refund_txid],
                )?;
            }
            UpdateDepositPayload::MaxClaimFee { max_fee } => {
                connection.execute(
                    "UPDATE unclaimed_deposits SET max_claim_fee = ? WHERE txid = ? AND vout = ?",
                    params![max_fee, txid, vout],
                )?;
            }
        }
        Ok(())
    }

    async fn list_watched_deposit_addresses(
        &self,
    ) -> Result<Vec<WatchedDepositAddress>, StorageError> {
        let connection = self.get_connection()?;
        let mut stmt = connection.prepare(
            "SELECT address, issued_at, seen FROM watched_deposit_addresses ORDER BY issued_at DESC",
        )?;
        let rows = stmt.query_map(params![], |row| {
            Ok(WatchedDepositAddress {
                address: row.get(0)?,
                issued_at: row.get(1)?,
                seen: row.get(2)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    async fn update_watched_deposit_address(
        &self,
        address: String,
        payload: UpdateWatchedAddressPayload,
    ) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        match payload {
            UpdateWatchedAddressPayload::Watch { issued_at } => {
                connection.execute(
                    "INSERT INTO watched_deposit_addresses (address, issued_at, seen)
                     VALUES (?, ?, 0)
                     ON CONFLICT(address) DO UPDATE SET issued_at = excluded.issued_at, seen = 0",
                    params![address, issued_at],
                )?;
            }
            UpdateWatchedAddressPayload::Seen => {
                connection.execute(
                    "UPDATE watched_deposit_addresses SET seen = 1 WHERE address = ?",
                    params![address],
                )?;
            }
            UpdateWatchedAddressPayload::Unwatch { issued_at } => {
                connection.execute(
                    "DELETE FROM watched_deposit_addresses WHERE address = ? AND issued_at = ?",
                    params![address, issued_at],
                )?;
            }
        }
        Ok(())
    }

    async fn list_leaf_recoveries(&self) -> Result<Vec<LeafRecovery>, StorageError> {
        let mut connection = self.get_connection()?;
        // One transaction, so SQLite runs both reads on the same snapshot: an
        // output comes with the recoveries stored for it.
        let connection = connection.transaction()?;
        let mut recoveries: HashMap<String, Vec<WatchtowerExitRecovery>> = HashMap::new();
        let mut stmt = connection.prepare(
            "SELECT leaf_id, txid, transaction_hex, output_amount_sats
             FROM watchtower_exit_recoveries ORDER BY leaf_id, txid",
        )?;
        let rows = stmt.query_map(params![], |row| {
            Ok((
                row.get::<_, String>(0)?,
                WatchtowerExitRecovery {
                    txid: row.get(1)?,
                    transaction_hex: row.get(2)?,
                    output_amount_sats: row.get(3)?,
                },
            ))
        })?;
        for row in rows {
            let (leaf_id, recovery) = row?;
            recoveries.entry(leaf_id).or_default().push(recovery);
        }

        let mut stmt = connection.prepare(
            "SELECT l.leaf_id, l.chain_checked_at,
                    o.txid, o.vout, o.amount_sats, o.script_pubkey, ot.block_height,
                    s.txid, st.block_height,
                    w.txid, wt.block_height
             FROM leaf_recoveries l
             LEFT JOIN watchtower_exit_outputs o ON o.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions ot ON ot.txid = o.txid
             LEFT JOIN watchtower_exit_spends s ON s.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions st ON st.txid = s.txid
             LEFT JOIN unilateral_exit_sweeps w ON w.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions wt ON wt.txid = w.txid
             ORDER BY l.leaf_id",
        )?;
        let chain_transaction = |row: &Row, index: usize| -> rusqlite::Result<_> {
            let txid: Option<String> = row.get(index)?;
            let block_height: Option<u32> = row.get(index.saturating_add(1))?;
            Ok(txid
                .zip(block_height)
                .map(|(txid, block_height)| ChainTransaction { txid, block_height }))
        };
        let rows = stmt.query_map(params![], |row| {
            let leaf_id: String = row.get(0)?;
            let output = match (
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<u32>>(6)?,
            ) {
                (Some(txid), Some(block_height)) => Some(StoredWatchtowerExitOutput {
                    txid,
                    vout: row.get(3)?,
                    amount_sats: row.get(4)?,
                    script_pubkey: row.get(5)?,
                    block_height,
                }),
                _ => None,
            };
            Ok(LeafRecovery {
                chain_checked_at: row.get(1)?,
                watchtower_exit_output: output,
                watchtower_exit_recoveries: recoveries.remove(&leaf_id).unwrap_or_default(),
                watchtower_exit_spend: chain_transaction(row, 7)?,
                unilateral_exit_sweep: chain_transaction(row, 9)?,
                leaf_id,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    async fn update_leaf_recovery(&self, update: UpdateLeafRecovery) -> Result<(), StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let leaf_id = &update.leaf_id;
        tx.execute(
            "INSERT INTO leaf_recoveries (leaf_id) VALUES (?) ON CONFLICT(leaf_id) DO NOTHING",
            params![leaf_id],
        )?;
        if let Some(chain_checked_at) = update.chain_checked_at {
            tx.execute(
                "UPDATE leaf_recoveries
                 SET chain_checked_at = MAX(COALESCE(chain_checked_at, 0), ?1)
                 WHERE leaf_id = ?2",
                params![chain_checked_at, leaf_id],
            )?;
        }
        if let Some(output) = &update.watchtower_exit_output {
            for table in ["watchtower_exit_recoveries", "watchtower_exit_spends"] {
                tx.execute(
                    &format!(
                        "DELETE FROM {table} WHERE leaf_id = ?1 AND EXISTS (
                             SELECT 1 FROM watchtower_exit_outputs
                             WHERE leaf_id = ?1 AND (txid <> ?2 OR vout <> ?3))"
                    ),
                    params![leaf_id, output.txid, output.vout],
                )?;
            }
            set_chain_transaction(&tx, &output.txid, output.block_height)?;
            tx.execute(
                "INSERT INTO watchtower_exit_outputs
                     (leaf_id, txid, vout, amount_sats, script_pubkey)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(leaf_id) DO UPDATE SET
                     txid = excluded.txid,
                     vout = excluded.vout,
                     amount_sats = excluded.amount_sats,
                     script_pubkey = excluded.script_pubkey",
                params![
                    leaf_id,
                    output.txid,
                    output.vout,
                    output.amount_sats,
                    output.script_pubkey
                ],
            )?;
        }
        if let Some(recovery) = &update.watchtower_exit_recovery {
            tx.execute(
                "INSERT INTO watchtower_exit_recoveries
                     (leaf_id, txid, transaction_hex, output_amount_sats)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(leaf_id, txid) DO NOTHING",
                params![
                    leaf_id,
                    recovery.txid,
                    recovery.transaction_hex,
                    recovery.output_amount_sats
                ],
            )?;
        }
        for (table, transaction) in [
            ("watchtower_exit_spends", &update.watchtower_exit_spend),
            ("unilateral_exit_sweeps", &update.unilateral_exit_sweep),
        ] {
            let Some(transaction) = transaction else {
                continue;
            };
            set_chain_transaction(&tx, &transaction.txid, transaction.block_height)?;
            tx.execute(
                &format!(
                    "INSERT INTO {table} (leaf_id, txid) VALUES (?1, ?2)
                     ON CONFLICT(leaf_id) DO UPDATE SET txid = excluded.txid"
                ),
                params![leaf_id, transaction.txid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<SetLnurlMetadataItem>,
    ) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        for metadata in metadata {
            connection.execute(
                "INSERT OR REPLACE INTO lnurl_receive_metadata (payment_hash, nostr_zap_request, nostr_zap_receipt, sender_comment, lightning_address)
                 VALUES (?, ?, ?, ?, ?)",
                params![
                    metadata.payment_hash,
                    metadata.nostr_zap_request,
                    metadata.nostr_zap_receipt,
                    metadata.sender_comment,
                    metadata.lightning_address,
                ],
            )?;
        }
        Ok(())
    }

    async fn list_contacts(
        &self,
        request: ListContactsRequest,
    ) -> Result<Vec<Contact>, StorageError> {
        let limit = request.limit.unwrap_or(u32::MAX);
        let offset = request.offset.unwrap_or(0);
        let connection = self.get_connection()?;
        let query = "SELECT id, name, payment_identifier, created_at, updated_at FROM contacts ORDER BY name ASC, id ASC LIMIT ? OFFSET ?";

        let mut stmt = connection.prepare(query)?;
        let contacts = stmt
            .query_map(params![limit, offset], |row| {
                Ok(Contact {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    payment_identifier: row.get(2)?,
                    created_at: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(contacts)
    }

    async fn get_contact(&self, id: String) -> Result<Contact, StorageError> {
        let connection = self.get_connection()?;
        let mut stmt = connection.prepare(
            "SELECT id, name, payment_identifier, created_at, updated_at FROM contacts WHERE id = ?",
        )?;
        stmt.query_row(params![id], |row| {
            Ok(Contact {
                id: row.get(0)?,
                name: row.get(1)?,
                payment_identifier: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => StorageError::NotFound,
            other => other.into(),
        })
    }

    async fn insert_contact(&self, contact: Contact) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        connection.execute(
            "INSERT INTO contacts (id, name, payment_identifier, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               payment_identifier = excluded.payment_identifier,
               updated_at = excluded.updated_at",
            params![
                contact.id,
                contact.name,
                contact.payment_identifier,
                contact.created_at,
                contact.updated_at,
            ],
        )?;
        Ok(())
    }

    async fn delete_contact(&self, id: String) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        connection.execute("DELETE FROM contacts WHERE id = ?", params![id])?;
        Ok(())
    }

    async fn set_cross_chain_swap(&self, swap: StoredCrossChainSwap) -> Result<(), StorageError> {
        let connection = self.get_connection()?;
        connection.execute(
            "INSERT INTO cross_chain_swaps (provider, id, is_terminal, updated_at, data, secrets)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(provider, id) DO UPDATE SET
               is_terminal = excluded.is_terminal,
               updated_at = excluded.updated_at,
               data = excluded.data,
               secrets = excluded.secrets",
            params![
                swap.provider,
                swap.id,
                swap.is_terminal,
                swap.updated_at,
                swap.data,
                swap.secrets
            ],
        )?;
        Ok(())
    }

    async fn get_cross_chain_swap(
        &self,
        provider: String,
        id: String,
    ) -> Result<Option<StoredCrossChainSwap>, StorageError> {
        let connection = self.get_connection()?;
        let mut stmt = connection.prepare(
            "SELECT provider, id, is_terminal, updated_at, data, secrets
               FROM cross_chain_swaps WHERE provider = ? AND id = ?",
        )?;
        match stmt.query_row(params![provider, id], parse_cross_chain_swap_row) {
            Ok(swap) => Ok(Some(swap)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn list_active_cross_chain_swaps(
        &self,
        provider: String,
    ) -> Result<Vec<StoredCrossChainSwap>, StorageError> {
        let connection = self.get_connection()?;
        let mut stmt = connection.prepare(
            "SELECT provider, id, is_terminal, updated_at, data, secrets
               FROM cross_chain_swaps WHERE provider = ? AND is_terminal = 0",
        )?;
        let swaps = stmt
            .query_map(params![provider], parse_cross_chain_swap_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(swaps)
    }

    async fn add_outgoing_change(
        &self,
        record: UnversionedRecordChange,
    ) -> Result<u64, StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite_error)?;

        // This revision is a local queue id for pending rows, not a server revision.
        let local_revision: u64 = tx
            .query_row(
                "SELECT COALESCE(MAX(revision), 0) + 1 FROM sync_outgoing",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite_error)?;

        tx.execute(
            "INSERT INTO sync_outgoing (
                record_type
            ,   data_id
            ,   schema_version
            ,   commit_time
            ,   updated_fields_json
            ,   revision
            )
             VALUES (?, ?, ?, strftime('%s','now'), ?, ?)",
            params![
                record.id.r#type,
                record.id.data_id,
                record.schema_version.clone(),
                serde_json::to_string(&record.updated_fields)?,
                local_revision,
            ],
        )
        .map_err(map_sqlite_error)?;

        tx.commit().map_err(map_sqlite_error)?;
        Ok(local_revision)
    }

    async fn complete_outgoing_sync(
        &self,
        record: Record,
        local_revision: u64,
    ) -> Result<(), StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite_error)?;

        let rows_deleted = tx
            .execute(
                "DELETE FROM sync_outgoing WHERE record_type = ? AND data_id = ? AND revision = ?",
                params![record.id.r#type, record.id.data_id, local_revision],
            )
            .map_err(map_sqlite_error)?;

        if rows_deleted == 0 && local_revision != 0 {
            warn!(
                "complete_outgoing_sync: DELETE from sync_outgoing matched 0 rows \
                 (type={}, data_id={}, revision={})",
                record.id.r#type, record.id.data_id, local_revision
            );
        }

        tx.execute(
            "INSERT OR REPLACE INTO sync_state (
                record_type
            ,   data_id
            ,   schema_version
            ,   commit_time
            ,   data
            ,   revision
            )
             VALUES (?, ?, ?, strftime('%s','now'), ?, ?)",
            params![
                record.id.r#type,
                record.id.data_id,
                record.schema_version.clone(),
                serde_json::to_string(&record.data)?,
                record.revision,
            ],
        )
        .map_err(map_sqlite_error)?;

        tx.execute(
            "UPDATE sync_revision SET revision = ?1 WHERE revision + 1 = ?1",
            params![record.revision],
        )
        .map_err(map_sqlite_error)?;

        tx.commit().map_err(map_sqlite_error)?;
        Ok(())
    }

    async fn get_pending_outgoing_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<OutgoingChange>, StorageError> {
        let connection = self.get_connection()?;

        let mut stmt = connection
            .prepare(
                "SELECT o.record_type
            ,       o.data_id
            ,       o.schema_version
            ,       o.commit_time
            ,       o.updated_fields_json
            ,       o.revision
            ,       e.schema_version AS existing_schema_version
            ,       e.commit_time AS existing_commit_time
            ,       e.data AS existing_data
            ,       e.revision AS existing_revision
             FROM sync_outgoing o
             LEFT JOIN sync_state e ON o.record_type = e.record_type AND o.data_id = e.data_id
             ORDER BY o.revision ASC
             LIMIT ?",
            )
            .map_err(map_sqlite_error)?;
        let mut rows = stmt.query(params![limit]).map_err(map_sqlite_error)?;
        let mut results = Vec::new();
        while let Some(row) = rows.next().map_err(map_sqlite_error)? {
            let parent = if let Some(existing_data) =
                row.get::<_, Option<String>>(8).map_err(map_sqlite_error)?
            {
                Some(Record {
                    id: RecordId::new(
                        row.get::<_, String>(0).map_err(map_sqlite_error)?,
                        row.get::<_, String>(1).map_err(map_sqlite_error)?,
                    ),
                    schema_version: row.get(6).map_err(map_sqlite_error)?,
                    revision: row.get(9).map_err(map_sqlite_error)?,
                    data: serde_json::from_str(&existing_data)?,
                })
            } else {
                None
            };
            let change = RecordChange {
                id: RecordId::new(
                    row.get::<_, String>(0).map_err(map_sqlite_error)?,
                    row.get::<_, String>(1).map_err(map_sqlite_error)?,
                ),
                schema_version: row.get(2).map_err(map_sqlite_error)?,
                updated_fields: serde_json::from_str(
                    &row.get::<_, String>(4).map_err(map_sqlite_error)?,
                )?,
                local_revision: row.get(5).map_err(map_sqlite_error)?,
            };
            results.push(OutgoingChange { change, parent });
        }

        Ok(results)
    }

    async fn get_last_revision(&self) -> Result<u64, StorageError> {
        let connection = self.get_connection()?;

        let revision: u64 = connection
            .query_row("SELECT revision FROM sync_revision", [], |row| row.get(0))
            .map_err(map_sqlite_error)?;

        Ok(revision)
    }

    async fn insert_incoming_records(&self, records: Vec<Record>) -> Result<(), StorageError> {
        if records.is_empty() {
            return Ok(());
        }

        let mut connection = self.get_connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite_error)?;
        let highest_revision = records
            .iter()
            .map(|record| record.revision)
            .max()
            .unwrap_or(0);

        for record in records {
            tx.execute(
                "INSERT OR REPLACE INTO sync_incoming (
                    record_type
                ,   data_id
                ,   schema_version
                ,   commit_time
                ,   data
                ,   revision
                )
                 VALUES (?, ?, ?, strftime('%s','now'), ?, ?)",
                params![
                    record.id.r#type,
                    record.id.data_id,
                    record.schema_version.clone(),
                    serde_json::to_string(&record.data)?,
                    record.revision,
                ],
            )
            .map_err(map_sqlite_error)?;
        }

        tx.execute(
            "UPDATE sync_revision SET revision = MAX(revision, ?)",
            params![highest_revision],
        )
        .map_err(map_sqlite_error)?;

        tx.commit().map_err(map_sqlite_error)?;
        Ok(())
    }

    async fn delete_incoming_record(&self, record: Record) -> Result<(), StorageError> {
        let connection = self.get_connection()?;

        connection
            .execute(
                "DELETE FROM sync_incoming WHERE record_type = ? AND data_id = ? AND revision = ?",
                params![record.id.r#type, record.id.data_id, record.revision],
            )
            .map_err(map_sqlite_error)?;

        Ok(())
    }

    async fn get_incoming_records(&self, limit: u32) -> Result<Vec<IncomingChange>, StorageError> {
        let connection = self.get_connection()?;

        let mut stmt = connection
            .prepare(
                "SELECT i.record_type
            ,       i.data_id
            ,       i.schema_version
            ,       i.data
            ,       i.revision
            ,       e.schema_version AS existing_schema_version
            ,       e.commit_time AS existing_commit_time
            ,       e.data AS existing_data
            ,       e.revision AS existing_revision
             FROM sync_incoming i
             LEFT JOIN sync_state e ON i.record_type = e.record_type AND i.data_id = e.data_id
             ORDER BY i.revision ASC
             LIMIT ?",
            )
            .map_err(map_sqlite_error)?;

        let mut rows = stmt.query(params![limit]).map_err(map_sqlite_error)?;
        let mut results = Vec::new();

        while let Some(row) = rows.next().map_err(map_sqlite_error)? {
            let parent = if let Some(existing_data) =
                row.get::<_, Option<String>>(7).map_err(map_sqlite_error)?
            {
                Some(Record {
                    id: RecordId::new(
                        row.get::<_, String>(0).map_err(map_sqlite_error)?,
                        row.get::<_, String>(1).map_err(map_sqlite_error)?,
                    ),
                    schema_version: row.get(5).map_err(map_sqlite_error)?,
                    revision: row.get(8).map_err(map_sqlite_error)?,
                    data: serde_json::from_str(&existing_data)?,
                })
            } else {
                None
            };
            let record = Record {
                id: RecordId::new(
                    row.get::<_, String>(0).map_err(map_sqlite_error)?,
                    row.get::<_, String>(1).map_err(map_sqlite_error)?,
                ),
                schema_version: row.get(2).map_err(map_sqlite_error)?,
                data: serde_json::from_str(&row.get::<_, String>(3).map_err(map_sqlite_error)?)?,
                revision: row.get(4).map_err(map_sqlite_error)?,
            };
            results.push(IncomingChange {
                new_state: record,
                old_state: parent,
            });
        }

        Ok(results)
    }

    async fn get_latest_outgoing_change(&self) -> Result<Option<OutgoingChange>, StorageError> {
        let connection = self.get_connection()?;

        let mut stmt = connection
            .prepare(
                "SELECT o.record_type
            ,       o.data_id
            ,       o.schema_version
            ,       o.commit_time
            ,       o.updated_fields_json
            ,       o.revision
            ,       e.schema_version AS existing_schema_version
            ,       e.commit_time AS existing_commit_time
            ,       e.data AS existing_data
            ,       e.revision AS existing_revision
             FROM sync_outgoing o
             LEFT JOIN sync_state e ON o.record_type = e.record_type AND o.data_id = e.data_id
             ORDER BY o.revision DESC
             LIMIT 1",
            )
            .map_err(map_sqlite_error)?;

        let mut rows = stmt.query([]).map_err(map_sqlite_error)?;

        if let Some(row) = rows.next().map_err(map_sqlite_error)? {
            let parent = if let Some(existing_data) =
                row.get::<_, Option<String>>(8).map_err(map_sqlite_error)?
            {
                Some(Record {
                    id: RecordId::new(
                        row.get::<_, String>(0).map_err(map_sqlite_error)?,
                        row.get::<_, String>(1).map_err(map_sqlite_error)?,
                    ),
                    schema_version: row.get(6).map_err(map_sqlite_error)?,
                    revision: row.get(9).map_err(map_sqlite_error)?,
                    data: serde_json::from_str(&existing_data)?,
                })
            } else {
                None
            };
            let change = RecordChange {
                id: RecordId::new(
                    row.get::<_, String>(0).map_err(map_sqlite_error)?,
                    row.get::<_, String>(1).map_err(map_sqlite_error)?,
                ),
                schema_version: row.get(2).map_err(map_sqlite_error)?,
                updated_fields: serde_json::from_str(
                    &row.get::<_, String>(4).map_err(map_sqlite_error)?,
                )?,
                local_revision: row.get(5).map_err(map_sqlite_error)?,
            };

            return Ok(Some(OutgoingChange { change, parent }));
        }

        Ok(None)
    }

    async fn update_record_from_incoming(&self, record: Record) -> Result<(), StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite_error)?;

        tx.execute(
            "INSERT OR REPLACE INTO sync_state (
                record_type
            ,   data_id
            ,   schema_version
            ,   commit_time
            ,   data
            ,   revision
            )
             VALUES (?, ?, ?, strftime('%s','now'), ?, ?)",
            params![
                record.id.r#type,
                record.id.data_id,
                record.schema_version.clone(),
                serde_json::to_string(&record.data)?,
                record.revision,
            ],
        )
        .map_err(map_sqlite_error)?;

        tx.execute(
            "UPDATE sync_revision SET revision = MAX(revision, ?)",
            params![record.revision],
        )
        .map_err(map_sqlite_error)?;

        tx.commit().map_err(map_sqlite_error)?;
        Ok(())
    }

    async fn reset_sync_state(&self) -> Result<(), StorageError> {
        let mut connection = self.get_connection()?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite_error)?;

        // Runs first: it compares revisions that the next statements overwrite.
        tx.execute_batch(
            "DELETE FROM sync_incoming WHERE NOT EXISTS (
                SELECT 1 FROM sync_state s
                WHERE s.record_type = sync_incoming.record_type
                  AND s.data_id = sync_incoming.data_id
                  AND s.revision = sync_incoming.revision
             );
             UPDATE sync_incoming SET revision = 0;
             UPDATE sync_state SET revision = 0;
             UPDATE sync_revision SET revision = 0;",
        )
        .map_err(map_sqlite_error)?;

        tx.commit().map_err(map_sqlite_error)?;
        Ok(())
    }

    async fn get_sync_records(&self, revision: u64) -> Result<Vec<Record>, StorageError> {
        let connection = self.get_connection()?;

        let mut stmt = connection
            .prepare(
                "SELECT record_type, data_id, schema_version, data, revision
                 FROM sync_state
                 WHERE revision = ?",
            )
            .map_err(map_sqlite_error)?;
        let mut rows = stmt.query(params![revision]).map_err(map_sqlite_error)?;
        let mut results = Vec::new();
        while let Some(row) = rows.next().map_err(map_sqlite_error)? {
            results.push(Record {
                id: RecordId::new(
                    row.get::<_, String>(0).map_err(map_sqlite_error)?,
                    row.get::<_, String>(1).map_err(map_sqlite_error)?,
                ),
                schema_version: row.get(2).map_err(map_sqlite_error)?,
                data: serde_json::from_str(&row.get::<_, String>(3).map_err(map_sqlite_error)?)?,
                revision: row.get(4).map_err(map_sqlite_error)?,
            });
        }

        Ok(results)
    }
}

/// Base query for payment lookups.
/// Column indices 0-34 are used by `map_payment`, index 35 (`parent_payment_id`) is only used by `get_payments_by_parent_ids`.
const SELECT_PAYMENT_SQL: &str = "
    SELECT p.id,
           p.payment_type,
           p.status,
           p.amount,
           p.fees,
           p.timestamp,
           p.method,
           p.withdraw_tx_id,
           pd.tx_id AS deposit_tx_id,
           pd.vout AS deposit_vout,
           p.spark,
           l.invoice AS lightning_invoice,
           l.payment_hash AS lightning_payment_hash,
           l.destination_pubkey AS lightning_destination_pubkey,
           COALESCE(l.description, pm.lnurl_description) AS lightning_description,
           l.preimage AS lightning_preimage,
           l.htlc_status AS lightning_htlc_status,
           l.htlc_expiry_time AS lightning_htlc_expiry_time,
           pm.lnurl_pay_info,
           pm.lnurl_withdraw_info,
           pm.conversion_info,
           t.metadata AS token_metadata,
           t.tx_hash AS token_tx_hash,
           t.tx_type AS token_tx_type,
           t.invoice_details AS token_invoice_details,
           s.invoice_details AS spark_invoice_details,
           s.htlc_details AS spark_htlc_details,
           lrm.nostr_zap_request AS lnurl_nostr_zap_request,
           lrm.nostr_zap_receipt AS lnurl_nostr_zap_receipt,
           lrm.sender_comment AS lnurl_sender_comment,
           lrm.payment_hash AS lnurl_payment_hash,
           pm.conversion_status,
           p.withdraw_vout,
           p.withdraw_destination_address,
           lrm.lightning_address AS lnurl_lightning_address,
           pm.parent_payment_id
      FROM payments p
      LEFT JOIN payment_details_lightning l ON p.id = l.payment_id
      LEFT JOIN payment_details_token t ON p.id = t.payment_id
      LEFT JOIN payment_details_spark s ON p.id = s.payment_id
      LEFT JOIN payment_details_deposit pd ON p.id = pd.payment_id
      LEFT JOIN payment_metadata pm ON p.id = pm.payment_id
      LEFT JOIN lnurl_receive_metadata lrm ON l.payment_hash = lrm.payment_hash";

#[allow(clippy::too_many_lines)]
fn map_payment(row: &Row<'_>) -> Result<Payment, rusqlite::Error> {
    let withdraw_tx_id: Option<String> = row.get(7)?;
    let deposit_tx_id: Option<String> = row.get(8)?;
    let spark: Option<i32> = row.get(10)?;
    let lightning_invoice: Option<String> = row.get(11)?;
    let token_metadata: Option<String> = row.get(21)?;
    let details = match (
        lightning_invoice,
        withdraw_tx_id,
        deposit_tx_id,
        spark,
        token_metadata,
    ) {
        (Some(invoice), _, _, _, _) => {
            let payment_hash: String = row.get(12)?;
            let destination_pubkey: String = row.get(13)?;
            let description: Option<String> = row.get(14)?;
            let preimage: Option<String> = row.get(15)?;
            let htlc_status: SparkHtlcStatus =
                row.get::<_, Option<SparkHtlcStatus>>(16)?.ok_or_else(|| {
                    rusqlite::Error::FromSqlConversionFailure(
                        16,
                        rusqlite::types::Type::Null,
                        "htlc_status is required for Lightning payments".into(),
                    )
                })?;
            let htlc_expiry_time: u64 = row.get(17)?;
            let htlc_details = SparkHtlcDetails {
                payment_hash,
                preimage,
                expiry_time: htlc_expiry_time,
                status: htlc_status,
            };
            let lnurl_pay_info: Option<LnurlPayInfo> = row.get(18)?;
            let lnurl_withdraw_info: Option<LnurlWithdrawInfo> = row.get(19)?;
            let lnurl_nostr_zap_request: Option<String> = row.get(27)?;
            let lnurl_nostr_zap_receipt: Option<String> = row.get(28)?;
            let lnurl_sender_comment: Option<String> = row.get(29)?;
            let lnurl_lightning_address: Option<String> = row.get(34)?;
            let lnurl_payment_hash: Option<String> = row.get(30)?;
            let lnurl_receive_metadata = if lnurl_payment_hash.is_some() {
                Some(LnurlReceiveMetadata {
                    nostr_zap_request: lnurl_nostr_zap_request,
                    nostr_zap_receipt: lnurl_nostr_zap_receipt,
                    sender_comment: lnurl_sender_comment,
                    lightning_address: lnurl_lightning_address,
                })
            } else {
                None
            };
            let conversion_info_str: Option<String> = row.get(20)?;
            let conversion_info: Option<ConversionInfo> = conversion_info_str
                .map(|s: String| serde_json_from_str(&s, 20))
                .transpose()?;
            Some(PaymentDetails::Lightning {
                invoice,
                destination_pubkey,
                description,
                htlc_details,
                lnurl_pay_info,
                lnurl_withdraw_info,
                lnurl_receive_metadata,
                conversion_info,
            })
        }
        (_, Some(tx_id), _, _, _) => {
            let vout: Option<u32> = row.get(32)?;
            let destination_address: Option<String> = row.get(33)?;
            // A withdrawal stored before the SDK kept these values has no details
            // until the next sync rewrites it.
            vout.zip(destination_address)
                .map(|(vout, destination_address)| PaymentDetails::Withdraw {
                    tx_id,
                    vout,
                    destination_address,
                })
        }
        (_, _, Some(tx_id), _, _) => Some(PaymentDetails::Deposit {
            tx_id,
            vout: row.get::<_, Option<u32>>(9)?.ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Null,
                    "deposit row missing deposit_vout".into(),
                )
            })?,
        }),
        (_, _, _, Some(_), _) => {
            let invoice_details_str: Option<String> = row.get(25)?;
            let invoice_details = invoice_details_str
                .map(|s| serde_json_from_str(&s, 25))
                .transpose()?;
            let htlc_details_str: Option<String> = row.get(26)?;
            let htlc_details = htlc_details_str
                .map(|s| serde_json_from_str(&s, 26))
                .transpose()?;
            let conversion_info_str: Option<String> = row.get(20)?;
            let conversion_info: Option<ConversionInfo> = conversion_info_str
                .map(|s: String| serde_json_from_str(&s, 20))
                .transpose()?;
            Some(PaymentDetails::Spark {
                invoice_details,
                htlc_details,
                conversion_info,
            })
        }
        (_, _, _, _, Some(metadata)) => {
            let tx_type: TokenTransactionType = row.get(23)?;
            let invoice_details_str: Option<String> = row.get(24)?;
            let invoice_details = invoice_details_str
                .map(|s| serde_json_from_str(&s, 24))
                .transpose()?;
            let conversion_info_str: Option<String> = row.get(20)?;
            let conversion_info: Option<ConversionInfo> = conversion_info_str
                .map(|s: String| serde_json_from_str(&s, 20))
                .transpose()?;
            Some(PaymentDetails::Token {
                metadata: serde_json_from_str(&metadata, 21)?,
                tx_hash: row.get(22)?,
                tx_type,
                invoice_details,
                conversion_info,
            })
        }
        _ => None,
    };
    // Read conversion_status from payment_metadata (column 31)
    let conversion_status: Option<ConversionStatus> = row.get(31)?;
    let conversion_details = conversion_status.map(|status| ConversionDetails {
        status,
        conversions: vec![],
    });

    Ok(Payment {
        id: row.get(0)?,
        payment_type: row.get::<_, String>(1)?.parse().map_err(|e: String| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, e.into())
        })?,
        status: row.get::<_, String>(2)?.parse().map_err(|e: String| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, e.into())
        })?,
        amount: row.get::<_, U128SqlWrapper>(3)?.0,
        fees: row.get::<_, U128SqlWrapper>(4)?.0,
        timestamp: row.get(5)?,
        details,
        method: row.get(6)?,
        conversion_details,
    })
}

impl ToSql for PaymentDetails {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for PaymentDetails {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for PaymentMethod {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::from(self.to_string()))
    }
}

impl FromSql for PaymentMethod {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(i) => {
                let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
                // NOTE: trim_matches/to_lowercase is here, because this used to be serde_json serialized.
                let payment_method: PaymentMethod = s
                    .trim_matches('"')
                    .to_lowercase()
                    .parse()
                    .map_err(|()| FromSqlError::InvalidType)?;
                Ok(payment_method)
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

impl ToSql for TokenTransactionType {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::from(self.to_string()))
    }
}

impl FromSql for TokenTransactionType {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(i) => {
                let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
                let tx_type: TokenTransactionType =
                    s.parse().map_err(|_: String| FromSqlError::InvalidType)?;
                Ok(tx_type)
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

impl ToSql for SparkHtlcStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::from(self.to_string()))
    }
}

impl FromSql for SparkHtlcStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(i) => {
                let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
                let status: SparkHtlcStatus =
                    s.parse().map_err(|_: String| FromSqlError::InvalidType)?;
                Ok(status)
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

impl ToSql for ConversionStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::from(self.to_string()))
    }
}

impl FromSql for ConversionStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(i) => {
                let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
                let status: ConversionStatus =
                    s.parse().map_err(|_: String| FromSqlError::InvalidType)?;
                Ok(status)
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

impl ToSql for DepositClaimError {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for DepositClaimError {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for RefundState {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for RefundState {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for InstantClaimStatus {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for InstantClaimStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for MaxFee {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for MaxFee {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for LnurlPayInfo {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for LnurlPayInfo {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

impl ToSql for LnurlWithdrawInfo {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        to_sql_json(self)
    }
}

impl FromSql for LnurlWithdrawInfo {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        from_sql_json(value)
    }
}

fn to_sql_json<T>(value: T) -> rusqlite::Result<ToSqlOutput<'static>>
where
    T: serde::Serialize,
{
    let json = serde_json::to_string(&value)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    Ok(rusqlite::types::ToSqlOutput::from(json))
}

fn from_sql_json<T>(value: ValueRef<'_>) -> FromSqlResult<T>
where
    T: serde::de::DeserializeOwned,
{
    match value {
        ValueRef::Text(i) => {
            let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
            let deserialized: T = serde_json::from_str(s).map_err(|_| FromSqlError::InvalidType)?;
            Ok(deserialized)
        }
        _ => Err(FromSqlError::InvalidType),
    }
}

fn serde_json_from_str<T>(value: &str, index: usize) -> Result<T, rusqlite::Error>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(value).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

struct U128SqlWrapper(u128);

impl ToSql for U128SqlWrapper {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        let string = self.0.to_string();
        Ok(rusqlite::types::ToSqlOutput::from(string))
    }
}

impl FromSql for U128SqlWrapper {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(i) => {
                let s = std::str::from_utf8(i).map_err(|e| FromSqlError::Other(Box::new(e)))?;
                let integer = s.parse::<u128>().map_err(|_| FromSqlError::InvalidType)?;
                Ok(U128SqlWrapper(integer))
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

#[cfg(test)]
mod tests {

    use crate::{
        SqliteStorage, Storage,
        persist::{ObjectCacheRepository, PaymentMetadata},
    };
    use std::{path::PathBuf, sync::Arc};

    /// Helper function to create a temporary directory for tests
    /// Uses std library to avoid external dependency
    fn create_temp_dir(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        // Use UUID for uniqueness to avoid conflicts between parallel tests
        path.push(format!("breez-test-{}-{}", name, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn test_storage() {
        let temp_dir = create_temp_dir("sqlite_storage");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        Box::pin(crate::persist::tests::test_storage(Box::new(storage))).await;
    }

    #[tokio::test]
    async fn test_watched_deposit_addresses() {
        let temp_dir = create_temp_dir("sqlite_storage_watched_addresses");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_watched_deposit_addresses(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_leaf_recoveries() {
        let temp_dir = create_temp_dir("sqlite_storage_leaf_recoveries");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_leaf_recoveries(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_unclaimed_deposits_crud() {
        let temp_dir = create_temp_dir("sqlite_storage_deposits");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_unclaimed_deposits_crud(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_deposit_refunds() {
        let temp_dir = create_temp_dir("sqlite_storage_refund_tx");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_deposit_refunds(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_instant_claim_status() {
        let temp_dir = create_temp_dir("sqlite_storage_instant_claim");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_instant_claim_status(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_deposit_max_claim_fee() {
        let temp_dir = create_temp_dir("sqlite_storage_max_claim_fee");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_deposit_max_claim_fee(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_type_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_type_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_type_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_status_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_status_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_status_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_asset_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_asset_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_asset_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_timestamp_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_timestamp_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_timestamp_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_spark_htlc_status_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_htlc_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_spark_htlc_status_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_lightning_htlc_details_and_status_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_htlc_details");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_lightning_htlc_details_and_status_filtering(Box::new(storage))
            .await;
    }

    #[tokio::test]
    async fn test_conversion_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_conversion_refund_needed_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_conversion_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_token_transaction_type_filtering() {
        let temp_dir = create_temp_dir("sqlite_storage_token_transaction_type_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_token_transaction_type_filtering(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_combined_filters() {
        let temp_dir = create_temp_dir("sqlite_storage_combined_filter");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_combined_filters(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_sort_order() {
        let temp_dir = create_temp_dir("sqlite_storage_sort_order");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_sort_order(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_paged_payments_with_tied_timestamps() {
        let temp_dir = create_temp_dir("sqlite_storage_paged_payments_with_tied_timestamps");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_paged_payments_with_tied_timestamps(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_filtered_payments_offset() {
        let temp_dir = create_temp_dir("sqlite_storage_filtered_payments_offset");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_filtered_payments_offset(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_metadata() {
        let temp_dir = create_temp_dir("sqlite_storage_payment_request_metadata");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_metadata(Box::new(storage)).await;
    }

    /// Not in the shared suite: a `MySQL` settings key cannot hold a whole invoice.
    #[tokio::test]
    async fn test_payment_metadata_saved_under_the_whole_invoice() {
        let temp_dir = create_temp_dir("sqlite_storage_payment_metadata_whole_invoice");
        let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
        let cache = ObjectCacheRepository::new(Arc::clone(&storage));
        let invoice = "s".repeat(300);
        let whole_invoice_key = format!("payment_metadata-{invoice}");
        let metadata = |description: &str| PaymentMetadata {
            lnurl_description: Some(description.to_string()),
            ..Default::default()
        };
        storage
            .set_cached_item(
                whole_invoice_key.clone(),
                serde_json::to_string(&metadata("older")).unwrap(),
            )
            .await
            .unwrap();

        let fetched = cache.fetch_payment_metadata(&invoice).await.unwrap();
        assert_eq!(fetched.unwrap().lnurl_description.as_deref(), Some("older"));

        cache
            .save_payment_metadata(&invoice, &metadata("newer"))
            .await
            .unwrap();
        let fetched = cache.fetch_payment_metadata(&invoice).await.unwrap();
        assert_eq!(fetched.unwrap().lnurl_description.as_deref(), Some("newer"));

        cache.delete_payment_metadata(&invoice).await.unwrap();
        assert!(
            cache
                .fetch_payment_metadata(&invoice)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            storage
                .get_cached_item(whole_invoice_key)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_payment_details_update_persistence() {
        let temp_dir = create_temp_dir("sqlite_storage_payment_details_update");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_details_update_persistence(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_withdraw_details() {
        let temp_dir = create_temp_dir("sqlite_storage_withdraw_details");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_withdraw_details(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_terminal_status_is_not_replaced() {
        let temp_dir = create_temp_dir("sqlite_storage_payment_terminal_guard");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_terminal_status_is_not_replaced(Box::new(storage))
            .await;
    }

    #[tokio::test]
    async fn test_sync_storage() {
        let temp_dir = create_temp_dir("sqlite_sync_storage");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_sync_storage(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_sync_cursor() {
        let temp_dir = create_temp_dir("sqlite_sync_cursor");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_sync_cursor(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_sync_reset() {
        let temp_dir = create_temp_dir("sqlite_sync_reset");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_sync_reset(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_sync_get_records() {
        let temp_dir = create_temp_dir("sqlite_sync_get_records");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_sync_get_records(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_payment_metadata_merge() {
        let temp_dir = create_temp_dir("sqlite_payment_metadata_merge");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_payment_metadata_merge(Box::new(storage)).await;
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn test_migration_tx_type() {
        use crate::{
            Payment, PaymentDetails, PaymentMethod, PaymentStatus, PaymentTokenMetadata,
            PaymentType, Storage, TokenTransactionType,
            persist::{StorageListPaymentsRequest, StoragePaymentDetailsFilter},
        };
        use rusqlite::{Connection, params};
        use rusqlite_migration::{M, Migrations};

        let temp_dir = create_temp_dir("sqlite_migration_tx_type");
        let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

        // Step 1: Create database at version 21 (before tx_type migration)
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let migrations_before_tx_type: Vec<_> = SqliteStorage::current_migrations()
                .iter()
                .take(22) // Migrations 0-21 (index 22 is the tx_type migration)
                .map(|s| M::up(s))
                .collect();
            let migrations = Migrations::new(migrations_before_tx_type);
            migrations.to_latest(&mut conn).unwrap();
        }

        // Step 2: Insert a token payment WITHOUT tx_type column
        {
            let conn = Connection::open(&db_path).unwrap();

            // Insert into payments table
            conn.execute(
                "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    "token-migration-test",
                    "send",
                    "completed",
                    "5000",
                    "10",
                    1_234_567_890_i64,
                    "\"token\""
                ],
            )
            .unwrap();

            // Insert into payment_details_token WITHOUT tx_type (pre-migration)
            let metadata = serde_json::json!({
                "identifier": "test-token-id",
                "issuer_public_key": format!("02{}", "a".repeat(64)),
                "name": "Test Token",
                "ticker": "TST",
                "decimals": 8,
                "max_supply": 1_000_000_u128,
                "is_freezable": false
            });

            conn.execute(
                "INSERT INTO payment_details_token (payment_id, metadata, tx_hash)
                 VALUES (?, ?, ?)",
                params![
                    "token-migration-test",
                    metadata.to_string(),
                    "0xabcdef1234567890"
                ],
            )
            .unwrap();
        }

        // Step 3: Open with SqliteStorage (triggers migration to latest)
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        // Step 4: Verify the migrated token payment
        let migrated_payment = storage
            .get_payment_by_id("token-migration-test".to_string())
            .await
            .unwrap();

        assert_eq!(migrated_payment.id, "token-migration-test");
        assert_eq!(migrated_payment.amount, 5000);
        assert_eq!(migrated_payment.fees, 10);
        assert_eq!(migrated_payment.status, PaymentStatus::Completed);
        assert_eq!(migrated_payment.payment_type, PaymentType::Send);
        assert_eq!(migrated_payment.method, PaymentMethod::Token);

        // Verify token payment details have the default txType
        match migrated_payment.details {
            Some(PaymentDetails::Token {
                metadata,
                tx_hash,
                tx_type,
                ..
            }) => {
                assert_eq!(metadata.identifier, "test-token-id");
                assert_eq!(metadata.name, "Test Token");
                assert_eq!(metadata.ticker, "TST");
                assert_eq!(metadata.decimals, 8);
                assert_eq!(tx_hash, "0xabcdef1234567890");
                // Key assertion: migration added default tx_type
                assert_eq!(
                    tx_type,
                    TokenTransactionType::Transfer,
                    "Migration should add default txType 'transfer' to token payments"
                );
            }
            _ => panic!("Expected Token payment details"),
        }

        // Step 5: Insert a new token payment with explicit tx_type
        let new_payment = Payment {
            id: "new-token-payment".to_string(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 8000,
            fees: 20,
            timestamp: 1_234_567_891,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: PaymentTokenMetadata {
                    identifier: "another-token-id".to_string(),
                    issuer_public_key: format!("02{}", "b".repeat(64)),
                    name: "Another Token".to_string(),
                    ticker: "ATK".to_string(),
                    decimals: 6,
                    max_supply: 2_000_000,
                    is_freezable: true,
                },
                tx_hash: "0x1111222233334444".to_string(),
                tx_type: TokenTransactionType::Mint,
                invoice_details: None,
                conversion_info: None,
            }),
            conversion_details: None,
        };

        storage.apply_payment_update(new_payment).await.unwrap();

        // Step 6: List all payments
        let request = StorageListPaymentsRequest {
            type_filter: None,
            status_filter: None,
            asset_filter: None,
            payment_details_filter: None,
            conversion_status_filter: None,
            from_timestamp: None,
            to_timestamp: None,
            offset: None,
            limit: None,
            sort_ascending: Some(true),
        };

        let payments = storage.list_payments(request).await.unwrap();
        assert_eq!(payments.len(), 2, "Should have both payments");

        // Verify migrated payment has Transfer type
        let migrated = payments
            .iter()
            .find(|p| p.id == "token-migration-test")
            .unwrap();
        match &migrated.details {
            Some(PaymentDetails::Token { tx_type, .. }) => {
                assert_eq!(*tx_type, TokenTransactionType::Transfer);
            }
            _ => panic!("Expected Token payment details"),
        }

        // Verify new payment has Mint type
        let new = payments
            .iter()
            .find(|p| p.id == "new-token-payment")
            .unwrap();
        match &new.details {
            Some(PaymentDetails::Token { tx_type, .. }) => {
                assert_eq!(*tx_type, TokenTransactionType::Mint);
            }
            _ => panic!("Expected Token payment details"),
        }

        // Step 7: Test filtering by token transaction type
        let transfer_filter = StorageListPaymentsRequest {
            type_filter: None,
            status_filter: None,
            asset_filter: None,
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Token {
                conversion_filter: None,
                tx_hash: None,
                tx_type: Some(TokenTransactionType::Transfer),
            }]),
            conversion_status_filter: None,
            from_timestamp: None,
            to_timestamp: None,
            offset: None,
            limit: None,
            sort_ascending: Some(true),
        };

        let transfer_payments = storage.list_payments(transfer_filter).await.unwrap();
        assert_eq!(
            transfer_payments.len(),
            1,
            "Should find only the Transfer payment"
        );
        assert_eq!(transfer_payments[0].id, "token-migration-test");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn test_migration_htlc_details() {
        use crate::{
            PaymentDetails, SparkHtlcStatus, Storage,
            persist::{StorageListPaymentsRequest, StoragePaymentDetailsFilter},
        };
        use rusqlite::{Connection, params};
        use rusqlite_migration::{M, Migrations};

        let temp_dir = create_temp_dir("sqlite_migration_htlc_details");
        let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

        // Step 1: Create database at version 23 (before the htlc_status backfill migration)
        // This includes the ALTER TABLE that adds htlc_status and htlc_expiry_time columns (migration 22)
        // but not the backfill UPDATE (migration 23).
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let migrations_before_backfill: Vec<_> = SqliteStorage::current_migrations()
                .iter()
                .take(23) // Migrations 0-22
                .map(|s| M::up(s))
                .collect();
            let migrations = Migrations::new(migrations_before_backfill);
            migrations.to_latest(&mut conn).unwrap();
        }

        // Step 2: Insert Lightning payments with different statuses to test all branches
        {
            let conn = Connection::open(&db_path).unwrap();

            // Insert a Completed Lightning payment
            conn.execute(
                "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    "ln-completed",
                    "send",
                    "completed",
                    "1000",
                    "10",
                    1_700_000_001_i64,
                    "\"lightning\""
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey, preimage)
                 VALUES (?, ?, ?, ?, ?)",
                params![
                    "ln-completed",
                    "lnbc_completed",
                    "hash_completed_0123456789abcdef0123456789abcdef0123456789abcdef01234567",
                    "03pubkey1",
                    "preimage_completed"
                ],
            )
            .unwrap();

            // Insert a Pending Lightning payment
            conn.execute(
                "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    "ln-pending",
                    "receive",
                    "pending",
                    "2000",
                    "0",
                    1_700_000_002_i64,
                    "\"lightning\""
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                 VALUES (?, ?, ?, ?)",
                params![
                    "ln-pending",
                    "lnbc_pending",
                    "hash_pending_0123456789abcdef0123456789abcdef0123456789abcdef012345678",
                    "03pubkey2"
                ],
            )
            .unwrap();

            // Insert a Failed Lightning payment
            conn.execute(
                "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![
                    "ln-failed",
                    "send",
                    "failed",
                    "3000",
                    "5",
                    1_700_000_003_i64,
                    "\"lightning\""
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                 VALUES (?, ?, ?, ?)",
                params![
                    "ln-failed",
                    "lnbc_failed",
                    "hash_failed_0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    "03pubkey3"
                ],
            )
            .unwrap();
        }

        // Step 3: Open with SqliteStorage (triggers migration 23 - the backfill)
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        // Step 4: Verify Completed → PreimageShared
        let completed = storage
            .get_payment_by_id("ln-completed".to_string())
            .await
            .unwrap();
        match &completed.details {
            Some(PaymentDetails::Lightning { htlc_details, .. }) => {
                assert_eq!(htlc_details.status, SparkHtlcStatus::PreimageShared);
                assert_eq!(htlc_details.expiry_time, 0);
                assert_eq!(
                    htlc_details.payment_hash,
                    "hash_completed_0123456789abcdef0123456789abcdef0123456789abcdef01234567"
                );
                assert_eq!(htlc_details.preimage.as_deref(), Some("preimage_completed"));
            }
            _ => panic!("Expected Lightning payment details for ln-completed"),
        }

        // Step 5: Verify Pending → WaitingForPreimage
        let pending = storage
            .get_payment_by_id("ln-pending".to_string())
            .await
            .unwrap();
        match &pending.details {
            Some(PaymentDetails::Lightning { htlc_details, .. }) => {
                assert_eq!(htlc_details.status, SparkHtlcStatus::WaitingForPreimage);
                assert_eq!(htlc_details.expiry_time, 0);
                assert_eq!(
                    htlc_details.payment_hash,
                    "hash_pending_0123456789abcdef0123456789abcdef0123456789abcdef012345678"
                );
                assert!(htlc_details.preimage.is_none());
            }
            _ => panic!("Expected Lightning payment details for ln-pending"),
        }

        // Step 6: Verify Failed → Returned
        let failed = storage
            .get_payment_by_id("ln-failed".to_string())
            .await
            .unwrap();
        match &failed.details {
            Some(PaymentDetails::Lightning { htlc_details, .. }) => {
                assert_eq!(htlc_details.status, SparkHtlcStatus::Returned);
                assert_eq!(htlc_details.expiry_time, 0);
            }
            _ => panic!("Expected Lightning payment details for ln-failed"),
        }

        // Step 7: Verify filtering by htlc_status works on migrated data
        let waiting_payments = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                    htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                    conversion_filter: None,
                }]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(waiting_payments.len(), 1);
        assert_eq!(waiting_payments[0].id, "ln-pending");

        let preimage_shared = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                    htlc_status: Some(vec![SparkHtlcStatus::PreimageShared]),
                    conversion_filter: None,
                }]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(preimage_shared.len(), 1);
        assert_eq!(preimage_shared[0].id, "ln-completed");

        let returned = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                    htlc_status: Some(vec![SparkHtlcStatus::Returned]),
                    conversion_filter: None,
                }]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(returned.len(), 1);
        assert_eq!(returned[0].id, "ln-failed");
    }

    #[tokio::test]
    async fn test_cross_chain_swaps_crud() {
        let temp_dir = create_temp_dir("cross_chain_swaps_crud");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_cross_chain_swaps_crud(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_contacts_crud() {
        let temp_dir = create_temp_dir("contacts_crud");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_contacts_crud(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_paged_contacts_with_tied_names() {
        let temp_dir = create_temp_dir("paged_contacts_with_tied_names");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_paged_contacts_with_tied_names(Box::new(storage)).await;
    }

    /// Migration backfill: an untyped (pre-migration) AMM `conversion_info`
    /// row is upgraded to a tagged enum and reads back via the strict
    /// `from_json_string_opt::<ConversionInfo>` path that `list_payments` /
    /// `get_payment_by_id` use.
    #[tokio::test]
    async fn test_migration_conversion_info_type_discriminator() {
        use crate::{ConversionInfo, ConversionStatus, PaymentDetails, Storage};
        use rusqlite::{Connection, params};
        use rusqlite_migration::{M, Migrations};

        let temp_dir = create_temp_dir("sqlite_migration_conversion_info_discriminator");
        let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

        // Step 1: bring the database up to the state before the discriminator
        // backfill — the conversion_info column exists, but no `"type"` tag has
        // been backfilled yet.
        // Locate it by content so later appended migrations don't shift it off
        // the end.
        let backfill_index = SqliteStorage::current_migrations()
            .iter()
            .position(|s| s.contains("'$.type', 'amm'"))
            .expect("conversion_info backfill migration present");
        {
            let mut conn = Connection::open(&db_path).unwrap();
            let migrations_before_backfill: Vec<_> = SqliteStorage::current_migrations()
                .iter()
                .take(backfill_index)
                .map(|s| M::up(s))
                .collect();
            let migrations = Migrations::new(migrations_before_backfill);
            migrations.to_latest(&mut conn).unwrap();
        }

        // Step 2: insert a payment + a pre-migration conversion_info row
        // (no `"type"` tag — the shape an older SDK would have written).
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method, spark)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    "conv-migration-test",
                    "send",
                    "completed",
                    "5000",
                    "10",
                    1_234_567_890_i64,
                    "\"spark\"",
                    1_i32
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO payment_details_spark (payment_id) VALUES (?)",
                params!["conv-migration-test"],
            )
            .unwrap();

            let untyped_conversion_info = serde_json::json!({
                "pool_id": "pool-pre",
                "conversion_id": "conv-pre",
                "status": "Completed",
                "fee": "42",
                "purpose": null,
            });
            conn.execute(
                "INSERT INTO payment_metadata (payment_id, conversion_info)
                 VALUES (?, ?)",
                params!["conv-migration-test", untyped_conversion_info.to_string()],
            )
            .unwrap();
        }

        // Step 3: open with `SqliteStorage` so the backfill migration runs.
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        // Step 4: read back via the strict tagged-enum path.
        let payment = storage
            .get_payment_by_id("conv-migration-test".to_string())
            .await
            .unwrap();
        let Some(PaymentDetails::Spark {
            conversion_info, ..
        }) = payment.details
        else {
            panic!("Expected Spark payment details");
        };
        match conversion_info.expect("conversion_info should be set") {
            ConversionInfo::Amm {
                pool_id,
                conversion_id,
                status,
                fee,
                ..
            } => {
                assert_eq!(pool_id, "pool-pre");
                assert_eq!(conversion_id, "conv-pre");
                assert_eq!(status, ConversionStatus::Completed);
                assert_eq!(fee, Some(42));
            }
            other => panic!("Expected ConversionInfo::Amm, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_conversion_status_persistence() {
        let temp_dir = create_temp_dir("sqlite_conversion_status_persistence");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        crate::persist::tests::test_conversion_status_persistence(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_insert_boltz_conversion_info() {
        let temp_dir = create_temp_dir("sqlite_insert_boltz_conversion_info");
        let storage = SqliteStorage::new(&temp_dir).unwrap();
        crate::persist::tests::test_insert_boltz_conversion_info(Box::new(storage)).await;
    }

    #[tokio::test]
    async fn test_update_boltz_status_to_completed() {
        let temp_dir = create_temp_dir("sqlite_update_boltz_status_to_completed");
        let storage = SqliteStorage::new(&temp_dir).unwrap();
        crate::persist::tests::test_update_boltz_status_to_completed(Box::new(storage)).await;
    }

    /// Simulates the post-migration state for a legacy deposit: a row exists in
    /// `payments` with `method = 'deposit'` but no matching `payment_details_deposit`
    /// row (the SSP `user_request` hasn't been re-fetched yet). `list_payments` must
    /// return the payment with `details: None` and `method: Deposit` preserved,
    /// rather than failing the whole call.
    #[tokio::test]
    async fn test_legacy_deposit_without_details_row_returns_none() {
        use crate::PaymentMethod;
        use crate::persist::{Storage, StorageListPaymentsRequest};
        use rusqlite::params;

        let temp_dir = create_temp_dir("sqlite_legacy_deposit");
        let storage = SqliteStorage::new(&temp_dir).unwrap();

        // Insert a deposit payments row directly, bypassing insert_payment_in_tx
        // so no payment_details_deposit row is written.
        let conn = storage.get_connection().unwrap();
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                "legacy-deposit-1",
                "receive",
                "completed",
                "1000",
                "0",
                1_000_i64,
                PaymentMethod::Deposit,
            ],
        )
        .unwrap();

        let payments = storage
            .list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap();

        let p = payments
            .iter()
            .find(|p| p.id == "legacy-deposit-1")
            .expect("legacy deposit must appear in list_payments");
        assert!(
            p.details.is_none(),
            "legacy deposit must surface with details: None, got {:?}",
            p.details
        );
        assert_eq!(p.method, PaymentMethod::Deposit);
    }
}
