/**
 * CommonJS implementation for Node.js SQLite Storage
 */

// Try to require better-sqlite3 from the calling module's context
let Database;
try {
  // Get the calling module's directory to resolve dependencies from there
  const mainModule = require.main;
  if (mainModule) {
    Database = mainModule.require("better-sqlite3");
  } else {
    Database = require("better-sqlite3");
  }
} catch (error) {
  // Fallback: try direct require
  try {
    Database = require("better-sqlite3");
  } catch (fallbackError) {
    throw new Error(
      `better-sqlite3 not found. Please install it in your project: npm install better-sqlite3@^12.2.0\n` +
        `Original error: ${error.message}\nFallback error: ${fallbackError.message}`
    );
  }
}

const { StorageError } = require("./errors.cjs");
const { MigrationManager } = require("./migrations.cjs");

// JSON has no BigInt, so u128 amounts are stored as decimal strings, which the
// SDK reads back as BigInts.
function toJson(value) {
  return JSON.stringify(value, (_key, v) =>
    typeof v === "bigint"
      ? v.toString()
      : v instanceof Map
        ? Object.fromEntries(v)
        : v
  );
}

/**
 * Base query for payment lookups.
 * All columns are accessed by name in _rowToPayment.
 * parent_payment_id is only used by getPaymentsByParentIds.
 */
const SELECT_PAYMENT_SQL = `
    SELECT p.id,
           p.payment_type,
           p.status,
           p.amount,
           p.fees,
           p.timestamp,
           p.method,
           p.withdraw_tx_id,
           p.withdraw_vout,
           p.withdraw_destination_address,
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
           pm.conversion_status,
           t.metadata AS token_metadata,
           t.tx_hash AS token_tx_hash,
           t.tx_type AS token_tx_type,
           t.invoice_details AS token_invoice_details,
           s.invoice_details AS spark_invoice_details,
           s.htlc_details AS spark_htlc_details,
           lrm.nostr_zap_request AS lnurl_nostr_zap_request,
           lrm.nostr_zap_receipt AS lnurl_nostr_zap_receipt,
           lrm.sender_comment AS lnurl_sender_comment,
           lrm.lightning_address AS lnurl_lightning_address,
           lrm.payment_hash AS lnurl_payment_hash,
           pm.parent_payment_id
      FROM payments p
      LEFT JOIN payment_details_lightning l ON p.id = l.payment_id
      LEFT JOIN payment_details_token t ON p.id = t.payment_id
      LEFT JOIN payment_details_spark s ON p.id = s.payment_id
      LEFT JOIN payment_details_deposit pd ON p.id = pd.payment_id
      LEFT JOIN payment_metadata pm ON p.id = pm.payment_id
      LEFT JOIN lnurl_receive_metadata lrm ON l.payment_hash = lrm.payment_hash`;

class SqliteStorage {
  constructor(dbPath, logger = null) {
    this.dbPath = dbPath;
    this.db = null;
    this.migrationManager = null;
    this.logger = logger;
  }

  /**
   * Initialize the database
   */
  initialize() {
    try {
      this.db = new Database(this.dbPath);

      this.migrationManager = new MigrationManager(
        this.db,
        StorageError,
        this.logger
      );
      this.migrationManager.migrate();

      return this;
    } catch (error) {
      throw new StorageError(
        `Failed to initialize database at '${this.dbPath}': ${error.message}`,
        error
      );
    }
  }

  /**
   * Close the database connection
   */
  close() {
    if (this.db) {
      this.db.close();
      this.db = null;
    }
  }

  // ===== Cache Operations =====

  getCachedItem(key) {
    try {
      const stmt = this.db.prepare("SELECT value FROM settings WHERE key = ?");
      const row = stmt.get(key);
      return Promise.resolve(row ? row.value : null);
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to get cached item '${key}': ${error.message}`,
          error
        )
      );
    }
  }

  setCachedItem(key, value) {
    try {
      const stmt = this.db.prepare(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)"
      );
      stmt.run(key, value);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to set cached item '${key}': ${error.message}`,
          error
        )
      );
    }
  }

  deleteCachedItem(key) {
    try {
      const stmt = this.db.prepare("DELETE FROM settings WHERE key = ?");
      stmt.run(key);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to delete cached item '${key}': ${error.message}`,
          error
        )
      );
    }
  }

  // ===== Payment Operations =====

  listPayments(request) {
    try {
      // Handle null/undefined values by using default values
      const actualOffset = request.offset != null ? request.offset : 0;
      const actualLimit = request.limit != null ? request.limit : 4294967295; // u32::MAX

      // Build WHERE clauses based on filters
      const whereClauses = [];
      const params = [];

      // Filter by payment type
      if (request.typeFilter && request.typeFilter.length > 0) {
        const placeholders = request.typeFilter.map(() => "?").join(", ");
        whereClauses.push(`p.payment_type IN (${placeholders})`);
        params.push(...request.typeFilter);
      }

      // Filter by status
      if (request.statusFilter && request.statusFilter.length > 0) {
        const placeholders = request.statusFilter.map(() => "?").join(", ");
        whereClauses.push(`p.status IN (${placeholders})`);
        params.push(...request.statusFilter);
      }

      if (
        request.conversionStatusFilter &&
        request.conversionStatusFilter.length > 0
      ) {
        const placeholders = request.conversionStatusFilter
          .map(() => "?")
          .join(", ");
        whereClauses.push(`pm.conversion_status IN (${placeholders})`);
        params.push(...request.conversionStatusFilter);
      }

      // Filter by timestamp range
      if (request.fromTimestamp != null) {
        whereClauses.push("p.timestamp >= ?");
        params.push(request.fromTimestamp);
      }

      if (request.toTimestamp != null) {
        whereClauses.push("p.timestamp < ?");
        params.push(request.toTimestamp);
      }

      // Filter by payment details. If any filter matches, we include the payment
      if (request.paymentDetailsFilter && request.paymentDetailsFilter.length > 0) {
        const allPaymentDetailsClauses = [];
        for (const paymentDetailsFilter of request.paymentDetailsFilter) {
          const paymentDetailsClauses = [];
          // Base type check: ensure payment type matches the filter type
          if (paymentDetailsFilter.type === "spark") {
            paymentDetailsClauses.push("p.spark = 1");
          } else if (paymentDetailsFilter.type === "token") {
            paymentDetailsClauses.push("p.spark IS NULL AND t.tx_hash IS NOT NULL");
          } else if (paymentDetailsFilter.type === "lightning") {
            paymentDetailsClauses.push("l.htlc_status IS NOT NULL");
          }
          // Filter by HTLC status (Spark or Lightning)
          const htlcAlias =
            paymentDetailsFilter.type === "spark" ? "s"
              : paymentDetailsFilter.type === "lightning" ? "l"
                : null;
          if (
            htlcAlias &&
            paymentDetailsFilter.htlcStatus !== undefined &&
            paymentDetailsFilter.htlcStatus.length > 0
          ) {
            const placeholders = paymentDetailsFilter.htlcStatus
              .map(() => "?")
              .join(", ");
            if (htlcAlias === "l") {
              // Lightning: htlc_status is a direct column
              paymentDetailsClauses.push(
                `l.htlc_status IN (${placeholders})`
              );
            } else {
              // Spark: htlc_details is still JSON
              paymentDetailsClauses.push(
                `json_extract(s.htlc_details, '$.status') IN (${placeholders})`
              );
            }
            params.push(...paymentDetailsFilter.htlcStatus);
          }
          // Filter by conversion type + status
          if (
            (paymentDetailsFilter.type === "spark" ||
              paymentDetailsFilter.type === "token" ||
              paymentDetailsFilter.type === "lightning") &&
              paymentDetailsFilter.conversionFilter !== undefined
          ) {
            // For Lightning, `conversion_info.type` is the discriminator, so there
            // is no payment-type column check.
            const typeCheck =
              paymentDetailsFilter.type === "spark"
                ? "p.spark = 1"
                : paymentDetailsFilter.type === "token"
                  ? "p.spark IS NULL"
                  : null;
            let statusClause;
            if (paymentDetailsFilter.conversionFilter === "ammRefundNeeded") {
              statusClause = "json_extract(pm.conversion_info, '$.type') = 'amm' AND json_extract(pm.conversion_info, '$.status') = 'refundNeeded'";
            } else if (paymentDetailsFilter.conversionFilter === "orchestraPending") {
              statusClause = "json_extract(pm.conversion_info, '$.type') = 'orchestra' AND json_extract(pm.conversion_info, '$.status') NOT IN ('completed', 'failed', 'refunded')";
            } else if (paymentDetailsFilter.conversionFilter === "ammUnsettled") {
              statusClause = "json_extract(pm.conversion_info, '$.type') = 'amm' AND json_extract(pm.conversion_info, '$.status') IN ('pending', 'refundNeeded')";
            }
            if (statusClause) {
              const prefix = typeCheck ? `${typeCheck} AND ` : "";
              paymentDetailsClauses.push(
                `${prefix}pm.conversion_info IS NOT NULL AND ${statusClause}`
              );
            }
          }
          // Filter by token transaction hash
          if (
            paymentDetailsFilter.type === "token" &&
            paymentDetailsFilter.txHash !== undefined
          ) {
            paymentDetailsClauses.push("t.tx_hash = ?");
            params.push(paymentDetailsFilter.txHash);
          }
          // Filter by token transaction type
          if (
            paymentDetailsFilter.type === "token" &&
            paymentDetailsFilter.txType !== undefined
          ) {
            paymentDetailsClauses.push("t.tx_type = ?");
            params.push(paymentDetailsFilter.txType);
          }
          if (paymentDetailsClauses.length > 0) {
            allPaymentDetailsClauses.push(`(${paymentDetailsClauses.join(" AND ")})`);
          }
        }

        if (allPaymentDetailsClauses.length > 0) {
          whereClauses.push(`(${allPaymentDetailsClauses.join(" OR ")})`);
        }
      }

      // Filter by payment details/method
      if (request.assetFilter) {
        const assetFilter = request.assetFilter;
        if (assetFilter.type === "bitcoin") {
          whereClauses.push("t.metadata IS NULL");
        } else if (assetFilter.type === "token") {
          whereClauses.push("t.metadata IS NOT NULL");
          if (assetFilter.tokenIdentifier) {
            whereClauses.push("json_extract(t.metadata, '$.identifier') = ?");
            params.push(assetFilter.tokenIdentifier);
          }
        }
      }

      // Exclude child payments (those with a parent_payment_id)
      // Nested payments are listed only for unsettled conversion legs, which
      // usually sit under the payment they serve.
      const includesNested = (request.paymentDetailsFilter || []).some(
        (filter) => filter.conversionFilter === "ammUnsettled"
      );
      if (!includesNested) {
        whereClauses.push("pm.parent_payment_id IS NULL");
      }

      // Build the WHERE clause
      const whereSql =
        whereClauses.length > 0 ? `WHERE ${whereClauses.join(" AND ")}` : "";

      // Determine sort order
      const orderDirection = request.sortAscending ? "ASC" : "DESC";
      const query = `${SELECT_PAYMENT_SQL} ${whereSql} ORDER BY p.timestamp ${orderDirection}, p.id ${orderDirection} LIMIT ? OFFSET ?`;

      params.push(actualLimit, actualOffset);
      const stmt = this.db.prepare(query);
      const rows = stmt.all(...params);
      const payments = rows.map(this._rowToPayment.bind(this));
      return Promise.resolve(payments);
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to list payments (request: ${toJson(request)}: ${
            error.message
          }`,
          error
        )
      );
    }
  }

  async applyPaymentUpdate(payment) {
    if (!payment) {
      throw new StorageError("Payment cannot be null or undefined");
    }

    try {
      const selectStatus = this.db.prepare(
        "SELECT status FROM payments WHERE id = ?"
      );
      let shouldEmit = false;
      const transaction = this.db.transaction(() => {
        const row = selectStatus.get(payment.id);
        const stored = row
          ? this._normalizePaymentStatus(row.status)
          : null;
        const next = this._normalizePaymentStatus(payment.status);

        if (stored == null) {
          this._runPaymentUpsert(payment);
          shouldEmit = true;
        } else if (stored === next) {
          this._log(
            "DEBUG",
            `Skipping redundant payment event: id=${payment.id} status=${next}`
          );
          this._runPaymentUpsert(payment);
          shouldEmit = false;
        } else if (this._isFinalPaymentStatus(stored)) {
          this._log(
            "WARN",
            `Skipping payment update (would replace terminal status): id=${payment.id} stored=${stored} new=${next}`
          );
          shouldEmit = false;
        } else {
          this._runPaymentUpsert(payment);
          shouldEmit = true;
        }
      });

      transaction.immediate();
      return shouldEmit;
    } catch (error) {
      throw new StorageError(
        `Failed to apply payment update '${payment.id}': ${error.message}`,
        error
      );
    }
  }

  _runPaymentUpsert(payment) {
    const paymentInsert = this.db.prepare(
      `INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method, withdraw_tx_id, withdraw_vout, withdraw_destination_address, spark)
       VALUES (@id, @paymentType, @status, @amount, @fees, @timestamp, @method, @withdrawTxId, @withdrawVout, @withdrawDestinationAddress, @spark)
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
         spark=excluded.spark`
    );
    const depositInsert = this.db.prepare(
      `INSERT INTO payment_details_deposit
        (payment_id, tx_id, vout)
        VALUES (@id, @txId, @vout)
        ON CONFLICT(payment_id) DO UPDATE SET
          tx_id=excluded.tx_id,
          vout=excluded.vout`
    );
    const lightningInsert = this.db.prepare(
      `INSERT INTO payment_details_lightning
        (payment_id, invoice, payment_hash, destination_pubkey, description, preimage, htlc_status, htlc_expiry_time)
        VALUES (@id, @invoice, @paymentHash, @destinationPubkey, @description, @preimage, @htlcStatus, @htlcExpiryTime)
        ON CONFLICT(payment_id) DO UPDATE SET
          invoice=excluded.invoice,
          payment_hash=excluded.payment_hash,
          destination_pubkey=excluded.destination_pubkey,
          description=excluded.description,
          preimage=COALESCE(excluded.preimage, payment_details_lightning.preimage),
          htlc_status=COALESCE(excluded.htlc_status, payment_details_lightning.htlc_status),
          htlc_expiry_time=COALESCE(excluded.htlc_expiry_time, payment_details_lightning.htlc_expiry_time)`
    );
    const tokenInsert = this.db.prepare(
      `INSERT INTO payment_details_token
        (payment_id, metadata, tx_hash, tx_type, invoice_details)
        VALUES (@id, @metadata, @txHash, @txType, @invoiceDetails)
        ON CONFLICT(payment_id) DO UPDATE SET
          metadata=excluded.metadata,
          tx_hash=excluded.tx_hash,
          tx_type=excluded.tx_type,
          invoice_details=COALESCE(excluded.invoice_details, payment_details_token.invoice_details)`
    );
    const sparkInsert = this.db.prepare(
      `INSERT INTO payment_details_spark
        (payment_id, invoice_details, htlc_details)
        VALUES (@id, @invoiceDetails, @htlcDetails)
        ON CONFLICT(payment_id) DO UPDATE SET
          invoice_details=COALESCE(excluded.invoice_details, payment_details_spark.invoice_details),
          htlc_details=COALESCE(excluded.htlc_details, payment_details_spark.htlc_details)`
    );

    const withdraw = payment.details?.type === "withdraw" ? payment.details : null;
    paymentInsert.run({
      id: payment.id,
      paymentType: payment.paymentType,
      status: payment.status,
      amount: payment.amount.toString(),
      fees: payment.fees.toString(),
      timestamp: payment.timestamp,
      method: payment.method ? toJson(payment.method) : null,
      withdrawTxId: withdraw?.txId ?? null,
      withdrawVout: withdraw?.vout ?? null,
      withdrawDestinationAddress: withdraw?.destinationAddress ?? null,
      spark: payment.details?.type === "spark" ? 1 : null,
    });

    if (payment.details?.type === "deposit") {
      depositInsert.run({
        id: payment.id,
        txId: payment.details.txId,
        vout: payment.details.vout,
      });
    }

    if (
      payment.details?.type === "spark" &&
      (payment.details.invoiceDetails != null ||
        payment.details.htlcDetails != null)
    ) {
      sparkInsert.run({
        id: payment.id,
        invoiceDetails: payment.details.invoiceDetails
          ? toJson(payment.details.invoiceDetails)
          : null,
        htlcDetails: payment.details.htlcDetails
          ? toJson(payment.details.htlcDetails)
          : null,
      });
    }

    if (payment.details?.type === "lightning") {
      lightningInsert.run({
        id: payment.id,
        invoice: payment.details.invoice,
        paymentHash: payment.details.htlcDetails.paymentHash,
        destinationPubkey: payment.details.destinationPubkey,
        description: payment.details.description,
        preimage: payment.details.htlcDetails?.preimage,
        htlcStatus: payment.details.htlcDetails?.status ?? null,
        htlcExpiryTime: payment.details.htlcDetails?.expiryTime ?? 0,
      });
    }

    if (payment.details?.type === "token") {
      tokenInsert.run({
        id: payment.id,
        metadata: toJson(payment.details.metadata),
        txHash: payment.details.txHash,
        txType: payment.details.txType,
        invoiceDetails: payment.details.invoiceDetails
          ? toJson(payment.details.invoiceDetails)
          : null,
      });
    }
  }

  _log(level, line) {
    this.logger?.log({ line, level });
  }

  _normalizePaymentStatus(status) {
    return typeof status === "string" ? status.toLowerCase() : status;
  }

  _isFinalPaymentStatus(status) {
    const normalized = this._normalizePaymentStatus(status);
    return normalized === "completed" || normalized === "failed";
  }


  getPaymentById(id) {
    try {
      if (!id) {
        return Promise.reject(
          new StorageError("Payment ID cannot be null or undefined")
        );
      }

      const stmt = this.db.prepare(`${SELECT_PAYMENT_SQL} WHERE p.id = ?`);
      const row = stmt.get(id);

      if (!row) {
        return Promise.reject(
          new StorageError(`Payment with id '${id}' not found`)
        );
      }

      return Promise.resolve(this._rowToPayment(row));
    } catch (error) {
      if (error instanceof StorageError) return Promise.reject(error);
      const paymentId = id || "unknown";
      return Promise.reject(
        new StorageError(
          `Failed to get payment by id '${paymentId}': ${error.message}`,
          error
        )
      );
    }
  }

  getPaymentByInvoice(invoice) {
    try {
      if (!invoice) {
        return Promise.reject(
          new StorageError("Invoice cannot be null or undefined")
        );
      }

      const stmt = this.db.prepare(`${SELECT_PAYMENT_SQL} WHERE l.invoice = ?`);
      const row = stmt.get(invoice);

      if (!row) {
        return Promise.resolve(null);
      }

      return Promise.resolve(this._rowToPayment(row));
    } catch (error) {
      if (error instanceof StorageError) return Promise.reject(error);
      return Promise.reject(
        new StorageError(
          `Failed to get payment by invoice '${invoice}': ${error.message}`,
          error
        )
      );
    }
  }

  /**
   * Gets payments that have any of the specified parent payment IDs.
   * @param {string[]} parentPaymentIds - Array of parent payment IDs
   * @returns {Promise<Object>} Map of parentPaymentId -> array of Payment objects
   */
  getPaymentsByParentIds(parentPaymentIds) {
    try {
      if (!parentPaymentIds || parentPaymentIds.length === 0) {
        return Promise.resolve({});
      }

      // Early exit if no related payments exist
      const hasRelated = this.db
        .prepare(
          "SELECT EXISTS(SELECT 1 FROM payment_metadata WHERE parent_payment_id IS NOT NULL LIMIT 1)"
        )
        .pluck()
        .get();
      if (!hasRelated) {
        return Promise.resolve({});
      }

      const placeholders = parentPaymentIds.map(() => "?").join(", ");
      const query = `${SELECT_PAYMENT_SQL} WHERE pm.parent_payment_id IN (${placeholders}) ORDER BY p.timestamp ASC`;

      const stmt = this.db.prepare(query);
      const rows = stmt.all(...parentPaymentIds);

      // Group payments by parent_payment_id
      const result = {};
      for (const row of rows) {
        const parentId = row.parent_payment_id;
        if (!result[parentId]) {
          result[parentId] = [];
        }
        result[parentId].push(this._rowToPayment(row));
      }

      return Promise.resolve(result);
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to get payments by parent ids: ${error.message}`,
          error
        )
      );
    }
  }

  insertPaymentMetadata(paymentId, metadata) {
    try {
      const stmt = this.db.prepare(`
                INSERT INTO payment_metadata (payment_id, parent_payment_id, lnurl_pay_info, lnurl_withdraw_info, lnurl_description, conversion_info, conversion_status)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(payment_id) DO UPDATE SET
                    parent_payment_id = COALESCE(excluded.parent_payment_id, parent_payment_id),
                    lnurl_pay_info = COALESCE(excluded.lnurl_pay_info, lnurl_pay_info),
                    lnurl_withdraw_info = COALESCE(excluded.lnurl_withdraw_info, lnurl_withdraw_info),
                    lnurl_description = COALESCE(excluded.lnurl_description, lnurl_description),
                    conversion_info = COALESCE(excluded.conversion_info, conversion_info),
                    conversion_status = COALESCE(excluded.conversion_status, conversion_status)
            `);

      stmt.run(
        paymentId,
        metadata.parentPaymentId,
        metadata.lnurlPayInfo ? toJson(metadata.lnurlPayInfo) : null,
        metadata.lnurlWithdrawInfo
          ? toJson(metadata.lnurlWithdrawInfo)
          : null,
        metadata.lnurlDescription,
        metadata.conversionInfo
          ? toJson(metadata.conversionInfo)
          : null,
        metadata.conversionStatus ?? null
      );
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to set payment metadata for '${paymentId}': ${error.message}`,
          error
        )
      );
    }
  }

  // ===== Deposit Operations =====

  addDeposit(txid, vout, amountSats, isMature) {
    try {
      const stmt = this.db.prepare(`
                 INSERT INTO unclaimed_deposits (txid, vout, amount_sats, is_mature)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(txid, vout) DO UPDATE SET is_mature = excluded.is_mature, amount_sats = excluded.amount_sats
             `);

      stmt.run(txid, vout, amountSats, isMature ? 1 : 0);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to add deposit '${txid}:${vout}': ${error.message}`,
          error
        )
      );
    }
  }

  deleteDeposit(txid, vout) {
    try {
      const stmt = this.db.prepare(`
                DELETE FROM unclaimed_deposits WHERE txid = ? AND vout = ?
            `);

      stmt.run(txid, vout);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to delete deposit '${txid}:${vout}': ${error.message}`,
          error
        )
      );
    }
  }

  listDeposits() {
    try {
      const stmt = this.db.prepare(`
                SELECT txid, vout, amount_sats, is_mature, claim_error, refund_tx, refund_tx_id, instant_claim_status, refund_state, max_claim_fee
                FROM unclaimed_deposits
            `);

      const rows = stmt.all();
      return Promise.resolve(
        rows.map((row) => ({
          txid: row.txid,
          vout: row.vout,
          amountSats: row.amount_sats,
          isMature: Boolean(row.is_mature ?? 1),
          claimError: row.claim_error ? JSON.parse(row.claim_error) : null,
          refundTx: row.refund_tx,
          refundTxId: row.refund_tx_id,
          instantClaimStatus: row.instant_claim_status
            ? JSON.parse(row.instant_claim_status)
            : null,
          refundState: row.refund_state ? JSON.parse(row.refund_state) : null,
          maxClaimFee: row.max_claim_fee
            ? JSON.parse(row.max_claim_fee)
            : null,
        }))
      );
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to list deposits: ${error.message}`, error)
      );
    }
  }

  updateDeposit(txid, vout, payload) {
    try {
      if (payload.type === "claimError") {
        const stmt = this.db.prepare(`
          UPDATE unclaimed_deposits 
          SET claim_error = ?
          WHERE txid = ? AND vout = ?
        `);

        stmt.run(toJson(payload.error), txid, vout);
      } else if (payload.type === "refund") {
        const stmt = this.db.prepare(`
          UPDATE unclaimed_deposits
          SET refund_tx = ?, refund_tx_id = ?, refund_state = ?, claim_error = NULL
          WHERE txid = ? AND vout = ?
        `);

        stmt.run(
          payload.refundTx,
          payload.refundTxid,
          toJson(payload.state),
          txid,
          vout
        );
      } else if (payload.type === "instantClaim") {
        const stmt = this.db.prepare(`
          UPDATE unclaimed_deposits
          SET instant_claim_status = ?
          WHERE txid = ? AND vout = ?
        `);

        stmt.run(toJson(payload.status), txid, vout);
      } else if (payload.type === "refundBroadcastState") {
        const stmt = this.db.prepare(`
          UPDATE unclaimed_deposits
          SET refund_state = ?
          WHERE txid = ? AND vout = ? AND refund_tx_id = ?
        `);

        stmt.run(toJson(payload.state), txid, vout, payload.refundTxid);
      } else if (payload.type === "maxClaimFee") {
        const stmt = this.db.prepare(`
          UPDATE unclaimed_deposits
          SET max_claim_fee = ?
          WHERE txid = ? AND vout = ?
        `);

        stmt.run(
          payload.maxFee ? toJson(payload.maxFee) : null,
          txid,
          vout
        );
      } else {
        return Promise.reject(
          new StorageError(`Unknown payload type: ${payload.type}`)
        );
      }
      return Promise.resolve();
    } catch (error) {
      if (error instanceof StorageError) return Promise.reject(error);
      return Promise.reject(
        new StorageError(
          `Failed to update deposit '${txid}:${vout}': ${error.message}`,
          error
        )
      );
    }
  }

  listWatchedDepositAddresses() {
    try {
      const rows = this.db
        .prepare(
          `SELECT address, issued_at, seen FROM watched_deposit_addresses
             ORDER BY issued_at DESC`
        )
        .all();
      return Promise.resolve(
        rows.map((row) => ({
          address: row.address,
          issuedAt: row.issued_at,
          seen: Boolean(row.seen),
        }))
      );
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to list watched deposit addresses: ${error.message}`,
          error
        )
      );
    }
  }

  updateWatchedDepositAddress(address, payload) {
    try {
      if (payload.type === "watch") {
        this.db
          .prepare(
            `INSERT INTO watched_deposit_addresses (address, issued_at, seen)
               VALUES (?, ?, 0)
               ON CONFLICT(address) DO UPDATE SET issued_at = excluded.issued_at, seen = 0`
          )
          .run(address, payload.issuedAt);
      } else if (payload.type === "seen") {
        this.db
          .prepare(
            "UPDATE watched_deposit_addresses SET seen = 1 WHERE address = ?"
          )
          .run(address);
      } else if (payload.type === "unwatch") {
        this.db
          .prepare(
            `DELETE FROM watched_deposit_addresses
               WHERE address = ? AND issued_at = ?`
          )
          .run(address, payload.issuedAt);
      } else {
        return Promise.reject(
          new StorageError(`Unknown payload type: ${payload.type}`)
        );
      }
      return Promise.resolve();
    } catch (error) {
      if (error instanceof StorageError) return Promise.reject(error);
      return Promise.reject(
        new StorageError(
          `Failed to update watched deposit address '${address}': ${error.message}`,
          error
        )
      );
    }
  }

  listLeafRecoveries() {
    try {
      const rows = this.db
        .prepare(
          `SELECT l.leaf_id,
                  l.chain_checked_at,
                  o.txid AS output_txid,
                  o.vout AS output_vout,
                  o.amount_sats AS output_amount_sats,
                  o.script_pubkey AS output_script_pubkey,
                  ot.block_height AS output_block_height,
                  s.txid AS spend_txid,
                  st.block_height AS spend_block_height,
                  w.txid AS sweep_txid,
                  wt.block_height AS sweep_block_height,
                  r.txid AS recovery_txid,
                  r.transaction_hex AS recovery_transaction_hex,
                  r.output_amount_sats AS recovery_output_amount_sats
             FROM leaf_recoveries l
             LEFT JOIN watchtower_exit_outputs o ON o.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions ot ON ot.txid = o.txid
             LEFT JOIN watchtower_exit_spends s ON s.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions st ON st.txid = s.txid
             LEFT JOIN unilateral_exit_sweeps w ON w.leaf_id = l.leaf_id
             LEFT JOIN chain_transactions wt ON wt.txid = w.txid
             LEFT JOIN watchtower_exit_recoveries r ON r.leaf_id = l.leaf_id
             ORDER BY l.leaf_id, r.txid`
        )
        .all();
      return Promise.resolve(leafRecoveriesFromRows(rows));
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to list leaf recoveries: ${error.message}`, error)
      );
    }
  }

  updateLeafRecovery(update) {
    try {
      const leafId = update.leafId;
      const setChainTransaction = this.db.prepare(
        `INSERT INTO chain_transactions (txid, block_height) VALUES (?, ?)
           ON CONFLICT(txid) DO UPDATE SET block_height = excluded.block_height`
      );
      const transaction = this.db.transaction(() => {
        this.db
          .prepare(
            "INSERT INTO leaf_recoveries (leaf_id) VALUES (?) ON CONFLICT(leaf_id) DO NOTHING"
          )
          .run(leafId);
        if (update.chainCheckedAt != null) {
          this.db
            .prepare(
              `UPDATE leaf_recoveries
                 SET chain_checked_at = MAX(COALESCE(chain_checked_at, 0), ?)
                 WHERE leaf_id = ?`
            )
            .run(update.chainCheckedAt, leafId);
        }
        if (update.watchtowerExitOutput != null) {
          const output = update.watchtowerExitOutput;
          for (const table of [
            "watchtower_exit_recoveries",
            "watchtower_exit_spends",
          ]) {
            this.db
              .prepare(
                `DELETE FROM ${table} WHERE leaf_id = @leafId AND EXISTS (
                     SELECT 1 FROM watchtower_exit_outputs
                     WHERE leaf_id = @leafId AND (txid <> @txid OR vout <> @vout))`
              )
              .run({ leafId, txid: output.txid, vout: output.vout });
          }
          setChainTransaction.run(output.txid, output.blockHeight);
          this.db
            .prepare(
              `INSERT INTO watchtower_exit_outputs
                   (leaf_id, txid, vout, amount_sats, script_pubkey)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(leaf_id) DO UPDATE SET
                   txid = excluded.txid,
                   vout = excluded.vout,
                   amount_sats = excluded.amount_sats,
                   script_pubkey = excluded.script_pubkey`
            )
            .run(
              leafId,
              output.txid,
              output.vout,
              output.amountSats,
              output.scriptPubkey
            );
        }
        if (update.watchtowerExitRecovery != null) {
          const recovery = update.watchtowerExitRecovery;
          this.db
            .prepare(
              `INSERT INTO watchtower_exit_recoveries
                   (leaf_id, txid, transaction_hex, output_amount_sats)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(leaf_id, txid) DO NOTHING`
            )
            .run(
              leafId,
              recovery.txid,
              recovery.transactionHex,
              recovery.outputAmountSats
            );
        }
        for (const [table, chainTransaction] of [
          ["watchtower_exit_spends", update.watchtowerExitSpend],
          ["unilateral_exit_sweeps", update.unilateralExitSweep],
        ]) {
          if (chainTransaction == null) {
            continue;
          }
          setChainTransaction.run(
            chainTransaction.txid,
            chainTransaction.blockHeight
          );
          this.db
            .prepare(
              `INSERT INTO ${table} (leaf_id, txid) VALUES (?, ?)
                 ON CONFLICT(leaf_id) DO UPDATE SET txid = excluded.txid`
            )
            .run(leafId, chainTransaction.txid);
        }
      });

      transaction.immediate();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to update leaf recovery '${update.leafId}': ${error.message}`,
          error
        )
      );
    }
  }

  setLnurlMetadata(metadata) {
    try {
      const stmt = this.db.prepare(
        "INSERT OR REPLACE INTO lnurl_receive_metadata (payment_hash, nostr_zap_request, nostr_zap_receipt, sender_comment, lightning_address) VALUES (?, ?, ?, ?, ?)"
      );

      const transaction = this.db.transaction(() => {
        for (const item of metadata) {
          stmt.run(
            item.paymentHash,
            item.nostrZapRequest || null,
            item.nostrZapReceipt || null,
            item.senderComment || null,
            item.lightningAddress || null
          );
        }
      });

      transaction();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to add lnurl metadata: ${error.message}`,
          error
        )
      );
    }
  }

  // ===== Private Helper Methods =====

  _rowToPayment(row) {
    let details = null;
    if (row.lightning_invoice) {
      details = {
        type: "lightning",
        invoice: row.lightning_invoice,
        destinationPubkey: row.lightning_destination_pubkey,
        description: row.lightning_description,
        htlcDetails: row.lightning_htlc_status
          ? {
              paymentHash: row.lightning_payment_hash,
              preimage: row.lightning_preimage || null,
              expiryTime: row.lightning_htlc_expiry_time ?? 0,
              status: row.lightning_htlc_status,
            }
          : (() => { throw new StorageError(`htlc_status is required for Lightning payment ${row.id}`); })(),
      };

      if (row.lnurl_pay_info) {
        try {
          details.lnurlPayInfo = JSON.parse(row.lnurl_pay_info);
        } catch (e) {
          throw new StorageError(
            `Failed to parse lnurl_pay_info JSON for payment ${row.id}: ${e.message}`,
            e
          );
        }
      }

      if (row.lnurl_withdraw_info) {
        try {
          details.lnurlWithdrawInfo = JSON.parse(row.lnurl_withdraw_info);
        } catch (e) {
          throw new StorageError(
            `Failed to parse lnurl_withdraw_info JSON for payment ${row.id}: ${e.message}`,
            e
          );
        }
      }

      if (row.lnurl_payment_hash) {
        details.lnurlReceiveMetadata = {
          nostrZapRequest: row.lnurl_nostr_zap_request || null,
          nostrZapReceipt: row.lnurl_nostr_zap_receipt || null,
          senderComment: row.lnurl_sender_comment || null,
          lightningAddress: row.lnurl_lightning_address || null,
        };
      }

      if (row.conversion_info) {
        try {
          details.conversionInfo = JSON.parse(row.conversion_info);
        } catch (e) {
          throw new StorageError(
            `Failed to parse conversion_info JSON for payment ${row.id}: ${e.message}`,
            e
          );
        }
      }
    } else if (row.withdraw_tx_id) {
      // A withdrawal stored before the SDK kept these values has no details
      // until the next sync rewrites it.
      if (row.withdraw_vout != null && row.withdraw_destination_address != null) {
        details = {
          type: "withdraw",
          txId: row.withdraw_tx_id,
          vout: row.withdraw_vout,
          destinationAddress: row.withdraw_destination_address,
        };
      }
    } else if (row.deposit_tx_id) {
      details = {
        type: "deposit",
        txId: row.deposit_tx_id,
        vout: row.deposit_vout,
      };
    } else if (row.spark) {
      details = {
        type: "spark",
        invoiceDetails: row.spark_invoice_details
          ? JSON.parse(row.spark_invoice_details)
          : null,
        htlcDetails: row.spark_htlc_details
          ? JSON.parse(row.spark_htlc_details)
          : null,
        conversionInfo: row.conversion_info
          ? JSON.parse(row.conversion_info)
          : null,
      };
    } else if (row.token_metadata) {
      details = {
        type: "token",
        metadata: JSON.parse(row.token_metadata),
        txHash: row.token_tx_hash,
        txType: row.token_tx_type,
        invoiceDetails: row.token_invoice_details
          ? JSON.parse(row.token_invoice_details)
          : null,
        conversionInfo: row.conversion_info
          ? JSON.parse(row.conversion_info)
          : null,
      };
    }

    let method = null;
    if (row.method) {
      try {
        method = JSON.parse(row.method);
      } catch (e) {
        throw new StorageError(
          `Failed to parse payment method JSON for payment ${row.id}: ${e.message}`,
          e
        );
      }
    }

    return {
      id: row.id,
      paymentType: row.payment_type,
      status: row.status,
      amount: BigInt(row.amount),
      fees: BigInt(row.fees),
      timestamp: row.timestamp,
      method,
      details,
      conversionDetails: row.conversion_status
        ? { status: row.conversion_status, from: null, to: null }
        : null,
    };
  }

  // ===== Sync Operations =====

  syncAddOutgoingChange(record) {
    try {
      const transaction = this.db.transaction(() => {
        // This revision is a local queue id for pending rows, not a server revision.
        const revisionQuery = this.db.prepare(`
          SELECT CAST(COALESCE(MAX(revision), 0) + 1 AS TEXT) AS revision
          FROM sync_outgoing
        `);
        const revision = BigInt(revisionQuery.get().revision);

        // Insert the record
        const stmt = this.db.prepare(`
          INSERT INTO sync_outgoing (
            record_type, 
            data_id, 
            schema_version,
            commit_time,
            updated_fields_json, 
            revision
          ) VALUES (?, ?, ?, ?, ?, CAST(? AS INTEGER))
        `);

        stmt.run(
          record.id.type,
          record.id.dataId,
          record.schemaVersion,
          Math.floor(Date.now() / 1000),
          toJson(record.updatedFields),
          revision.toString()
        );

        return revision;
      });

      return Promise.resolve(transaction());
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to add outgoing change: ${error.message}`,
          error
        )
      );
    }
  }

  syncCompleteOutgoingSync(record, localRevision) {
    try {
      const transaction = this.db.transaction(() => {
        // Delete records that have been synced
        const deleteStmt = this.db.prepare(`
          DELETE FROM sync_outgoing
          WHERE record_type = ? AND data_id = ? AND revision = CAST(? AS INTEGER)
        `);

        deleteStmt.run(
          record.id.type,
          record.id.dataId,
          localRevision.toString()
        );

        // Update or insert the sync state
        const updateStateStmt = this.db.prepare(`
          INSERT OR REPLACE INTO sync_state (
            record_type, 
            data_id, 
            revision,
            schema_version,
            commit_time,
            data
          ) VALUES (?, ?, CAST(? AS INTEGER), ?, ?, ?)
        `);

        updateStateStmt.run(
          record.id.type,
          record.id.dataId,
          record.revision.toString(),
          record.schemaVersion,
          Math.floor(Date.now() / 1000),
          toJson(record.data)
        );

        const updateRevisionStmt = this.db.prepare(`
          UPDATE sync_revision SET revision = CAST(? AS INTEGER)
          WHERE revision + 1 = CAST(? AS INTEGER)
        `);
        updateRevisionStmt.run(
          record.revision.toString(),
          record.revision.toString()
        );
      });

      transaction();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to complete outgoing sync: ${error.message}`,
          error
        )
      );
    }
  }

  syncGetPendingOutgoingChanges(limit) {
    try {
      const stmt = this.db.prepare(`
        SELECT 
          o.record_type, 
          o.data_id, 
          o.schema_version,
          o.commit_time,
          o.updated_fields_json, 
          CAST(o.revision AS TEXT) as revision,
          e.schema_version as existing_schema_version,
          e.commit_time as existing_commit_time,
          e.data as existing_data,
          CAST(e.revision AS TEXT) as existing_revision
        FROM sync_outgoing o
        LEFT JOIN sync_state e ON 
          o.record_type = e.record_type AND 
          o.data_id = e.data_id
        ORDER BY o.revision ASC
        LIMIT ?
      `);

      const rows = stmt.all(limit);

      const changes = rows.map((row) => {
        const change = {
          id: {
            type: row.record_type,
            dataId: row.data_id,
          },
          schemaVersion: row.schema_version,
          updatedFields: JSON.parse(row.updated_fields_json),
          localRevision: BigInt(row.revision),
        };

        let parent = null;
        if (row.existing_data) {
          parent = {
            id: {
              type: row.record_type,
              dataId: row.data_id,
            },
            revision: BigInt(row.existing_revision),
            schemaVersion: row.existing_schema_version,
            data: JSON.parse(row.existing_data),
          };
        }

        return {
          change,
          parent,
        };
      });

      return Promise.resolve(changes);
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to get pending outgoing changes: ${error.message}`,
          error
        )
      );
    }
  }

  syncGetLastRevision() {
    try {
      const stmt = this.db.prepare(
        `SELECT CAST(revision AS TEXT) as revision FROM sync_revision`
      );
      const row = stmt.get();

      return Promise.resolve(row ? BigInt(row.revision) : BigInt(0));
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to get last revision: ${error.message}`, error)
      );
    }
  }

  syncInsertIncomingRecords(records) {
    try {
      if (!records || records.length === 0) {
        return Promise.resolve();
      }

      const transaction = this.db.transaction(() => {
        const stmt = this.db.prepare(`
          INSERT OR REPLACE INTO sync_incoming (
            record_type, 
            data_id,
            schema_version,
            commit_time,
            data,
            revision
          ) VALUES (?, ?, ?, ?, ?, CAST(? AS INTEGER))
        `);

        let highestRevision = BigInt(0);
        for (const record of records) {
          stmt.run(
            record.id.type,
            record.id.dataId,
            record.schemaVersion,
            Math.floor(Date.now() / 1000),
            toJson(record.data),
            record.revision.toString()
          );
          if (BigInt(record.revision) > highestRevision) {
            highestRevision = BigInt(record.revision);
          }
        }

        const updateRevisionStmt = this.db.prepare(`
          UPDATE sync_revision SET revision = MAX(revision, CAST(? AS INTEGER))
        `);
        updateRevisionStmt.run(highestRevision.toString());
      });

      transaction();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to insert incoming records: ${error.message}`,
          error
        )
      );
    }
  }

  syncDeleteIncomingRecord(record) {
    try {
      const stmt = this.db.prepare(`
        DELETE FROM sync_incoming
        WHERE record_type = ? 
        AND data_id = ?
        AND revision = CAST(? AS INTEGER)
      `);

      stmt.run(record.id.type, record.id.dataId, record.revision.toString());
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to delete incoming record: ${error.message}`,
          error
        )
      );
    }
  }

  syncGetIncomingRecords(limit) {
    try {
      const transaction = this.db.transaction(() => {
        // Get records and then delete them (following the SQLite pattern)
        const stmt = this.db.prepare(`
          SELECT  i.record_type
          ,       i.data_id
          ,       i.schema_version
          ,       i.data
          ,       CAST(i.revision AS TEXT) AS revision
          ,       e.schema_version AS existing_schema_version
          ,       e.commit_time AS existing_commit_time
          ,       e.data AS existing_data
          ,       CAST(e.revision AS TEXT) AS existing_revision
           FROM sync_incoming i
           LEFT JOIN sync_state e ON i.record_type = e.record_type AND i.data_id = e.data_id
           ORDER BY i.revision ASC
           LIMIT ?
        `);

        const rows = stmt.all(limit);

        // Join with parent records from sync_state
        const results = rows.map((row) => {
          // Create the record
          const newState = {
            id: {
              type: row.record_type,
              dataId: row.data_id,
            },
            revision: BigInt(row.revision),
            schemaVersion: row.schema_version,
            data: JSON.parse(row.data),
          };

          // Create parent if exists
          let oldState = null;
          if (row.existing_data) {
            oldState = {
              id: {
                type: row.record_type,
                dataId: row.data_id,
              },
              revision: BigInt(row.existing_revision),
              schemaVersion: row.existing_schema_version,
              data: JSON.parse(row.existing_data),
            };
          }

          return {
            newState,
            oldState,
          };
        });

        return results;
      });

      return Promise.resolve(transaction());
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to get incoming records: ${error.message}`,
          error
        )
      );
    }
  }

  syncGetLatestOutgoingChange() {
    try {
      // Get the latest outgoing change
      const stmt = this.db.prepare(`
        SELECT 
          o.record_type, 
          o.data_id, 
          o.schema_version,
          o.commit_time,
          o.updated_fields_json, 
          CAST(o.revision AS TEXT) AS revision,
          e.schema_version as existing_schema_version,
          e.commit_time as existing_commit_time,
          e.data as existing_data,
          CAST(e.revision AS TEXT) AS existing_revision
        FROM sync_outgoing o
        LEFT JOIN sync_state e ON 
          o.record_type = e.record_type AND 
          o.data_id = e.data_id
        ORDER BY o.revision DESC
        LIMIT 1
      `);

      const row = stmt.get();

      if (!row) {
        return Promise.resolve(null);
      }

      const change = {
        id: {
          type: row.record_type,
          dataId: row.data_id,
        },
        schemaVersion: row.schema_version,
        updatedFields: JSON.parse(row.updated_fields_json),
        localRevision: BigInt(row.revision),
      };

      let parent = null;
      if (row.existing_data) {
        parent = {
          id: {
            type: row.record_type,
            dataId: row.data_id,
          },
          revision: BigInt(row.existing_revision),
          schemaVersion: row.existing_schema_version,
          data: JSON.parse(row.existing_data),
        };
      }

      return Promise.resolve({
        change,
        parent,
      });
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to get latest outgoing change: ${error.message}`,
          error
        )
      );
    }
  }

  syncUpdateRecordFromIncoming(record) {
    try {
      const transaction = this.db.transaction(() => {
        const stmt = this.db.prepare(`
          INSERT OR REPLACE INTO sync_state (
            record_type,
            data_id,
            revision,
            schema_version,
            commit_time,
            data
          ) VALUES (?, ?, CAST(? AS INTEGER), ?, ?, ?)
        `);

        stmt.run(
          record.id.type,
          record.id.dataId,
          record.revision.toString(),
          record.schemaVersion,
          Math.floor(Date.now() / 1000),
          toJson(record.data)
        );

        // Update sync_revision to track the highest known revision
        const updateRevisionStmt = this.db.prepare(`
          UPDATE sync_revision SET revision = MAX(revision, CAST(? AS INTEGER))
        `);
        updateRevisionStmt.run(record.revision.toString());
      });

      transaction();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(
          `Failed to update record from incoming: ${error.message}`,
          error
        )
      );
    }
  }

  syncResetState() {
    try {
      const transaction = this.db.transaction(() => {
        // Runs first: it compares revisions that the next statements overwrite.
        this.db.exec(`
          DELETE FROM sync_incoming WHERE NOT EXISTS (
            SELECT 1 FROM sync_state s
            WHERE s.record_type = sync_incoming.record_type
              AND s.data_id = sync_incoming.data_id
              AND s.revision = sync_incoming.revision
          );
          UPDATE sync_incoming SET revision = 0;
          UPDATE sync_state SET revision = 0;
          UPDATE sync_revision SET revision = 0;
        `);
      });

      transaction();
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to reset sync state: ${error.message}`, error)
      );
    }
  }

  syncGetRecords(revision) {
    try {
      const stmt = this.db.prepare(`
        SELECT record_type, data_id, schema_version, data,
               CAST(revision AS TEXT) AS revision
        FROM sync_state
        WHERE revision = CAST(? AS INTEGER)
      `);

      return Promise.resolve(
        stmt.all(revision.toString()).map((row) => ({
          id: { type: row.record_type, dataId: row.data_id },
          revision: BigInt(row.revision),
          schemaVersion: row.schema_version,
          data: JSON.parse(row.data),
        }))
      );
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to get sync records: ${error.message}`, error)
      );
    }
  }

  // ===== Contact Operations =====

  listContacts(request) {
    try {
      const offset = request.offset !== null && request.offset !== undefined ? request.offset : 0;
      const limit = request.limit !== null && request.limit !== undefined ? request.limit : 4294967295;

      const stmt = this.db.prepare(`
        SELECT id, name, payment_identifier AS paymentIdentifier, created_at AS createdAt, updated_at AS updatedAt
        FROM contacts
        ORDER BY name ASC, id ASC
        LIMIT ? OFFSET ?
      `);
      const rows = stmt.all(limit, offset);

      return Promise.resolve(rows);
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to list contacts: ${error.message}`, error)
      );
    }
  }

  getContact(id) {
    try {
      const stmt = this.db.prepare(`
        SELECT id, name, payment_identifier AS paymentIdentifier, created_at AS createdAt, updated_at AS updatedAt
        FROM contacts
        WHERE id = ?
      `);
      const row = stmt.get(id);
      return Promise.resolve(row || null);
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to get contact: ${error.message}`, error)
      );
    }
  }

  insertContact(contact) {
    try {
      const stmt = this.db.prepare(`
        INSERT INTO contacts (id, name, payment_identifier, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?)
        ON CONFLICT(id) DO UPDATE SET
          name = excluded.name,
          payment_identifier = excluded.payment_identifier,
          updated_at = excluded.updated_at
      `);

      stmt.run(
        contact.id,
        contact.name,
        contact.paymentIdentifier,
        contact.createdAt,
        contact.updatedAt
      );

      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to insert contact: ${error.message}`, error)
      );
    }
  }

  deleteContact(id) {
    try {
      const stmt = this.db.prepare("DELETE FROM contacts WHERE id = ?");
      stmt.run(id);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to delete contact: ${error.message}`, error)
      );
    }
  }

  // ===== Cross-Chain Swap Operations =====

  setCrossChainSwap(swap) {
    try {
      const stmt = this.db.prepare(`
        INSERT INTO cross_chain_swaps (provider, id, is_terminal, updated_at, data, secrets)
        VALUES (?, ?, ?, ?, ?, ?)
        ON CONFLICT(provider, id) DO UPDATE SET
          is_terminal = excluded.is_terminal,
          updated_at = excluded.updated_at,
          data = excluded.data,
          secrets = excluded.secrets
      `);
      stmt.run(
        swap.provider,
        swap.id,
        swap.isTerminal ? 1 : 0,
        swap.updatedAt,
        swap.data,
        swap.secrets
      );
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to set cross-chain swap: ${error.message}`, error)
      );
    }
  }

  getCrossChainSwap(provider, id) {
    try {
      const stmt = this.db.prepare(
        `SELECT provider, id, is_terminal, updated_at, data, secrets
         FROM cross_chain_swaps WHERE provider = ? AND id = ?`
      );
      const row = stmt.get(provider, id);
      return Promise.resolve(row ? crossChainSwapFromRow(row) : null);
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to get cross-chain swap: ${error.message}`, error)
      );
    }
  }

  listActiveCrossChainSwaps(provider) {
    try {
      const stmt = this.db.prepare(
        `SELECT provider, id, is_terminal, updated_at, data, secrets
         FROM cross_chain_swaps WHERE provider = ? AND is_terminal = 0`
      );
      const rows = stmt.all(provider);
      return Promise.resolve(rows.map(crossChainSwapFromRow));
    } catch (error) {
      return Promise.reject(
        new StorageError(`Failed to list active cross-chain swaps: ${error.message}`, error)
      );
    }
  }
}

/// Maps a `cross_chain_swaps` row to a StoredCrossChainSwap, parsing `data` and
/// the is_terminal flag back into the camelCase shape the SDK expects.
function crossChainSwapFromRow(row) {
  return {
    provider: row.provider,
    id: row.id,
    isTerminal: row.is_terminal !== 0,
    updatedAt: Number(row.updated_at),
    data: row.data,
    secrets: row.secrets,
  };
}

/// A row holds a leaf recovery and one of its watchtower exit recoveries, so
/// a leaf recovery with several of them spans several rows.
function leafRecoveriesFromRows(rows) {
  const leafRecoveries = [];
  for (const row of rows) {
    let leafRecovery = leafRecoveries[leafRecoveries.length - 1];
    if (leafRecovery?.leafId !== row.leaf_id) {
      leafRecovery = {
        leafId: row.leaf_id,
        chainCheckedAt: row.chain_checked_at,
        watchtowerExitOutput:
          row.output_block_height != null
            ? {
                txid: row.output_txid,
                vout: row.output_vout,
                amountSats: row.output_amount_sats,
                scriptPubkey: row.output_script_pubkey,
                blockHeight: row.output_block_height,
              }
            : null,
        watchtowerExitRecoveries: [],
        watchtowerExitSpend:
          row.spend_block_height != null
            ? { txid: row.spend_txid, blockHeight: row.spend_block_height }
            : null,
        unilateralExitSweep:
          row.sweep_block_height != null
            ? { txid: row.sweep_txid, blockHeight: row.sweep_block_height }
            : null,
      };
      leafRecoveries.push(leafRecovery);
    }
    if (row.recovery_txid != null) {
      leafRecovery.watchtowerExitRecoveries.push({
        txid: row.recovery_txid,
        transactionHex: row.recovery_transaction_hex,
        outputAmountSats: row.recovery_output_amount_sats,
      });
    }
  }
  return leafRecoveries;
}

async function createDefaultStorage(dataDir, logger = null) {
  const path = require("path");
  const fs = require("fs").promises;

  // Create directory if it doesn't exist
  await fs.mkdir(dataDir, { recursive: true });

  const dbPath = path.join(dataDir, "storage.sql");
  const storage = new SqliteStorage(dbPath, logger);
  storage.initialize();
  return storage;
}

// CommonJS exports
module.exports = { SqliteStorage, createDefaultStorage, StorageError };
