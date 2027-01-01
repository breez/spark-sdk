/**
 * ES6 module for Web IndexedDB Storage Implementation
 * This provides an ES6 interface to IndexedDB storage for web browsers
 */

// JSON has no BigInt, so u128 amounts are stored as decimal strings, which the
// SDK reads back as BigInts.
function toJson(value) {
  return JSON.stringify(value, (_key, v) =>
    typeof v === "bigint" ? v.toString() : v
  );
}

class MigrationManager {
  constructor(db, StorageError, logger = null) {
    this.db = db;
    this.StorageError = StorageError;
    this.logger = logger;
    this.migrations = this._getMigrations();
  }

  /**
   * Handle IndexedDB upgrade event - called during database opening
   */
  handleUpgrade(event, oldVersion, newVersion) {
    const db = event.target.result;
    const transaction = event.target.transaction;

    this._log(
      "INFO",
      `Upgrading IndexedDB from version ${oldVersion} to ${newVersion}`
    );

    try {
      for (let i = oldVersion; i < newVersion; i++) {
        const migration = this.migrations[i];
        if (migration) {
          this._log("DEBUG", `Running migration ${i + 1}: ${migration.name}`);
          migration.upgrade(db, transaction);
        }
      }
      this._log("INFO", `Database migration completed successfully`);
    } catch (error) {
      this._log(
        "ERROR",
        `Migration failed at version ${oldVersion}: ${error.message}`
      );
      throw new this.StorageError(
        `Migration failed at version ${oldVersion}: ${error.message}`,
        error
      );
    }
  }

  _log(level, message) {
    this.logger?.log({ line: message, level });
  }

  /**
   * Define all database migrations for IndexedDB
   *
   * Each migration is an object with:
   * - name: Description of the migration
   * - upgrade: Function that takes (db, transaction) and creates/modifies object stores
   */
  _getMigrations() {
    return [
      {
        name: "Create initial object stores",
        upgrade: (db) => {
          // Settings store (key-value cache)
          if (!db.objectStoreNames.contains("settings")) {
            db.createObjectStore("settings", { keyPath: "key" });
          }

          // Payments store
          if (!db.objectStoreNames.contains("payments")) {
            const paymentStore = db.createObjectStore("payments", {
              keyPath: "id",
            });
            paymentStore.createIndex("timestamp", "timestamp", {
              unique: false,
            });
            paymentStore.createIndex("paymentType", "paymentType", {
              unique: false,
            });
            paymentStore.createIndex("status", "status", { unique: false });
          }

          // Payment metadata store
          if (!db.objectStoreNames.contains("payment_metadata")) {
            db.createObjectStore("payment_metadata", { keyPath: "paymentId" });
          }

          // Unclaimed deposits store
          if (!db.objectStoreNames.contains("unclaimed_deposits")) {
            const depositStore = db.createObjectStore("unclaimed_deposits", {
              keyPath: ["txid", "vout"],
            });
            depositStore.createIndex("txid", "txid", { unique: false });
          }
        },
      },
      {
        name: "Create invoice index",
        upgrade: (db, transaction) => {
          const paymentStore = transaction.objectStore("payments");
          if (!paymentStore.indexNames.contains("invoice")) {
            paymentStore.createIndex("invoice", "details.invoice", {
              unique: false,
            });
          }
        },
      },
      {
        name: "Convert amount and fees from Number to BigInt for u128 support",
        upgrade: (db, transaction) => {
          const store = transaction.objectStore("payments");
          const getAllRequest = store.getAll();

          getAllRequest.onsuccess = () => {
            const payments = getAllRequest.result;
            let updated = 0;

            payments.forEach((payment) => {
              // Convert amount and fees from Number to BigInt if they're numbers
              let needsUpdate = false;

              if (typeof payment.amount === "number") {
                payment.amount = BigInt(Math.round(payment.amount));
                needsUpdate = true;
              }

              if (typeof payment.fees === "number") {
                payment.fees = BigInt(Math.round(payment.fees));
                needsUpdate = true;
              }

              if (needsUpdate) {
                store.put(payment);
                updated++;
              }
            });

            this._log("INFO", `Migrated ${updated} payment records to BigInt format`);
          };
        },
      },
      {
        name: "Add sync tables",
        upgrade: (db, transaction) => {
          // sync_revision: tracks the last committed revision (from server-acknowledged
          // or server-received records). Does NOT include pending outgoing revisions.
          if (!db.objectStoreNames.contains("sync_revision")) {
            db.createObjectStore("sync_revision", {
              keyPath: "id",
            });
            transaction
              .objectStore("sync_revision")
              .add({ id: 1, revision: "0" });
          }

          if (!db.objectStoreNames.contains("sync_outgoing")) {
            db.createObjectStore("sync_outgoing", {
              keyPath: ["type", "dataId", "revision"],
            });
            transaction
              .objectStore("sync_outgoing")
              .createIndex("revision", "revision");
          }

          if (!db.objectStoreNames.contains("sync_incoming")) {
            db.createObjectStore("sync_incoming", {
              keyPath: ["type", "dataId", "revision"],
            });
            transaction
              .objectStore("sync_incoming")
              .createIndex("revision", "revision");
          }

          if (!db.objectStoreNames.contains("sync_state")) {
            db.createObjectStore("sync_state", { keyPath: ["type", "dataId"] });
          }
        },
      },
      {
        name: "Create lnurl_receive_metadata store",
        upgrade: (db) => {
          if (!db.objectStoreNames.contains("lnurl_receive_metadata")) {
            db.createObjectStore("lnurl_receive_metadata", {
              keyPath: "paymentHash",
            });
          }
        },
      },
      {
        // Delete all unclaimed deposits to clear old claim_error JSON format.
        // Deposits will be recovered on next sync.
        name: "Clear unclaimed deposits for claim_error format change",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("unclaimed_deposits")) {
            const store = transaction.objectStore("unclaimed_deposits");
            store.clear();
          }
        },
      },
      {
        name: "Clear sync tables for BreezSigner backward compatibility",
        upgrade: (db, transaction) => {
          // Clear all sync tables due to BreezSigner signature change.
          // This forces users to sync from scratch to the sync server.
          // Also delete the sync_initial_complete flag to force re-populating
          // all payment metadata for outgoing sync using the new key.

          // Clear sync tables (only if they exist)
          if (db.objectStoreNames.contains("sync_outgoing")) {
            const syncOutgoing = transaction.objectStore("sync_outgoing");
            syncOutgoing.clear();
          }

          if (db.objectStoreNames.contains("sync_incoming")) {
            const syncIncoming = transaction.objectStore("sync_incoming");
            syncIncoming.clear();
          }

          if (db.objectStoreNames.contains("sync_state")) {
            const syncState = transaction.objectStore("sync_state");
            syncState.clear();
          }

          // Reset revision to 0 (only if store exists)
          if (db.objectStoreNames.contains("sync_revision")) {
            const syncRevision = transaction.objectStore("sync_revision");
            syncRevision.clear();
            syncRevision.put({ id: 1, revision: "0" });
          }

          // Delete sync_initial_complete setting (only if store exists)
          if (db.objectStoreNames.contains("settings")) {
            const settings = transaction.objectStore("settings");
            settings.delete("sync_initial_complete");
          }
        }
      },
      {
        name: "Create parentPaymentId index for related payments lookup",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("payment_metadata")) {
            const metadataStore = transaction.objectStore("payment_metadata");
            if (!metadataStore.indexNames.contains("parentPaymentId")) {
              metadataStore.createIndex("parentPaymentId", "parentPaymentId", { unique: false });
            }
          }
        }
      },
      {
        name: "Add tx_type to token payments and trigger token re-sync",
        upgrade: (db, transaction) => {
          // Update all existing token payments to have a default txType
          if (db.objectStoreNames.contains("payments")) {
            const paymentStore = transaction.objectStore("payments");
            const getAllRequest = paymentStore.getAll();

            getAllRequest.onsuccess = () => {
              const payments = getAllRequest.result;

              payments.forEach((payment) => {
                // Parse details if it's a string
                let details = null;
                if (payment.details && typeof payment.details === "string") {
                  try {
                    details = JSON.parse(payment.details);
                  } catch (e) {
                    return; // Skip this payment if parsing fails
                  }
                } else {
                  details = payment.details;
                }

                // Add default txType to token payments
                if (details && details.type === "token" && !details.txType) {
                  details.txType = "transfer";
                  payment.details = toJson(details);
                  paymentStore.put(payment);
                }
              });
            };
          }

          // Reset sync cache to trigger token re-sync
          if (db.objectStoreNames.contains("settings")) {
            const settingsStore = transaction.objectStore("settings");
            const getRequest = settingsStore.get("sync_offset");

            getRequest.onsuccess = () => {
              const syncCache = getRequest.result;
              if (syncCache && syncCache.value) {
                try {
                  const syncInfo = JSON.parse(syncCache.value);
                  // Reset only the token sync position, keep the bitcoin offset
                  syncInfo.last_synced_final_token_payment_id = null;
                  settingsStore.put({
                    key: "sync_offset",
                    value: toJson(syncInfo),
                  });
                } catch (e) {
                  // If parsing fails, just continue
                }
              }
            };
          }
        },
      },
      {
        name: "Clear sync tables to force re-sync",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("sync_outgoing")) {
            transaction.objectStore("sync_outgoing").clear();
          }
          if (db.objectStoreNames.contains("sync_incoming")) {
            transaction.objectStore("sync_incoming").clear();
          }
          if (db.objectStoreNames.contains("sync_state")) {
            transaction.objectStore("sync_state").clear();
          }
          if (db.objectStoreNames.contains("sync_revision")) {
            const syncRevision = transaction.objectStore("sync_revision");
            syncRevision.clear();
            syncRevision.put({ id: 1, revision: "0" });
          }
          if (db.objectStoreNames.contains("settings")) {
            transaction.objectStore("settings").delete("sync_initial_complete");
          }
        },
      },
      {
        name: "Add preimage to lnurl_receive_metadata for LUD-21 and NIP-57",
        upgrade: (db, transaction) => {
          // IndexedDB doesn't need schema changes for new fields on existing stores.
          // Just clear the lnurl_metadata_updated_after setting to force re-sync.
          if (db.objectStoreNames.contains("settings")) {
            const settings = transaction.objectStore("settings");
            settings.delete("lnurl_metadata_updated_after");
          }
        }
      },
      {
        name: "Backfill htlc_details for existing Lightning payments",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("payments")) {
            const paymentStore = transaction.objectStore("payments");
            const getAllRequest = paymentStore.getAll();

            getAllRequest.onsuccess = () => {
              const payments = getAllRequest.result;
              payments.forEach((payment) => {
                let details;
                if (typeof payment.details === "string") {
                  try {
                    details = JSON.parse(payment.details);
                  } catch (e) {
                    return;
                  }
                } else {
                  details = payment.details;
                }

                if (details && details.type === "lightning" && !details.htlcDetails) {
                  let htlcStatus;
                  if (payment.status === "completed") {
                    htlcStatus = "preimageShared";
                  } else if (payment.status === "pending") {
                    htlcStatus = "waitingForPreimage";
                  } else {
                    htlcStatus = "returned";
                  }
                  details.htlcDetails = {
                    paymentHash: details.paymentHash,
                    preimage: details.preimage || null,
                    expiryTime: 0,
                    status: htlcStatus,
                  };
                  payment.details = toJson(details);
                  paymentStore.put(payment);
                }
              });
            };
          }

          // Reset sync offset to trigger resync
          if (db.objectStoreNames.contains("settings")) {
            const settingsStore = transaction.objectStore("settings");
            const getRequest = settingsStore.get("sync_offset");

            getRequest.onsuccess = () => {
              const syncCache = getRequest.result;
              if (syncCache && syncCache.value) {
                try {
                  const syncInfo = JSON.parse(syncCache.value);
                  syncInfo.offset = 0;
                  settingsStore.put({
                    key: "sync_offset",
                    value: toJson(syncInfo),
                  });
                } catch (e) {
                  // If parsing fails, just continue
                }
              }
            };
          }
        },
      },
      {
        name: "Create contacts store",
        upgrade: (db) => {
          if (!db.objectStoreNames.contains("contacts")) {
            const contactsStore = db.createObjectStore("contacts", { keyPath: "id" });
            contactsStore.createIndex("name_identifier", ["name", "paymentIdentifier"], { unique: false });
            contactsStore.createIndex("name", "name", { unique: false });
          }
        }
      },
      {
        name: "Clear cached lightning address for LnurlInfo schema change",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("settings")) {
            const settings = transaction.objectStore("settings");
            settings.delete("lightning_address");
          }
        }
      },
      {
        name: "Drop preimage from lnurl_receive_metadata records",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("lnurl_receive_metadata")) {
            const store = transaction.objectStore("lnurl_receive_metadata");
            const request = store.openCursor();
            request.onsuccess = (event) => {
              const cursor = event.target.result;
              if (cursor) {
                const record = cursor.value;
                if ("preimage" in record) {
                  delete record.preimage;
                  cursor.update(record);
                }
                cursor.continue();
              }
            };
          }
        }
      },
      {
        name: "Clear cached lightning address for CachedLightningAddress format change",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("settings")) {
            const settings = transaction.objectStore("settings");
            settings.delete("lightning_address");
          }
        }
      },
      {
        // Recovery migration for the missing "contacts" object store.
        //
        // The original "Create contacts store" migration above was INSERTED into
        // the middle of this array (at index 12) instead of being appended, in
        // SDK 0.11.0. That index was already occupied by the "Clear cached
        // lightning address for LnurlInfo schema change" migration, which had
        // shipped one release earlier in SDK 0.10.0 (dbVersion 13).
        //
        // Migration array indices map 1:1 to DB version transitions, so any
        // database that ran 0.10.0 reached version 13 and, on upgrading to
        // 0.11.0+ (dbVersion 14), ran only migrations[13] — permanently skipping
        // the newly-inserted migrations[12]. Those databases never got a
        // "contacts" object store, so every contact operation fails with
        // NotFoundError.
        //
        // This migration is correctly appended and idempotently (re)creates the
        // store, so affected databases recover on their next upgrade while
        // unaffected databases treat it as a no-op. Keep the original migration
        // in place; do not delete or reorder it.
        name: "Create contacts store (recovery for skipped migration)",
        upgrade: (db) => {
          if (!db.objectStoreNames.contains("contacts")) {
            const contactsStore = db.createObjectStore("contacts", { keyPath: "id" });
            contactsStore.createIndex("name_identifier", ["name", "paymentIdentifier"], { unique: false });
            contactsStore.createIndex("name", "name", { unique: false });
          }
        }
      },
      {
        // Add deposit_vout to distinguish deposits sharing a funding tx. The
        // new field is carried inside the JSON `details` blob. We can't safely
        // backfill vout on the existing blobs: we never stored the original SSP
        // output_index, and vout=0 is a valid output index, so defaulting would
        // silently mislabel. Instead we clear `details` on legacy deposit blobs
        // so the read path returns `details: None` (matches what the SQL
        // backends do by leaving the payments row but having no matching
        // payment_details_deposit row). Reset the bitcoin sync offset so the
        // resync re-fetches the SSP user_request and the upsert rewrites the
        // blob with the proper vout.
        name: "Clear legacy deposit details and reset sync offset for vout",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("payments")) {
            const paymentStore = transaction.objectStore("payments");
            const cursorRequest = paymentStore.openCursor();
            cursorRequest.onsuccess = (event) => {
              const cursor = event.target.result;
              if (!cursor) return;
              const payment = cursor.value;
              let details = null;
              if (payment.details && typeof payment.details === "string") {
                try {
                  details = JSON.parse(payment.details);
                } catch (e) {
                  details = null;
                }
              } else {
                details = payment.details;
              }
              if (details && details.type === "deposit") {
                payment.details = null;
                cursor.update(payment);
              }
              cursor.continue();
            };
          }
          if (db.objectStoreNames.contains("settings")) {
            const settingsStore = transaction.objectStore("settings");
            const getRequest = settingsStore.get("sync_offset");

            getRequest.onsuccess = () => {
              const syncCache = getRequest.result;
              if (syncCache && syncCache.value) {
                try {
                  const syncInfo = JSON.parse(syncCache.value);
                  syncInfo.offset = 0;
                  settingsStore.put({
                    key: "sync_offset",
                    value: toJson(syncInfo),
                  });
                } catch (e) {
                  // If parsing fails, just continue
                }
              }
            };
          }
        },
      },
      {
        name: "Backfill conversion_info type discriminator for serde tagged enum",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("payment_metadata")) {
            const store = transaction.objectStore("payment_metadata");
            const request = store.openCursor();
            request.onsuccess = (event) => {
              const cursor = event.target.result;
              if (cursor) {
                const record = cursor.value;
                if (record.conversionInfo) {
                  try {
                    const ci = typeof record.conversionInfo === "string"
                      ? JSON.parse(record.conversionInfo)
                      : record.conversionInfo;
                    if (!ci.type) {
                      ci.type = "amm";
                      record.conversionInfo = toJson(ci);
                      cursor.update(record);
                    }
                  } catch (e) {
                    // Skip unparseable records
                  }
                }
                cursor.continue();
              }
            };
          }
        },
      },
      {
        // listActiveCrossChainSwaps scans and filters.
        name: "Create cross_chain_swaps store",
        upgrade: (db) => {
          if (!db.objectStoreNames.contains("cross_chain_swaps")) {
            db.createObjectStore("cross_chain_swaps", {
              keyPath: ["provider", "id"],
            });
          }
        },
      },
      {
        // Only the Declined shape changed, and clearing it costs at most one extra
        // quote. Submitted entries are left alone: their shape is unchanged and
        // they are the only guard against re-claiming a UTXO whose earlier claim
        // is still settling.
        name: "Clear declined instant claim status after its shape changed",
        upgrade: (db, transaction) => {
          if (!db.objectStoreNames.contains("unclaimed_deposits")) return;
          const store = transaction.objectStore("unclaimed_deposits");
          const cursorRequest = store.openCursor();
          cursorRequest.onsuccess = (event) => {
            const cursor = event.target.result;
            if (!cursor) return;
            const deposit = cursor.value;
            if (
              deposit.instantClaimStatus &&
              String(deposit.instantClaimStatus).toLowerCase().includes("declined")
            ) {
              deposit.instantClaimStatus = null;
              cursor.update(deposit);
            }
            cursor.continue();
          };
        },
      },
      {
        // Deposit addresses polled on-chain for deposits still in the mempool.
        // Entries are removed once watching them can no longer lead to an early
        // claim, so the store holds only the live watch set.
        name: "Create watched_deposit_addresses store",
        upgrade: (db) => {
          if (!db.objectStoreNames.contains("watched_deposit_addresses")) {
            db.createObjectStore("watched_deposit_addresses", {
              keyPath: "address",
            });
          }
        },
      },
      {
        // Leaf recoveries. What the chain service reported about leaves with
        // funds to recover on-chain, and the recoveries the operators co-signed.
        // Every block height is in chain_transactions, keyed by txid.
        name: "Create leaf recovery stores",
        upgrade: (db) => {
          const keyPaths = {
            leaf_recoveries: "leafId",
            chain_transactions: "txid",
            watchtower_exit_outputs: "leafId",
            watchtower_exit_recoveries: ["leafId", "txid"],
            watchtower_exit_spends: "leafId",
            unilateral_exit_sweeps: "leafId",
          };
          for (const [name, keyPath] of Object.entries(keyPaths)) {
            if (!db.objectStoreNames.contains(name)) {
              db.createObjectStore(name, { keyPath });
            }
          }
        },
      },
      {
        // A withdrawal stored before the SDK kept its destination address and
        // output index loses its details, which the SDK cannot rebuild here.
        // With the sync offset at 0, the SDK re-fetches every transfer on its
        // next sync and rewrites past withdrawals with both values.
        name: "Clear legacy withdrawal details and reset sync offset",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("payments")) {
            const paymentStore = transaction.objectStore("payments");
            // The cursor opens from a callback, so it reads the payments after
            // the earlier steps of this upgrade have written theirs.
            paymentStore.count().onsuccess = () => {
              const cursorRequest = paymentStore.openCursor();
              cursorRequest.onsuccess = (event) => {
                const cursor = event.target.result;
                if (!cursor) return;
                const payment = cursor.value;
                let details = null;
                if (payment.details && typeof payment.details === "string") {
                  try {
                    details = JSON.parse(payment.details);
                  } catch (e) {
                    details = null;
                  }
                } else {
                  details = payment.details;
                }
                if (
                  details &&
                  details.type === "withdraw" &&
                  (details.vout == null || details.destinationAddress == null)
                ) {
                  payment.details = null;
                  cursor.update(payment);
                }
                cursor.continue();
              };
            };
          }
          if (!db.objectStoreNames.contains("settings")) {
            return;
          }
          const settingsStore = transaction.objectStore("settings");
          const getRequest = settingsStore.get("sync_offset");
          getRequest.onsuccess = () => {
            const syncCache = getRequest.result;
            if (!syncCache || !syncCache.value) {
              return;
            }
            try {
              const syncInfo = JSON.parse(syncCache.value);
              syncInfo.offset = 0;
              settingsStore.put({
                key: "sync_offset",
                value: toJson(syncInfo),
              });
            } catch (e) {
              // If parsing fails, just continue
            }
          };
        },
      },
      {
        name: "Force lnurl_receive_metadata re-sync for the lightning address",
        upgrade: (db, transaction) => {
          if (db.objectStoreNames.contains("settings")) {
            const settings = transaction.objectStore("settings");
            settings.delete("lnurl_metadata_updated_after");
          }
        },
      },
    ];
  }
}

class StorageError extends Error {
  constructor(message, cause = null) {
    super(message);
    this.name = "StorageError";
    this.cause = cause;

    // Maintain proper stack trace for where our error was thrown (only available on V8)
    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, StorageError);
    }
  }
}

class IndexedDBStorage {
  constructor(dbName = "BreezSDK", logger = null) {
    this.dbName = dbName;
    this.db = null;
    this.migrationManager = null;
    this.logger = logger;
    // IMPORTANT: the migrations array in MigrationManager is append-only. The
    // migration at array index N is the upgrade step from DB version N to N+1,
    // so existing databases depend on indices never shifting. Never insert,
    // reorder, or delete a migration — only append. dbVersion MUST equal the
    // number of migrations (enforced by the guard in initialize()).
    this.dbVersion = 25; // Current schema version (= migration count)
  }

  /**
   * Initialize the storage - must be called before using other methods
   */
  async initialize() {
    if (this.db) {
      return this;
    }

    if (typeof window === "undefined" || !window.indexedDB) {
      throw new StorageError("IndexedDB is not available in this environment");
    }

    // Guard: dbVersion must equal the migration count. If they drift apart, the
    // upgrade loop either skips the trailing migration(s) or requests a version
    // no migration fills in. Fail fast — this is a programming error.
    const migrationCount = new MigrationManager(null, StorageError).migrations.length;
    if (this.dbVersion !== migrationCount) {
      throw new StorageError(
        `dbVersion (${this.dbVersion}) must equal the migration count (${migrationCount}). ` +
        `Migrations are append-only: append a new migration and bump dbVersion to match.`
      );
    }

    return new Promise((resolve, reject) => {
      const request = indexedDB.open(this.dbName, this.dbVersion);

      request.onerror = () => {
        const error = new StorageError(
          `Failed to open IndexedDB: ${request.error?.message || "Unknown error"
          }`,
          request.error
        );
        reject(error);
      };

      request.onsuccess = () => {
        this.db = request.result;
        this.migrationManager = new MigrationManager(
          this.db,
          StorageError,
          this.logger
        );

        // Handle unexpected version changes
        this.db.onversionchange = () => {
          this.db.close();
          this.db = null;
        };

        resolve(this);
      };

      request.onupgradeneeded = (event) => {
        this.db = event.target.result;
        this.migrationManager = new MigrationManager(
          this.db,
          StorageError,
          this.logger
        );

        try {
          this.migrationManager.handleUpgrade(
            event,
            event.oldVersion,
            event.newVersion
          );
        } catch (error) {
          reject(error);
        }
      };
    });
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

  async getCachedItem(key) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("settings", "readonly");
      const store = transaction.objectStore("settings");
      const request = store.get(key);

      request.onsuccess = () => {
        const result = request.result;
        resolve(result ? result.value : null);
      };

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to get cached item '${key}': ${request.error?.message || "Unknown error"
            }`,
            request.error
          )
        );
      };
    });
  }

  async setCachedItem(key, value) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("settings", "readwrite");
      const store = transaction.objectStore("settings");
      const request = store.put({ key, value });

      request.onsuccess = () => resolve();

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to set cached item '${key}': ${request.error?.message || "Unknown error"
            }`,
            request.error
          )
        );
      };
    });
  }

  async deleteCachedItem(key) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("settings", "readwrite");
      const store = transaction.objectStore("settings");
      const request = store.delete(key);

      request.onsuccess = () => resolve();

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to delete cached item '${key}': ${request.error?.message || "Unknown error"
            }`,
            request.error
          )
        );
      };
    });
  }

  // ===== Payment Operations =====

  /**
   * Gets the set of payment IDs that are related payments (have a parentPaymentId).
   * Uses the parentPaymentId index for efficient lookup.
   * @param {IDBObjectStore} metadataStore - The payment_metadata object store
   * @returns {Promise<Set<string>>} Set of payment IDs that are related payments
   */
  _getRelatedPaymentIds(metadataStore) {
    return new Promise((resolve) => {
      const relatedPaymentIds = new Set();

      // Check if the parentPaymentId index exists (added in migration)
      if (!metadataStore.indexNames.contains("parentPaymentId")) {
        // Index doesn't exist yet, fall back to scanning all metadata
        const cursorRequest = metadataStore.openCursor();
        cursorRequest.onsuccess = (event) => {
          const cursor = event.target.result;
          if (cursor) {
            if (cursor.value.parentPaymentId) {
              relatedPaymentIds.add(cursor.value.paymentId);
            }
            cursor.continue();
          } else {
            resolve(relatedPaymentIds);
          }
        };
        cursorRequest.onerror = () => resolve(new Set());
        return;
      }

      // Use the parentPaymentId index to find all metadata entries with a parent
      const index = metadataStore.index("parentPaymentId");
      const cursorRequest = index.openCursor();

      cursorRequest.onsuccess = (event) => {
        const cursor = event.target.result;
        if (cursor) {
          // Only add if parentPaymentId is truthy (not null/undefined)
          if (cursor.value.parentPaymentId) {
            relatedPaymentIds.add(cursor.value.paymentId);
          }
          cursor.continue();
        } else {
          resolve(relatedPaymentIds);
        }
      };

      cursorRequest.onerror = () => {
        // If index lookup fails, return empty set and fall back to per-payment lookup
        resolve(new Set());
      };
    });
  }

  async listPayments(request) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    // Handle null values by using default values
    const actualOffset = request.offset !== null ? request.offset : 0;
    const actualLimit = request.limit !== null ? request.limit : 4294967295; // u32::MAX

    const transaction = this.db.transaction(
      ["payments", "payment_metadata", "lnurl_receive_metadata"],
      "readonly"
    );
    const paymentStore = transaction.objectStore("payments");
    const metadataStore = transaction.objectStore("payment_metadata");
    const lnurlReceiveMetadataStore = transaction.objectStore("lnurl_receive_metadata");

    // Build set of related payment IDs upfront for O(1) filtering. Nested
    // payments are listed only for unsettled conversion legs, which usually
    // sit under the payment they serve.
    const includesNested = (request.paymentDetailsFilter || []).some(
      (filter) => filter.conversionFilter === "ammUnsettled"
    );
    const relatedPaymentIds = includesNested
      ? new Set()
      : await this._getRelatedPaymentIds(metadataStore);

    return new Promise((resolve, reject) => {
      const payments = [];
      let count = 0;
      let skipped = 0;

      // The offset counts matching payments only, as SQL applies OFFSET after WHERE.
      const collect = (candidate) => {
        if (!this._matchesFilters(candidate, request)) {
          return;
        }
        if (skipped < actualOffset) {
          skipped++;
          return;
        }
        payments.push(candidate);
        count++;
      };

      // Determine sort order - "prev" for descending (default), "next" for ascending
      const cursorDirection = request.sortAscending ? "next" : "prev";

      // Use cursor to iterate through payments ordered by timestamp
      const cursorRequest = paymentStore
        .index("timestamp")
        .openCursor(null, cursorDirection);

      cursorRequest.onsuccess = (event) => {
        const cursor = event.target.result;

        if (!cursor || count >= actualLimit) {
          resolve(payments);
          return;
        }

        const payment = cursor.value;

        // Skip related payments (those with a parentPaymentId)
        if (relatedPaymentIds.has(payment.id)) {
          cursor.continue();
          return;
        }

        // Get metadata for this payment (now only for non-related payments)
        const metadataRequest = metadataStore.get(payment.id);
        metadataRequest.onsuccess = () => {
          const metadata = metadataRequest.result;

          const paymentWithMetadata = this._mergePaymentMetadata(
            payment,
            metadata
          );

          // Fetch lnurl receive metadata before filtering, so Lightning
          // filters can check lnurlReceiveMetadata fields
          this._fetchLnurlReceiveMetadata(
            paymentWithMetadata,
            lnurlReceiveMetadataStore
          )
            .then((mergedPayment) => {
              // Apply filters after lnurl metadata is populated
              collect(mergedPayment);
              cursor.continue();
            })
            .catch(() => {
              // Apply filters even if lnurl metadata fetch fails
              collect(paymentWithMetadata);
              cursor.continue();
            });
        };
        metadataRequest.onerror = () => {
          // Continue without metadata if it fails
          collect(payment);
          cursor.continue();
        };
      };

      cursorRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to list payments (request: ${toJson(request)}: ${cursorRequest.error?.message || "Unknown error"
            }`,
            cursorRequest.error
          )
        );
      };
    });
  }

  async applyPaymentUpdate(payment) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      let shouldEmit = false;
      let settled = false;
      const transaction = this.db.transaction("payments", "readwrite");
      const store = transaction.objectStore("payments");

      const rejectOnce = (message, error) => {
        if (settled) {
          return;
        }
        settled = true;
        reject(new StorageError(message, error));
      };

      transaction.oncomplete = () => {
        if (settled) {
          return;
        }
        settled = true;
        resolve(shouldEmit);
      };

      transaction.onerror = () => {
        rejectOnce(
          `Failed to apply payment update '${payment.id}': ${transaction.error?.message || "Unknown error"
          }`,
          transaction.error
        );
      };

      transaction.onabort = () => {
        rejectOnce(
          `Payment update transaction aborted for '${payment.id}': ${transaction.error?.message || "Unknown error"
          }`,
          transaction.error
        );
      };

      const getRequest = store.get(payment.id);

      getRequest.onsuccess = () => {
        const storedPayment = getRequest.result;
        const stored = storedPayment
          ? this._normalizePaymentStatus(storedPayment.status)
          : null;
        const next = this._normalizePaymentStatus(payment.status);

        let shouldPersist;
        if (stored == null) {
          shouldPersist = true;
          shouldEmit = true;
        } else if (stored === next) {
          this._log(
            "DEBUG",
            `Skipping redundant payment event: id=${payment.id} status=${next}`
          );
          shouldPersist = true;
          shouldEmit = false;
        } else if (this._isFinalPaymentStatus(stored)) {
          this._log(
            "WARN",
            `Skipping payment update (would replace terminal status): id=${payment.id} stored=${stored} new=${next}`
          );
          shouldPersist = false;
          shouldEmit = false;
        } else {
          shouldPersist = true;
          shouldEmit = true;
        }

        if (!shouldPersist) {
          return;
        }

        const putRequest = store.put(this._paymentToStore(payment));
        putRequest.onerror = () => {
          rejectOnce(
            `Failed to persist payment update '${payment.id}': ${putRequest.error?.message || "Unknown error"
            }`,
            putRequest.error
          );
        };
      };

      getRequest.onerror = () => {
        rejectOnce(
          `Failed to read payment '${payment.id}' before update: ${getRequest.error?.message || "Unknown error"
          }`,
          getRequest.error
        );
      };
    });
  }

  async getPaymentById(id) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["payments", "payment_metadata", "lnurl_receive_metadata"],
        "readonly"
      );
      const paymentStore = transaction.objectStore("payments");
      const metadataStore = transaction.objectStore("payment_metadata");
      const lnurlReceiveMetadataStore = transaction.objectStore(
        "lnurl_receive_metadata"
      );

      const paymentRequest = paymentStore.get(id);

      paymentRequest.onsuccess = () => {
        const payment = paymentRequest.result;
        if (!payment) {
          reject(new StorageError(`Payment with id '${id}' not found`));
          return;
        }

        // Get metadata for this payment
        const metadataRequest = metadataStore.get(id);
        metadataRequest.onsuccess = () => {
          const metadata = metadataRequest.result;
          const paymentWithMetadata = this._mergePaymentMetadata(
            payment,
            metadata
          );

          // Fetch lnurl receive metadata if it's a lightning payment
          this._fetchLnurlReceiveMetadata(
            paymentWithMetadata,
            lnurlReceiveMetadataStore
          )
            .then(resolve)
            .catch(() => {
              // Continue without lnurl receive metadata if fetch fails
              resolve(paymentWithMetadata);
            });
        };
        metadataRequest.onerror = () => {
          // Return payment without metadata if metadata fetch fails
          resolve(payment);
        };
      };

      paymentRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to get payment by id '${id}': ${paymentRequest.error?.message || "Unknown error"
            }`,
            paymentRequest.error
          )
        );
      };
    });
  }

  async getPaymentByInvoice(invoice) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["payments", "payment_metadata", "lnurl_receive_metadata"],
        "readonly"
      );
      const paymentStore = transaction.objectStore("payments");
      const invoiceIndex = paymentStore.index("invoice");
      const metadataStore = transaction.objectStore("payment_metadata");
      const lnurlReceiveMetadataStore = transaction.objectStore(
        "lnurl_receive_metadata"
      );

      const paymentRequest = invoiceIndex.get(invoice);

      paymentRequest.onsuccess = () => {
        const payment = paymentRequest.result;
        if (!payment) {
          resolve(null);
          return;
        }

        // Get metadata for this payment
        const metadataRequest = metadataStore.get(payment.id);
        metadataRequest.onsuccess = () => {
          const metadata = metadataRequest.result;
          const paymentWithMetadata = this._mergePaymentMetadata(
            payment,
            metadata
          );

          // Fetch lnurl receive metadata if it's a lightning payment
          this._fetchLnurlReceiveMetadata(
            paymentWithMetadata,
            lnurlReceiveMetadataStore
          )
            .then(resolve)
            .catch(() => {
              // Continue without lnurl receive metadata if fetch fails
              resolve(paymentWithMetadata);
            });
        };
        metadataRequest.onerror = () => {
          // Return payment without metadata if metadata fetch fails
          resolve(payment);
        };
      };

      paymentRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to get payment by invoice '${invoice}': ${paymentRequest.error?.message || "Unknown error"
            }`,
            paymentRequest.error
          )
        );
      };
    });
  }

  /**
   * Checks if any related payments exist (payments with a parentPaymentId).
   * Uses the parentPaymentId index for efficient lookup.
   * @param {IDBObjectStore} metadataStore - The payment_metadata object store
   * @returns {Promise<boolean>} True if any related payments exist
   */
  _hasRelatedPayments(metadataStore) {
    return new Promise((resolve) => {
      // Check if the parentPaymentId index exists (added in migration)
      if (!metadataStore.indexNames.contains("parentPaymentId")) {
        // Index doesn't exist yet, fall back to scanning all metadata
        const cursorRequest = metadataStore.openCursor();
        cursorRequest.onsuccess = (event) => {
          const cursor = event.target.result;
          if (cursor) {
            if (cursor.value.parentPaymentId) {
              resolve(true);
              return;
            }
            cursor.continue();
          } else {
            resolve(false);
          }
        };
        cursorRequest.onerror = () => resolve(true); // Assume there might be related payments on error
        return;
      }

      const index = metadataStore.index("parentPaymentId");
      const cursorRequest = index.openCursor();

      cursorRequest.onsuccess = (event) => {
        const cursor = event.target.result;
        if (cursor && cursor.value.parentPaymentId) {
          // Found at least one related payment
          resolve(true);
        } else if (cursor) {
          // Entry with null parentPaymentId, continue searching
          cursor.continue();
        } else {
          // No more entries
          resolve(false);
        }
      };

      cursorRequest.onerror = () => {
        // If index lookup fails, assume there might be related payments
        resolve(true);
      };
    });
  }

  /**
   * Gets payments that have any of the specified parent payment IDs.
   * @param {string[]} parentPaymentIds - Array of parent payment IDs
   * @returns {Promise<Object>} Map of parentPaymentId -> array of Payment objects
   */
  async getPaymentsByParentIds(parentPaymentIds) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    if (!parentPaymentIds || parentPaymentIds.length === 0) {
      return {};
    }

    const transaction = this.db.transaction(
      ["payments", "payment_metadata", "lnurl_receive_metadata"],
      "readonly"
    );
    const metadataStore = transaction.objectStore("payment_metadata");

    // Early exit if no related payments exist
    const hasRelated = await this._hasRelatedPayments(metadataStore);
    if (!hasRelated) {
      return {};
    }

    const parentIdSet = new Set(parentPaymentIds);
    const paymentStore = transaction.objectStore("payments");
    const lnurlReceiveMetadataStore = transaction.objectStore("lnurl_receive_metadata");

    return new Promise((resolve, reject) => {
      const result = {};
      const fetchedMetadata = [];

      // Query all metadata records and filter by parentPaymentId
      const cursorRequest = metadataStore.openCursor();

      cursorRequest.onsuccess = (event) => {
        const cursor = event.target.result;
        if (!cursor) {
          // All metadata processed, now fetch payment details
          if (fetchedMetadata.length === 0) {
            resolve(result);
            return;
          }

          let processed = 0;
          for (const metadata of fetchedMetadata) {
            const parentId = metadata.parentPaymentId;
            const paymentRequest = paymentStore.get(metadata.paymentId);
            paymentRequest.onsuccess = () => {
              const payment = paymentRequest.result;
              if (payment) {
                const paymentWithMetadata = this._mergePaymentMetadata(payment, metadata);

                if (!result[parentId]) {
                  result[parentId] = [];
                }

                // Fetch lnurl receive metadata if applicable
                this._fetchLnurlReceiveMetadata(paymentWithMetadata, lnurlReceiveMetadataStore)
                  .then((mergedPayment) => {
                    result[parentId].push(mergedPayment);
                  })
                  .catch(() => {
                    result[parentId].push(paymentWithMetadata);
                  })
                  .finally(() => {
                    processed++;
                    if (processed === fetchedMetadata.length) {
                      // Sort each parent's children by timestamp
                      for (const parentId of Object.keys(result)) {
                        result[parentId].sort((a, b) => a.timestamp - b.timestamp);
                      }
                      resolve(result);
                    }
                  });
              } else {
                processed++;
                if (processed === fetchedMetadata.length) {
                  resolve(result);
                }
              }
            };
            paymentRequest.onerror = () => {
              processed++;
              if (processed === fetchedMetadata.length) {
                resolve(result);
              }
            };
          }
          return;
        }

        const metadata = cursor.value;
        if (metadata.parentPaymentId && parentIdSet.has(metadata.parentPaymentId)) {
          fetchedMetadata.push(metadata);
        }
        cursor.continue();
      };

      cursorRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to get payments by parent ids: ${cursorRequest.error?.message || "Unknown error"
            }`,
            cursorRequest.error
          )
        );
      };
    });
  }

  async insertPaymentMetadata(paymentId, metadata) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("payment_metadata", "readwrite");
      const store = transaction.objectStore("payment_metadata");

      // First get existing record to merge with
      const getRequest = store.get(paymentId);
      getRequest.onsuccess = () => {
        const existing = getRequest.result || {};

        // Use COALESCE-like behavior: new value if non-null, otherwise keep existing
        const metadataToStore = {
          paymentId,
          parentPaymentId: metadata.parentPaymentId ?? existing.parentPaymentId ?? null,
          lnurlPayInfo: metadata.lnurlPayInfo
            ? toJson(metadata.lnurlPayInfo)
            : existing.lnurlPayInfo ?? null,
          lnurlWithdrawInfo: metadata.lnurlWithdrawInfo
            ? toJson(metadata.lnurlWithdrawInfo)
            : existing.lnurlWithdrawInfo ?? null,
          lnurlDescription: metadata.lnurlDescription ?? existing.lnurlDescription ?? null,
          conversionInfo: metadata.conversionInfo
            ? toJson(metadata.conversionInfo)
            : existing.conversionInfo ?? null,
          conversionStatus: metadata.conversionStatus ?? existing.conversionStatus ?? null,
        };

        const putRequest = store.put(metadataToStore);
        putRequest.onsuccess = () => resolve();
        putRequest.onerror = () => {
          reject(
            new StorageError(
              `Failed to set payment metadata for '${paymentId}': ${putRequest.error?.message || "Unknown error"
              }`,
              putRequest.error
            )
          );
        };
      };
      getRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to get existing payment metadata for '${paymentId}': ${getRequest.error?.message || "Unknown error"
            }`,
            getRequest.error
          )
        );
      };
    });
  }

  // ===== Deposit Operations =====

  async addDeposit(txid, vout, amountSats, isMature) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "unclaimed_deposits",
        "readwrite"
      );
      const store = transaction.objectStore("unclaimed_deposits");

      // Get existing deposit first to preserve fields on upsert
      const getRequest = store.get([txid, vout]);

      getRequest.onsuccess = () => {
        const existing = getRequest.result;
        const depositToStore = {
          txid,
          vout,
          amountSats,
          isMature: isMature ?? true,
          claimError: existing?.claimError ?? null,
          refundTx: existing?.refundTx ?? null,
          refundTxId: existing?.refundTxId ?? null,
          instantClaimStatus: existing?.instantClaimStatus ?? null,
          refundState: existing?.refundState ?? null,
          maxClaimFee: existing?.maxClaimFee ?? null,
        };

        const putRequest = store.put(depositToStore);
        putRequest.onsuccess = () => resolve();
        putRequest.onerror = () => {
          reject(
            new StorageError(
              `Failed to add deposit '${txid}:${vout}': ${putRequest.error?.message || "Unknown error"
              }`,
              putRequest.error
            )
          );
        };
      };

      getRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to add deposit '${txid}:${vout}': ${getRequest.error?.message || "Unknown error"
            }`,
            getRequest.error
          )
        );
      };
    });
  }

  async deleteDeposit(txid, vout) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "unclaimed_deposits",
        "readwrite"
      );
      const store = transaction.objectStore("unclaimed_deposits");
      const request = store.delete([txid, vout]);

      request.onsuccess = () => resolve();
      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to delete deposit '${txid}:${vout}': ${request.error?.message || "Unknown error"
            }`,
            request.error
          )
        );
      };
    });
  }

  async listDeposits() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("unclaimed_deposits", "readonly");
      const store = transaction.objectStore("unclaimed_deposits");
      const request = store.getAll();

      request.onsuccess = () => {
        const deposits = request.result.map((row) => ({
          txid: row.txid,
          vout: row.vout,
          amountSats: row.amountSats,
          isMature: row.isMature ?? true,
          claimError: row.claimError ? JSON.parse(row.claimError) : null,
          refundTx: row.refundTx,
          refundTxId: row.refundTxId,
          instantClaimStatus: row.instantClaimStatus
            ? JSON.parse(row.instantClaimStatus)
            : null,
          refundState: row.refundState ? JSON.parse(row.refundState) : null,
          maxClaimFee: row.maxClaimFee ? JSON.parse(row.maxClaimFee) : null,
        }));
        resolve(deposits);
      };

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to list deposits: ${request.error?.message || "Unknown error"
            }`,
            request.error
          )
        );
      };
    });
  }

  async updateDeposit(txid, vout, payload) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "unclaimed_deposits",
        "readwrite"
      );
      const store = transaction.objectStore("unclaimed_deposits");

      // First get the existing deposit
      const getRequest = store.get([txid, vout]);

      getRequest.onsuccess = () => {
        const existingDeposit = getRequest.result;
        if (!existingDeposit) {
          // Deposit doesn't exist, just resolve (matches SQLite behavior)
          resolve();
          return;
        }

        const updatedDeposit = { ...existingDeposit };

        if (payload.type === "claimError") {
          updatedDeposit.claimError = toJson(payload.error);
        } else if (payload.type === "refund") {
          updatedDeposit.refundTx = payload.refundTx;
          updatedDeposit.refundTxId = payload.refundTxid;
          updatedDeposit.refundState = toJson(payload.state);
          updatedDeposit.claimError = null;
        } else if (payload.type === "instantClaim") {
          updatedDeposit.instantClaimStatus = toJson(payload.status);
        } else if (payload.type === "refundBroadcastState") {
          // Only while this is still the stored refund.
          if (existingDeposit.refundTxId === payload.refundTxid) {
            updatedDeposit.refundState = toJson(payload.state);
          }
        } else if (payload.type === "maxClaimFee") {
          updatedDeposit.maxClaimFee = payload.maxFee
            ? toJson(payload.maxFee)
            : null;
        } else {
          reject(new StorageError(`Unknown payload type: ${payload.type}`));
          return;
        }

        const putRequest = store.put(updatedDeposit);
        putRequest.onsuccess = () => resolve();
        putRequest.onerror = () => {
          reject(
            new StorageError(
              `Failed to update deposit '${txid}:${vout}': ${putRequest.error?.message || "Unknown error"
              }`,
              putRequest.error
            )
          );
        };
      };

      getRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to get deposit '${txid}:${vout}' for update: ${getRequest.error?.message || "Unknown error"
            }`,
            getRequest.error
          )
        );
      };
    });
  }

  async listWatchedDepositAddresses() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "watched_deposit_addresses",
        "readonly"
      );
      const store = transaction.objectStore("watched_deposit_addresses");
      const request = store.getAll();

      request.onsuccess = () => {
        const watched = (request.result || []).map((entry) => ({
          address: entry.address,
          issuedAt: entry.issuedAt,
          seen: Boolean(entry.seen),
        }));
        // The store is keyed by address, so ordering is applied here rather
        // than by an index.
        watched.sort((a, b) => Number(b.issuedAt) - Number(a.issuedAt));
        resolve(watched);
      };
      request.onerror = () =>
        reject(
          new StorageError(
            `Failed to list watched deposit addresses: ${request.error}`
          )
        );
    });
  }

  async updateWatchedDepositAddress(address, payload) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "watched_deposit_addresses",
        "readwrite"
      );
      const store = transaction.objectStore("watched_deposit_addresses");

      if (payload.type === "watch") {
        const request = store.put({
          address,
          issuedAt: payload.issuedAt,
          seen: false,
        });
        request.onsuccess = () => resolve();
        request.onerror = () =>
          reject(
            new StorageError(
              `Failed to watch deposit address '${address}': ${request.error}`
            )
          );
        return;
      }

      if (payload.type === "unwatch") {
        // Conditional on issuedAt, so an address handed out again since the
        // caller read it is not retired by a decision taken before that. The
        // get and the delete share one readwrite transaction, so nothing can
        // interleave between them.
        const getRequest = store.get(address);
        getRequest.onsuccess = () => {
          const existing = getRequest.result;
          const stale =
            !existing || String(existing.issuedAt) !== String(payload.issuedAt);
          if (stale) {
            resolve();
            return;
          }
          const request = store.delete(address);
          request.onsuccess = () => resolve();
          request.onerror = () =>
            reject(
              new StorageError(
                `Failed to unwatch deposit address '${address}': ${request.error}`
              )
            );
        };
        getRequest.onerror = () =>
          reject(
            new StorageError(
              `Failed to read watched deposit address '${address}': ${getRequest.error}`
            )
          );
        return;
      }

      if (payload.type === "seen") {
        const getRequest = store.get(address);
        getRequest.onsuccess = () => {
          const existing = getRequest.result;
          if (!existing) {
            // Not watched, so there is nothing to mark (matches the SQL stores,
            // whose UPDATE affects no rows).
            resolve();
            return;
          }
          const request = store.put({ ...existing, seen: true });
          request.onsuccess = () => resolve();
          request.onerror = () =>
            reject(
              new StorageError(
                `Failed to mark deposit address '${address}' seen: ${request.error}`
              )
            );
        };
        getRequest.onerror = () =>
          reject(
            new StorageError(
              `Failed to read watched deposit address '${address}': ${getRequest.error}`
            )
          );
        return;
      }

      reject(new StorageError(`Unknown payload type: ${payload.type}`));
    });
  }

  async listLeafRecoveries() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const storeNames = [
        "leaf_recoveries",
        "chain_transactions",
        "watchtower_exit_outputs",
        "watchtower_exit_recoveries",
        "watchtower_exit_spends",
        "unilateral_exit_sweeps",
      ];
      const transaction = this.db.transaction(storeNames, "readonly");
      const entries = {};
      // getAll returns the entries of a store in key order: the leaf recoveries by
      // leaf id, and the recoveries of a leaf by txid.
      for (const name of storeNames) {
        const request = transaction.objectStore(name).getAll();
        request.onsuccess = () => {
          entries[name] = request.result;
        };
      }

      transaction.oncomplete = () => {
        const blockHeights = new Map(
          entries.chain_transactions.map((entry) => [
            entry.txid,
            entry.blockHeight,
          ])
        );
        const chainTransaction = (entry) =>
          entry && blockHeights.has(entry.txid)
            ? { txid: entry.txid, blockHeight: blockHeights.get(entry.txid) }
            : null;
        const byLeafId = (name) =>
          new Map(entries[name].map((entry) => [entry.leafId, entry]));
        const outputs = byLeafId("watchtower_exit_outputs");
        const spends = byLeafId("watchtower_exit_spends");
        const sweeps = byLeafId("unilateral_exit_sweeps");
        const recoveries = new Map();
        for (const entry of entries.watchtower_exit_recoveries) {
          if (!recoveries.has(entry.leafId)) {
            recoveries.set(entry.leafId, []);
          }
          recoveries.get(entry.leafId).push({
            txid: entry.txid,
            transactionHex: entry.transactionHex,
            outputAmountSats: entry.outputAmountSats,
          });
        }

        resolve(
          entries.leaf_recoveries.map(({ leafId, chainCheckedAt }) => {
            const output = outputs.get(leafId);
            return {
              leafId,
              chainCheckedAt,
              watchtowerExitOutput:
                output && blockHeights.has(output.txid)
                  ? {
                      txid: output.txid,
                      vout: output.vout,
                      amountSats: output.amountSats,
                      scriptPubkey: output.scriptPubkey,
                      blockHeight: blockHeights.get(output.txid),
                    }
                  : null,
              watchtowerExitRecoveries: recoveries.get(leafId) ?? [],
              watchtowerExitSpend: chainTransaction(spends.get(leafId)),
              unilateralExitSweep: chainTransaction(sweeps.get(leafId)),
            };
          })
        );
      };
      transaction.onabort = () =>
        reject(
          new StorageError(
            `Failed to list leaf recoveries: ${transaction.error?.message || "Unknown error"}`,
            transaction.error
          )
        );
    });
  }

  async updateLeafRecovery(update) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const {
        leafId,
        chainCheckedAt,
        watchtowerExitOutput: output,
        watchtowerExitRecovery: recovery,
        watchtowerExitSpend: spend,
        unilateralExitSweep: sweep,
      } = update;
      const storeNames = ["leaf_recoveries"];
      if (output != null) {
        storeNames.push("watchtower_exit_outputs");
      }
      if (output != null || recovery != null) {
        storeNames.push("watchtower_exit_recoveries");
      }
      if (output != null || spend != null) {
        storeNames.push("watchtower_exit_spends");
      }
      if (sweep != null) {
        storeNames.push("unilateral_exit_sweeps");
      }
      if (output != null || spend != null || sweep != null) {
        storeNames.push("chain_transactions");
      }
      const transaction = this.db.transaction(storeNames, "readwrite");
      const store = (name) => transaction.objectStore(name);

      transaction.oncomplete = () => resolve();
      transaction.onabort = () =>
        reject(
          new StorageError(
            `Failed to update leaf recovery '${leafId}': ${transaction.error?.message || "Unknown error"}`,
            transaction.error
          )
        );

      const leafRecoveryRequest = store("leaf_recoveries").get(leafId);
      leafRecoveryRequest.onsuccess = () => {
        const stored = leafRecoveryRequest.result?.chainCheckedAt ?? null;
        const later =
          chainCheckedAt != null && (stored == null || chainCheckedAt > stored)
            ? chainCheckedAt
            : stored;
        store("leaf_recoveries").put({ leafId, chainCheckedAt: later });
      };

      const setChainTransaction = ({ txid, blockHeight }) =>
        store("chain_transactions").put({ txid, blockHeight });

      const storeRecoverySpendSweep = () => {
        if (recovery != null) {
          const recoveries = store("watchtower_exit_recoveries");
          const keyRequest = recoveries.getKey([leafId, recovery.txid]);
          keyRequest.onsuccess = () => {
            if (keyRequest.result === undefined) {
              recoveries.put({
                leafId,
                txid: recovery.txid,
                transactionHex: recovery.transactionHex,
                outputAmountSats: recovery.outputAmountSats,
              });
            }
          };
        }
        if (spend != null) {
          setChainTransaction(spend);
          store("watchtower_exit_spends").put({ leafId, txid: spend.txid });
        }
        if (sweep != null) {
          setChainTransaction(sweep);
          store("unilateral_exit_sweeps").put({ leafId, txid: sweep.txid });
        }
      };

      if (output == null) {
        storeRecoverySpendSweep();
        return;
      }

      const outputs = store("watchtower_exit_outputs");
      const outputRequest = outputs.get(leafId);
      outputRequest.onsuccess = () => {
        const stored = outputRequest.result;
        if (
          stored &&
          (stored.txid !== output.txid || stored.vout !== output.vout)
        ) {
          // IndexedDB orders an array after every string, so the range holds
          // every recovery of the leaf.
          store("watchtower_exit_recoveries").delete(
            IDBKeyRange.bound([leafId], [leafId, []])
          );
          store("watchtower_exit_spends").delete(leafId);
        }
        setChainTransaction(output);
        outputs.put({
          leafId,
          txid: output.txid,
          vout: output.vout,
          amountSats: output.amountSats,
          scriptPubkey: output.scriptPubkey,
        });
        // The browser runs a transaction's requests in the order this method
        // makes them, so it stores the recovery and the spend of this update
        // after it has deleted those of the output replaced.
        storeRecoverySpendSweep();
      };
    });
  }

  async setLnurlMetadata(metadata) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        "lnurl_receive_metadata",
        "readwrite"
      );
      const store = transaction.objectStore("lnurl_receive_metadata");

      let completed = 0;
      const total = metadata.length;

      if (total === 0) {
        resolve();
        return;
      }

      for (const item of metadata) {
        const request = store.put({
          paymentHash: item.paymentHash,
          nostrZapRequest: item.nostrZapRequest || null,
          nostrZapReceipt: item.nostrZapReceipt || null,
          senderComment: item.senderComment || null,
          lightningAddress: item.lightningAddress || null,
        });

        request.onsuccess = () => {
          completed++;
          if (completed === total) {
            resolve();
          }
        };

        request.onerror = () => {
          reject(
            new StorageError(
              `Failed to add lnurl metadata for payment hash '${item.paymentHash
              }': ${request.error?.message || "Unknown error"}`,
              request.error
            )
          );
        };
      }
    });
  }

  async syncAddOutgoingChange(record) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(["sync_outgoing"], "readwrite");

      // This revision is a local queue id for pending rows, not a server revision.
      const outgoingStore = transaction.objectStore("sync_outgoing");
      const getAllOutgoingRequest = outgoingStore.getAll();

      getAllOutgoingRequest.onsuccess = () => {
        const records = getAllOutgoingRequest.result;
        let maxOutgoingRevision = BigInt(0);
        for (const storeRecord of records) {
          const rev = BigInt(
            storeRecord.record.localRevision ?? storeRecord.record.revision
          );
          if (rev > maxOutgoingRevision) {
            maxOutgoingRevision = rev;
          }
        }
        const nextRevision = maxOutgoingRevision + BigInt(1);

        const storeRecord = {
          type: record.id.type,
          dataId: record.id.dataId,
          revision: Number(nextRevision),
          record: {
            ...record,
            localRevision: nextRevision,
          },
        };

        const addRequest = outgoingStore.add(storeRecord);

        addRequest.onsuccess = () => {
          transaction.oncomplete = () => {
            resolve(nextRevision);
          };
        };

        addRequest.onerror = (event) => {
          reject(
            new StorageError(
              `Failed to add outgoing change: ${event.target.error.message}`
            )
          );
        };
      };

      getAllOutgoingRequest.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get outgoing records: ${event.target.error.message}`
          )
        );
      };

      transaction.onerror = (event) => {
        reject(
          new StorageError(`Transaction failed: ${event.target.error.message}`)
        );
      };
    });
  }

  async syncCompleteOutgoingSync(record, localRevision) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_outgoing", "sync_state", "sync_revision"],
        "readwrite"
      );
      const outgoingStore = transaction.objectStore("sync_outgoing");
      const stateStore = transaction.objectStore("sync_state");
      const revisionStore = transaction.objectStore("sync_revision");

      const deleteRequest = outgoingStore.delete([
        record.id.type,
        record.id.dataId,
        Number(localRevision),
      ]);

      deleteRequest.onsuccess = () => {
        const stateRecord = {
          type: record.id.type,
          dataId: record.id.dataId,
          record: record,
        };
        stateStore.put(stateRecord);

        const getRevisionRequest = revisionStore.get(1);
        getRevisionRequest.onsuccess = () => {
          const current = getRevisionRequest.result || { id: 1, revision: "0" };
          const currentRevision = BigInt(current.revision);
          const recordRevision = BigInt(record.revision);
          if (recordRevision === currentRevision + BigInt(1)) {
            revisionStore.put({ id: 1, revision: recordRevision.toString() });
          }
          resolve();
        };
        getRevisionRequest.onerror = (event) => {
          reject(
            new StorageError(
              `Failed to update sync revision: ${event.target.error.message}`
            )
          );
        };
      };

      deleteRequest.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to complete outgoing sync: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncGetPendingOutgoingChanges(limit) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_outgoing", "sync_state"],
        "readonly"
      );
      const outgoingStore = transaction.objectStore("sync_outgoing");
      const stateStore = transaction.objectStore("sync_state");

      // Get pending outgoing changes (all records in this store are pending)
      // Use revision index to order by revision ascending
      const revisionIndex = outgoingStore.index("revision");
      const request = revisionIndex.openCursor(null, "next");
      const changes = [];
      let count = 0;

      request.onsuccess = (event) => {
        const cursor = event.target.result;
        if (cursor && count < limit) {
          const storeRecord = cursor.value;
          const change = {
            ...storeRecord.record,
            localRevision:
              storeRecord.record.localRevision ?? storeRecord.record.revision,
          };

          // Look up parent record if it exists
          const stateRequest = stateStore.get([
            storeRecord.type,
            storeRecord.dataId,
          ]);
          stateRequest.onsuccess = () => {
            const stateRecord = stateRequest.result;
            const parent = stateRecord ? stateRecord.record : null;

            changes.push({
              change: change,
              parent: parent,
            });

            count++;
            cursor.continue();
          };

          stateRequest.onerror = () => {
            changes.push({
              change: change,
              parent: null,
            });

            count++;
            cursor.continue();
          };
        } else {
          resolve(changes);
        }
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get pending outgoing changes: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncGetLastRevision() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("sync_revision", "readonly");
      const store = transaction.objectStore("sync_revision");
      const request = store.get(1);

      request.onsuccess = () => {
        const result = request.result || { id: 1, revision: "0" };
        resolve(BigInt(result.revision));
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get last revision: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncInsertIncomingRecords(records) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_incoming", "sync_revision"],
        "readwrite"
      );
      const store = transaction.objectStore("sync_incoming");
      const revisionStore = transaction.objectStore("sync_revision");

      // Add each record to the incoming store
      let highestRevision = BigInt(0);
      for (const record of records) {
        const storeRecord = {
          type: record.id.type,
          dataId: record.id.dataId,
          revision: Number(record.revision),
          record: record,
        };

        store.put(storeRecord);
        if (BigInt(record.revision) > highestRevision) {
          highestRevision = BigInt(record.revision);
        }
      }

      const getRevisionRequest = revisionStore.get(1);
      getRevisionRequest.onsuccess = () => {
        const current = getRevisionRequest.result || { id: 1, revision: "0" };
        if (highestRevision > BigInt(current.revision)) {
          revisionStore.put({ id: 1, revision: highestRevision.toString() });
        }
      };

      transaction.oncomplete = () => resolve();
      transaction.onabort = () => {
        reject(
          new StorageError(
            `Failed to insert incoming records: ${
              transaction.error?.message || "Unknown error"
            }`
          )
        );
      };
    });
  }

  async syncDeleteIncomingRecord(record) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(["sync_incoming"], "readwrite");
      const store = transaction.objectStore("sync_incoming");

      const key = [record.id.type, record.id.dataId, Number(record.revision)];
      const request = store.delete(key);

      request.onsuccess = () => {
        resolve();
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to delete incoming record: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncGetIncomingRecords(limit) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_incoming", "sync_state"],
        "readonly"
      );
      const incomingStore = transaction.objectStore("sync_incoming");
      const stateStore = transaction.objectStore("sync_state");

      // Get records up to the limit, ordered by revision
      const revisionIndex = incomingStore.index("revision");
      const request = revisionIndex.openCursor(null, "next");
      const records = [];
      let count = 0;

      request.onsuccess = (event) => {
        const cursor = event.target.result;
        if (cursor && count < limit) {
          const storeRecord = cursor.value;
          const newState = storeRecord.record;

          // Look for parent record
          const stateRequest = stateStore.get([
            storeRecord.type,
            storeRecord.dataId,
          ]);

          stateRequest.onsuccess = () => {
            const stateRecord = stateRequest.result;
            const oldState = stateRecord ? stateRecord.record : null;

            records.push({
              newState: newState,
              oldState: oldState,
            });

            count++;
            cursor.continue();
          };

          stateRequest.onerror = () => {
            records.push({
              newState: newState,
              oldState: null,
            });

            count++;
            cursor.continue();
          };
        } else {
          resolve(records);
        }
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get incoming records: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncGetLatestOutgoingChange() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_outgoing", "sync_state"],
        "readonly"
      );
      const outgoingStore = transaction.objectStore("sync_outgoing");
      const stateStore = transaction.objectStore("sync_state");

      // Get the highest revision record
      const index = outgoingStore.index("revision");
      const request = index.openCursor(null, "prev");

      request.onsuccess = (event) => {
        const cursor = event.target.result;
        if (cursor) {
          const storeRecord = cursor.value;
          const change = {
            ...storeRecord.record,
            localRevision:
              storeRecord.record.localRevision ?? storeRecord.record.revision,
          };

          // Get the parent record
          const stateRequest = stateStore.get([
            storeRecord.type,
            storeRecord.dataId,
          ]);

          stateRequest.onsuccess = () => {
            const stateRecord = stateRequest.result;
            const parent = stateRecord ? stateRecord.record : null;

            resolve({
              change: change,
              parent: parent,
            });
          };

          stateRequest.onerror = () => {
            resolve({
              change: change,
              parent: null,
            });
          };
        } else {
          // No records found
          resolve(null);
        }
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get latest outgoing change: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncUpdateRecordFromIncoming(record) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(["sync_state", "sync_revision"], "readwrite");
      const stateStore = transaction.objectStore("sync_state");
      const revisionStore = transaction.objectStore("sync_revision");

      const storeRecord = {
        type: record.id.type,
        dataId: record.id.dataId,
        record: record,
      };

      const request = stateStore.put(storeRecord);

      request.onsuccess = () => {
        // Update sync_revision to track the highest known revision
        const getRevisionRequest = revisionStore.get(1);
        getRevisionRequest.onsuccess = () => {
          const current = getRevisionRequest.result || { id: 1, revision: "0" };
          const currentRevision = BigInt(current.revision);
          const incomingRevision = BigInt(record.revision);
          if (incomingRevision > currentRevision) {
            revisionStore.put({ id: 1, revision: incomingRevision.toString() });
          }
          resolve();
        };
        getRevisionRequest.onerror = (event) => {
          reject(
            new StorageError(
              `Failed to update sync revision: ${event.target.error.message}`
            )
          );
        };
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to update record from incoming: ${event.target.error.message}`
          )
        );
      };
    });
  }

  async syncResetState() {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction(
        ["sync_incoming", "sync_state", "sync_revision"],
        "readwrite"
      );
      const incomingStore = transaction.objectStore("sync_incoming");
      const stateStore = transaction.objectStore("sync_state");
      const revisionStore = transaction.objectStore("sync_revision");

      const stateRequest = stateStore.getAll();
      stateRequest.onsuccess = () => {
        const states = stateRequest.result;
        const stateRevisions = new Map(
          states.map((state) => [
            JSON.stringify([state.type, state.dataId]),
            BigInt(state.record.revision),
          ])
        );

        const incomingRequest = incomingStore.getAll();
        incomingRequest.onsuccess = () => {
          // The revision is part of the key, so kept rows are added again
          incomingStore.clear();
          for (const row of incomingRequest.result) {
            const key = JSON.stringify([row.type, row.dataId]);
            if (stateRevisions.get(key) === BigInt(row.record.revision)) {
              incomingStore.put({
                ...row,
                revision: 0,
                record: { ...row.record, revision: BigInt(0) },
              });
            }
          }

          for (const state of states) {
            stateStore.put({
              ...state,
              record: { ...state.record, revision: BigInt(0) },
            });
          }
          revisionStore.put({ id: 1, revision: "0" });
        };
      };

      transaction.oncomplete = () => resolve();
      transaction.onabort = () => {
        reject(
          new StorageError(
            `Failed to reset sync state: ${
              transaction.error?.message || "Unknown error"
            }`
          )
        );
      };
    });
  }

  async syncGetRecords(revision) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("sync_state", "readonly");
      const request = transaction.objectStore("sync_state").getAll();

      request.onsuccess = () => {
        resolve(
          request.result
            .map((state) => state.record)
            .filter((record) => BigInt(record.revision) === BigInt(revision))
        );
      };

      request.onerror = (event) => {
        reject(
          new StorageError(
            `Failed to get sync records: ${event.target.error.message}`
          )
        );
      };
    });
  }

  // ===== Contact Operations =====

  async listContacts(request) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    const actualOffset = request.offset !== null && request.offset !== undefined ? request.offset : 0;
    const actualLimit = request.limit !== null && request.limit !== undefined ? request.limit : 4294967295;

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("contacts", "readonly");
      const store = transaction.objectStore("contacts");
      const nameIndex = store.index("name");

      const contacts = [];
      let count = 0;
      let skipped = 0;

      const cursorRequest = nameIndex.openCursor();

      cursorRequest.onsuccess = (event) => {
        const cursor = event.target.result;

        if (!cursor || count >= actualLimit) {
          resolve(contacts);
          return;
        }

        if (skipped < actualOffset) {
          skipped++;
          cursor.continue();
          return;
        }

        contacts.push(cursor.value);
        count++;
        cursor.continue();
      };

      cursorRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to list contacts: ${cursorRequest.error?.message || "Unknown error"}`,
            cursorRequest.error
          )
        );
      };
    });
  }

  async getContact(id) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("contacts", "readonly");
      const store = transaction.objectStore("contacts");
      const request = store.get(id);

      request.onsuccess = () => {
        resolve(request.result || null);
      };

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to get contact '${id}': ${request.error?.message || "Unknown error"}`,
            request.error
          )
        );
      };
    });
  }

  async insertContact(contact) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("contacts", "readwrite");
      const store = transaction.objectStore("contacts");

      // Preserve created_at from existing record on update
      const getRequest = store.get(contact.id);
      getRequest.onsuccess = () => {
        const existingById = getRequest.result;
        const toStore = existingById
          ? { ...contact, createdAt: existingById.createdAt }
          : contact;

        const putRequest = store.put(toStore);
        putRequest.onsuccess = () => resolve();
        putRequest.onerror = () => {
          reject(
            new StorageError(
              `Inserting contact failed: ${putRequest.error?.name || "Unknown error"} - ${putRequest.error?.message || ""}`,
              putRequest.error
            )
          );
        };
      };
      getRequest.onerror = () => {
        reject(
          new StorageError(
            `Failed to check existing contact: ${getRequest.error?.message || "Unknown error"}`,
            getRequest.error
          )
        );
      };
    });
  }

  async deleteContact(id) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("contacts", "readwrite");
      const store = transaction.objectStore("contacts");
      const request = store.delete(id);

      request.onsuccess = () => resolve();

      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to delete contact '${id}': ${request.error?.message || "Unknown error"}`,
            request.error
          )
        );
      };
    });
  }

  // ===== Cross-Chain Swap Operations =====

  async setCrossChainSwap(swap) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("cross_chain_swaps", "readwrite");
      const store = transaction.objectStore("cross_chain_swaps");
      // IndexedDB stores nested objects natively, so `data` is kept as-is.
      const request = store.put(swap);
      request.onsuccess = () => resolve();
      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to set cross-chain swap '${swap.provider}:${swap.id}': ${request.error?.message || "Unknown error"}`,
            request.error
          )
        );
      };
    });
  }

  async getCrossChainSwap(provider, id) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("cross_chain_swaps", "readonly");
      const store = transaction.objectStore("cross_chain_swaps");
      const request = store.get([provider, id]);
      request.onsuccess = () => resolve(request.result || null);
      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to get cross-chain swap '${provider}:${id}': ${request.error?.message || "Unknown error"}`,
            request.error
          )
        );
      };
    });
  }

  async listActiveCrossChainSwaps(provider) {
    if (!this.db) {
      throw new StorageError("Database not initialized");
    }

    return new Promise((resolve, reject) => {
      const transaction = this.db.transaction("cross_chain_swaps", "readonly");
      const store = transaction.objectStore("cross_chain_swaps");
      const request = store.getAll();
      request.onsuccess = () => {
        const all = request.result || [];
        resolve(
          all.filter((swap) => swap.provider === provider && !swap.isTerminal)
        );
      };
      request.onerror = () => {
        reject(
          new StorageError(
            `Failed to list active cross-chain swaps for '${provider}': ${request.error?.message || "Unknown error"}`,
            request.error
          )
        );
      };
    });
  }

  // ===== Private Helper Methods =====

  _paymentToStore(payment) {
    // Ensure details and method are serialized properly
    return {
      ...payment,
      details: payment.details ? toJson(payment.details) : null,
      method: payment.method ? toJson(payment.method) : null,
    };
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


  _matchesFilters(payment, request) {
    // Filter by payment type
    if (request.typeFilter && request.typeFilter.length > 0) {
      if (!request.typeFilter.includes(payment.paymentType)) {
        return false;
      }
    }

    // Filter by status
    if (request.statusFilter && request.statusFilter.length > 0) {
      if (!request.statusFilter.includes(payment.status)) {
        return false;
      }
    }

    if (
      request.conversionStatusFilter &&
      request.conversionStatusFilter.length > 0
    ) {
      if (
        !request.conversionStatusFilter.includes(
          payment.conversionDetails?.status
        )
      ) {
        return false;
      }
    }

    // Filter by timestamp range
    if (request.fromTimestamp !== null && request.fromTimestamp !== undefined) {
      if (payment.timestamp < request.fromTimestamp) {
        return false;
      }
    }

    if (request.toTimestamp !== null && request.toTimestamp !== undefined) {
      if (payment.timestamp >= request.toTimestamp) {
        return false;
      }
    }

    // Filter by payment details
    if (
      request.paymentDetailsFilter &&
      request.paymentDetailsFilter.length > 0
    ) {
      let details = null;

      // Parse details if it's a string (stored in IndexedDB)
      if (payment.details && typeof payment.details === "string") {
        try {
          details = JSON.parse(payment.details);
        } catch (e) {
          // If parsing fails, treat as no details
          details = null;
        }
      } else {
        details = payment.details;
      }

      if (!details) {
        return false;
      }

      // Filter by payment details. If any filter matches, we include the payment
      let paymentDetailsFilterMatches = false;
      for (const paymentDetailsFilter of request.paymentDetailsFilter) {
        // Base type check: the payment's details type must match the filter type
        if (details.type !== paymentDetailsFilter.type) {
          continue;
        }
        // Filter by HTLC status (Spark or Lightning)
        if (
          (paymentDetailsFilter.type === "spark" ||
            paymentDetailsFilter.type === "lightning") &&
          paymentDetailsFilter.htlcStatus != null &&
          paymentDetailsFilter.htlcStatus.length > 0
        ) {
          if (
            details.type !== paymentDetailsFilter.type ||
            !details.htlcDetails ||
            !paymentDetailsFilter.htlcStatus.includes(
              details.htlcDetails.status
            )
          ) {
            continue;
          }
        }
        // Filter by conversion type + status
        if (
          (paymentDetailsFilter.type === "spark" ||
            paymentDetailsFilter.type === "token" ||
            paymentDetailsFilter.type === "lightning") &&
          paymentDetailsFilter.conversionFilter != null
        ) {
          if (
            details.type !== paymentDetailsFilter.type ||
            !details.conversionInfo
          ) {
            continue;
          }

          const ci = details.conversionInfo;
          if (paymentDetailsFilter.conversionFilter === "ammRefundNeeded") {
            if (ci.type !== "amm" || ci.status !== "refundNeeded") {
              continue;
            }
          } else if (paymentDetailsFilter.conversionFilter === "orchestraPending") {
            if (ci.type !== "orchestra" || ["completed", "failed", "refunded"].includes(ci.status)) {
              continue;
            }
          } else if (paymentDetailsFilter.conversionFilter === "ammUnsettled") {
            if (ci.type !== "amm" || !["pending", "refundNeeded"].includes(ci.status)) {
              continue;
            }
          }
        }
        // Filter by token transaction hash
        if (
          paymentDetailsFilter.type === "token" &&
          paymentDetailsFilter.txHash != null
        ) {
          if (
            details.type !== "token" ||
            details.txHash !== paymentDetailsFilter.txHash
          ) {
            continue;
          }
        }
        // Filter by token transaction type
        if (
          paymentDetailsFilter.type === "token" &&
          paymentDetailsFilter.txType != null
        ) {
          if (
            details.type !== "token" ||
            details.txType !== paymentDetailsFilter.txType
          ) {
            continue;
          }
        }


        paymentDetailsFilterMatches = true;
        break;
      }

      if (!paymentDetailsFilterMatches) {
        return false;
      }
    }

    // Filter by payment details/method
    if (request.assetFilter) {
      const assetFilter = request.assetFilter;
      let details = null;

      // Parse details if it's a string (stored in IndexedDB)
      if (payment.details && typeof payment.details === "string") {
        try {
          details = JSON.parse(payment.details);
        } catch (e) {
          // If parsing fails, treat as no details
          details = null;
        }
      } else {
        details = payment.details;
      }

      if (!details) {
        return false;
      }

      if (assetFilter.type === "bitcoin" && details.type === "token") {
        return false;
      }

      if (assetFilter.type === "token") {
        if (details.type !== "token") {
          return false;
        }

        // Check token identifier if specified
        if (assetFilter.tokenIdentifier) {
          if (
            !details.metadata ||
            details.metadata.identifier !== assetFilter.tokenIdentifier
          ) {
            return false;
          }
        }
      }
    }

    return true;
  }

  _mergePaymentMetadata(payment, metadata) {
    let details = null;
    if (payment.details) {
      try {
        details = JSON.parse(payment.details);
      } catch (e) {
        throw new StorageError(
          `Failed to parse payment details JSON for payment ${payment.id}: ${e.message}`,
          e
        );
      }
    }

    let method = null;
    if (payment.method) {
      try {
        method = JSON.parse(payment.method);
      } catch (e) {
        throw new StorageError(
          `Failed to parse payment method JSON for payment ${payment.id}: ${e.message}`,
          e
        );
      }
    }

    if (details && details.type === "lightning" && !details.htlcDetails) {
      throw new StorageError(
        `htlc_details is required for Lightning payment ${payment.id}`
      );
    }

    if (metadata && details) {
      if (details.type == "lightning") {
        if (metadata.lnurlDescription && !details.description) {
          details.description = metadata.lnurlDescription;
        }
        // If lnurlPayInfo exists, parse and add to details
        if (metadata.lnurlPayInfo) {
          try {
            details.lnurlPayInfo = JSON.parse(metadata.lnurlPayInfo);
          } catch (e) {
            throw new StorageError(
              `Failed to parse lnurlPayInfo JSON for payment ${payment.id}: ${e.message}`,
              e
            );
          }
        }
        // If lnurlWithdrawInfo exists, parse and add to details
        if (metadata.lnurlWithdrawInfo) {
          try {
            details.lnurlWithdrawInfo = JSON.parse(metadata.lnurlWithdrawInfo);
          } catch (e) {
            throw new StorageError(
              `Failed to parse lnurlWithdrawInfo JSON for payment ${payment.id}: ${e.message}`,
              e
            );
          }
        }
      }

      // conversionInfo is surfaced on Lightning (Boltz hold-invoice pay),
      // Spark, and Token details — every variant that can carry a conversion.
      if (
        (details.type == "lightning" ||
          details.type == "spark" ||
          details.type == "token") &&
        metadata.conversionInfo
      ) {
        try {
          details.conversionInfo = JSON.parse(metadata.conversionInfo);
        } catch (e) {
          throw new StorageError(
            `Failed to parse conversionInfo JSON for payment ${payment.id}: ${e.message}`,
            e
          );
        }
      }
    }

    return {
      id: payment.id,
      paymentType: payment.paymentType,
      status: payment.status,
      amount: payment.amount,
      fees: payment.fees,
      timestamp: payment.timestamp,
      method,
      details,
      conversionDetails: metadata?.conversionStatus
        ? { status: metadata.conversionStatus, from: null, to: null }
        : null,
    };
  }

  _fetchLnurlReceiveMetadata(payment, lnurlReceiveMetadataStore) {
    // Only fetch for lightning payments with a payment hash
    if (
      !payment.details ||
      payment.details.type !== "lightning" ||
      !payment.details.htlcDetails?.paymentHash
    ) {
      return Promise.resolve(payment);
    }

    if (!lnurlReceiveMetadataStore) {
      return Promise.resolve(payment);
    }

    return new Promise((resolve, reject) => {
      const lnurlReceiveRequest = lnurlReceiveMetadataStore.get(
        payment.details.htlcDetails.paymentHash
      );

      lnurlReceiveRequest.onsuccess = () => {
        const lnurlReceiveMetadata = lnurlReceiveRequest.result;
        if (lnurlReceiveMetadata) {
          payment.details.lnurlReceiveMetadata = {
            nostrZapRequest: lnurlReceiveMetadata.nostrZapRequest || null,
            nostrZapReceipt: lnurlReceiveMetadata.nostrZapReceipt || null,
            senderComment: lnurlReceiveMetadata.senderComment || null,
            lightningAddress: lnurlReceiveMetadata.lightningAddress || null,
          };
        }
        resolve(payment);
      };

      lnurlReceiveRequest.onerror = () => {
        // Continue without lnurlReceiveMetadata if fetch fails
        reject(new Error("Failed to fetch lnurl receive metadata"));
      };
    });
  }
}

export async function createDefaultStorage(
  dbName = "BreezSdkSpark",
  logger = null
) {
  const storage = new IndexedDBStorage(dbName, logger);
  await storage.initialize();
  return storage;
}

export { IndexedDBStorage, MigrationManager, StorageError };
