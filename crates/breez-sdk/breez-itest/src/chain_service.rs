//! `BitcoinChainService` backed by the local `BitcoindFixture`.
//!
//! It holds only bitcoind's RPC endpoint, not the operator cluster. The SDK's
//! background tasks keep the chain service alive, so pinning the whole
//! `TestFixtures` here would keep a finished test's operator containers running
//! — leaking clusters across the run and starving the runner.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use anyhow::Result;
use bitcoin::consensus::encode::deserialize_hex;
use bitcoin::{Address, OutPoint, Transaction, Txid};
use breez_sdk_spark::{
    BitcoinChainService, ChainServiceError, Outspend, RecommendedFees, TxStatus, Utxo,
};
use platform_utils::DefaultHttpClient;
use serde::Deserialize;
use serde_json::{Value, json};
use spark_itest::fixtures::bitcoind::{BitcoindFixture, post_rpc};
use tokio::sync::Mutex;

/// A detached bitcoind JSON-RPC client: the endpoint and credentials plus its
/// own HTTP client, holding no fixture, so the SDK never pins the cluster.
struct BitcoindRpc {
    rpc_url: String,
    rpcuser: String,
    rpcpassword: String,
    http: DefaultHttpClient,
}

#[derive(Deserialize)]
struct RpcResponse<T> {
    result: Option<T>,
    error: Option<Value>,
}

impl BitcoindRpc {
    fn new(bitcoind: &BitcoindFixture) -> Self {
        Self {
            rpc_url: bitcoind.rpc_url.clone(),
            rpcuser: bitcoind.rpcuser.clone(),
            rpcpassword: bitcoind.rpcpassword.clone(),
            http: DefaultHttpClient::new(None).expect("http client"),
        }
    }

    async fn rpc<T: for<'de> Deserialize<'de>>(&self, method: &str, params: &[Value]) -> Result<T> {
        let body = serde_json::to_string(&json!({
            "jsonrpc": "1.0",
            "id": "rust-client",
            "method": method,
            "params": params,
        }))?;
        let response = post_rpc(
            &self.http,
            &self.rpc_url,
            &self.rpcuser,
            &self.rpcpassword,
            body,
        )
        .await
        .map_err(|e| anyhow::anyhow!("HTTP request failed: {e:?}"))?;
        if !response.is_success() {
            return Err(anyhow::anyhow!(
                "bitcoind {method} failed with status {}: {}",
                response.status,
                response.body
            ));
        }
        let parsed: RpcResponse<T> = response.json()?;
        match (parsed.result, parsed.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(anyhow::anyhow!("RPC error: {error:?}")),
            _ => Err(anyhow::anyhow!("Invalid RPC response")),
        }
    }

    /// Calls `method` once per entry of `params` in a single request, and
    /// returns the results in the order of `params`.
    async fn rpc_batch(&self, method: &str, params: Vec<Vec<Value>>) -> Result<Vec<Value>> {
        if params.is_empty() {
            return Ok(Vec::new());
        }
        let calls: Vec<Value> = params
            .into_iter()
            .enumerate()
            .map(|(id, params)| {
                json!({ "jsonrpc": "1.0", "id": id, "method": method, "params": params })
            })
            .collect();
        let response = post_rpc(
            &self.http,
            &self.rpc_url,
            &self.rpcuser,
            &self.rpcpassword,
            serde_json::to_string(&calls)?,
        )
        .await
        .map_err(|e| anyhow::anyhow!("HTTP request failed: {e:?}"))?;
        if !response.is_success() {
            anyhow::bail!(
                "bitcoind {method} batch failed with status {}: {}",
                response.status,
                response.body
            );
        }
        let replies: Vec<BatchReply> = response.json()?;
        let mut results = vec![Value::Null; calls.len()];
        for reply in replies {
            if let Some(error) = reply.error {
                anyhow::bail!("bitcoind {method} failed: {error:?}");
            }
            let slot = results
                .get_mut(reply.id)
                .ok_or_else(|| anyhow::anyhow!("bitcoind answered unknown call {}", reply.id))?;
            *slot = reply.result.unwrap_or(Value::Null);
        }
        Ok(results)
    }
}

#[derive(Deserialize)]
struct BatchReply {
    id: usize,
    result: Option<Value>,
    error: Option<Value>,
}

pub struct LocalBitcoindChainService {
    bitcoind: BitcoindRpc,
    sees_mempool: bool,
    scanned: Mutex<ScannedBlocks>,
}

/// The outputs in the blocks read so far, by scriptPubKey. bitcoind has no address
/// index, so the chain service answers from this and reads each block once. No
/// test reorganizes its chain, so a scanned block never changes.
#[derive(Default)]
struct ScannedBlocks {
    /// The last height read, or `None` before the first scan.
    height: Option<u64>,
    txos: HashMap<String, Vec<Utxo>>,
}

/// One block's outputs, parsed once per process. Blocks with the same hash have
/// the same content, and every cluster's chain starts with the state snapshot's
/// blocks, so the chain services of all clusters share these.
struct ParsedBlock {
    outputs: Vec<(String, Utxo)>,
}

static PARSED_BLOCKS: LazyLock<std::sync::Mutex<HashMap<String, Arc<ParsedBlock>>>> =
    LazyLock::new(Default::default);

/// Held for each `scantxoutset`: bitcoind runs one at a time and refuses the rest.
/// Process-wide, because the wallets of a test share one bitcoind.
static SCANS: Mutex<()> = Mutex::const_new(());

/// Block hashes and blocks fetched per request. Blocks are small here: the
/// tests' chains contain few transactions.
const HASHES_PER_REQUEST: usize = 500;
const BLOCKS_PER_REQUEST: usize = 100;

impl LocalBitcoindChainService {
    #[must_use]
    pub fn new(bitcoind: &BitcoindFixture) -> Self {
        Self {
            bitcoind: BitcoindRpc::new(bitcoind),
            sees_mempool: false,
            scanned: Mutex::default(),
        }
    }

    /// Also reports the mempool's outputs, and leaves out those it spends, as an
    /// Esplora server does.
    #[must_use]
    pub fn seeing_mempool(bitcoind: &BitcoindFixture) -> Self {
        Self {
            sees_mempool: true,
            ..Self::new(bitcoind)
        }
    }

    /// The status of a transaction that the block `block_hash` contains.
    async fn confirmed_in(&self, block_hash: &str) -> Result<TxStatus, ChainServiceError> {
        let header: Value = self
            .bitcoind
            .rpc("getblockheader", &[json!(block_hash)])
            .await
            .map_err(to_chain_err)?;
        Ok(TxStatus {
            confirmed: true,
            block_height: header
                .get("height")
                .and_then(Value::as_u64)
                .and_then(|h| u32::try_from(h).ok()),
            block_time: header.get("time").and_then(Value::as_u64),
        })
    }

    /// Brings the scan up to bitcoind's tip.
    async fn scan_to_tip(&self) -> Result<tokio::sync::MutexGuard<'_, ScannedBlocks>> {
        let mut scanned = self.scanned.lock().await;
        let tip: u64 = self.bitcoind.rpc("getblockcount", &[]).await?;
        let from = scanned.height.map_or(0, |height| height + 1);
        if from <= tip {
            for block in read_blocks(&self.bitcoind, from, tip).await? {
                for (script, txo) in &block.outputs {
                    scanned
                        .txos
                        .entry(script.clone())
                        .or_default()
                        .push(txo.clone());
                }
            }
            scanned.height = Some(tip);
        }
        Ok(scanned)
    }
}

fn to_chain_err<E: std::fmt::Display>(e: E) -> ChainServiceError {
    ChainServiceError::Generic(e.to_string())
}

#[macros::async_trait]
impl BitcoinChainService for LocalBitcoindChainService {
    async fn get_transaction_status(&self, txid: String) -> Result<TxStatus, ChainServiceError> {
        let parsed = Txid::from_str(&txid).map_err(to_chain_err)?;
        let result: Value = self
            .bitcoind
            .rpc(
                "getrawtransaction",
                &[json!(parsed.to_string()), json!(true)],
            )
            .await
            .map_err(to_chain_err)?;
        // `getrawtransaction` names the block but not its height, which is what
        // the SDK counts confirmations from.
        let Some(block_hash) = result.get("blockhash").and_then(Value::as_str) else {
            return Ok(TxStatus {
                confirmed: false,
                block_height: None,
                block_time: None,
            });
        };
        self.confirmed_in(block_hash).await
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        let result: Value = self
            .bitcoind
            .rpc("getblockcount", &[])
            .await
            .map_err(to_chain_err)?;
        result
            .as_u64()
            .and_then(|h| u32::try_from(h).ok())
            .ok_or_else(|| ChainServiceError::Generic("invalid block count".to_string()))
    }

    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        let parsed: Address<_> = address.parse().map_err(to_chain_err)?;
        let checked = parsed
            .require_network(bitcoin::Network::Regtest)
            .map_err(to_chain_err)?;
        let descriptor = format!("addr({checked})");
        let scan = SCANS.lock().await;
        let result: Value = self
            .bitcoind
            .rpc(
                "scantxoutset",
                &[json!("start"), json!(vec![json!({ "desc": descriptor })])],
            )
            .await
            .map_err(to_chain_err)?;
        drop(scan);
        let unspents = result
            .get("unspents")
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut utxos = Vec::with_capacity(unspents.len());
        for entry in unspents {
            let txid = entry
                .get("txid")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ChainServiceError::Generic("missing txid".to_string()))?
                .to_string();
            let vout = entry
                .get("vout")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| ChainServiceError::Generic("missing vout".to_string()))?;
            let amount_btc = entry
                .get("amount")
                .and_then(|v| v.as_f64())
                .ok_or_else(|| ChainServiceError::Generic("missing amount".to_string()))?;
            let value = (amount_btc * 100_000_000.0).round() as u64;
            let height = entry.get("height").and_then(|v| v.as_u64());
            utxos.push(Utxo {
                txid,
                vout: u32::try_from(vout)
                    .map_err(|_| ChainServiceError::Generic("vout overflow".to_string()))?,
                value,
                status: TxStatus {
                    confirmed: height.is_some(),
                    block_height: height.and_then(|h| u32::try_from(h).ok()),
                    block_time: None,
                },
            });
        }

        // The UTXO set `scantxoutset` reads holds confirmed outputs only.
        if self.sees_mempool {
            let mempool = mempool_view(&self.bitcoind, &checked.script_pubkey().to_hex_string())
                .await
                .map_err(to_chain_err)?;
            utxos.extend(mempool.outputs);
            utxos.retain(|utxo| !mempool.spent.contains(&(utxo.txid.clone(), utxo.vout)));
        }
        Ok(utxos)
    }

    async fn get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        let parsed: Address<_> = address.parse().map_err(to_chain_err)?;
        let checked = parsed
            .require_network(bitcoin::Network::Regtest)
            .map_err(to_chain_err)?;
        let script_hex = checked.script_pubkey().to_hex_string();
        let scanned = self.scan_to_tip().await.map_err(to_chain_err)?;
        let mut txos = scanned.txos.get(&script_hex).cloned().unwrap_or_default();
        txos.sort_by_key(|txo| txo.status.block_height);
        Ok(txos)
    }

    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        let parsed = Txid::from_str(&txid).map_err(to_chain_err)?;
        let hex: String = self
            .bitcoind
            .rpc("getrawtransaction", &[json!(parsed.to_string())])
            .await
            .map_err(to_chain_err)?;
        Ok(hex)
    }

    async fn get_outspend(&self, txid: String, vout: u32) -> Result<Outspend, ChainServiceError> {
        let outpoint = OutPoint::new(Txid::from_str(&txid).map_err(to_chain_err)?, vout);
        // bitcoind runs with `-txospenderindex`, so it names a confirmed spender as
        // well as one in its mempool.
        let found: Vec<Value> = self
            .bitcoind
            .rpc(
                "gettxspendingprevout",
                &[
                    json!([{ "txid": outpoint.txid.to_string(), "vout": vout }]),
                    json!({ "mempool_only": false, "return_spending_tx": true }),
                ],
            )
            .await
            .map_err(to_chain_err)?;
        let Some(found) = found.first() else {
            return Err(ChainServiceError::Generic(
                "bitcoind answered no gettxspendingprevout entry".to_string(),
            ));
        };
        let Some(spender_hex) = found.get("spendingtx").and_then(Value::as_str) else {
            return Ok(Outspend::Unspent);
        };
        let spender: Transaction = deserialize_hex(spender_hex).map_err(to_chain_err)?;
        let vin = spender
            .input
            .iter()
            .position(|input| input.previous_output == outpoint)
            .and_then(|vin| u32::try_from(vin).ok())
            .ok_or_else(|| {
                ChainServiceError::Generic(format!(
                    "bitcoind named {} as the spender of {outpoint}, which it does not spend",
                    spender.compute_txid()
                ))
            })?;
        let status = match found.get("blockhash").and_then(Value::as_str) {
            Some(block_hash) => self.confirmed_in(block_hash).await?,
            None => TxStatus {
                confirmed: false,
                block_height: None,
                block_time: None,
            },
        };
        Ok(Outspend::Spent {
            txid: spender.compute_txid().to_string(),
            vin,
            status,
        })
    }

    async fn broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError> {
        let _: String = self
            .bitcoind
            .rpc("sendrawtransaction", &[json!(tx)])
            .await
            .map_err(to_chain_err)?;
        Ok(())
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        Ok(RecommendedFees {
            fastest_fee: 1,
            half_hour_fee: 1,
            hour_fee: 1,
            economy_fee: 1,
            minimum_fee: 1,
        })
    }
}

/// The blocks from `from` to `to`, fetched from bitcoind only where this process
/// has not parsed them yet.
async fn read_blocks(bitcoind: &BitcoindRpc, from: u64, to: u64) -> Result<Vec<Arc<ParsedBlock>>> {
    let heights: Vec<u64> = (from..=to).collect();
    let mut blocks = Vec::with_capacity(heights.len());
    for heights in heights.chunks(HASHES_PER_REQUEST) {
        let hashes = bitcoind
            .rpc_batch(
                "getblockhash",
                heights.iter().map(|height| vec![json!(height)]).collect(),
            )
            .await?
            .into_iter()
            .map(|hash| {
                hash.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow::anyhow!("bitcoind answered no block hash"))
            })
            .collect::<Result<Vec<String>>>()?;
        let unparsed: Vec<String> = {
            let parsed = PARSED_BLOCKS.lock().expect("block cache lock");
            hashes
                .iter()
                .filter(|hash| !parsed.contains_key(*hash))
                .cloned()
                .collect()
        };
        for fetch in unparsed.chunks(BLOCKS_PER_REQUEST) {
            let raw = bitcoind
                .rpc_batch(
                    "getblock",
                    fetch
                        .iter()
                        .map(|hash| vec![json!(hash), json!(2)])
                        .collect(),
                )
                .await?;
            let parsed = raw
                .iter()
                .map(|block| parse_block(block).map(Arc::new))
                .collect::<Result<Vec<_>>>()?;
            PARSED_BLOCKS
                .lock()
                .expect("block cache lock")
                .extend(fetch.iter().cloned().zip(parsed));
        }
        let parsed = PARSED_BLOCKS.lock().expect("block cache lock");
        for hash in &hashes {
            let block = parsed
                .get(hash)
                .ok_or_else(|| anyhow::anyhow!("block {hash} was not parsed"))?;
            blocks.push(Arc::clone(block));
        }
    }
    Ok(blocks)
}

/// The outputs in a block, as bitcoind's `getblock` returns it at verbosity 2.
fn parse_block(block: &Value) -> Result<ParsedBlock> {
    let height = block
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|height| u32::try_from(height).ok())
        .ok_or_else(|| anyhow::anyhow!("block without a height"))?;
    let time = block.get("time").and_then(Value::as_u64);
    let mut parsed = ParsedBlock {
        outputs: Vec::new(),
    };
    for tx in block
        .get("tx")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(txid) = tx.get("txid").and_then(Value::as_str) else {
            continue;
        };
        for out in tx
            .get("vout")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(script) = out
                .get("scriptPubKey")
                .and_then(|s| s.get("hex"))
                .and_then(|h| h.as_str())
            else {
                continue;
            };
            let n = out.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
            let value_btc = out.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
            parsed.outputs.push((
                script.to_string(),
                Utxo {
                    txid: txid.to_string(),
                    vout: u32::try_from(n).unwrap_or(0),
                    value: (value_btc * 100_000_000.0).round() as u64,
                    status: TxStatus {
                        confirmed: true,
                        block_height: Some(height),
                        block_time: time,
                    },
                },
            ));
        }
    }
    Ok(parsed)
}

/// The mempool's outputs paying `script_hex`, and every outpoint it spends.
struct MempoolView {
    outputs: Vec<Utxo>,
    spent: HashSet<(String, u32)>,
}

async fn mempool_view(bitcoind: &BitcoindRpc, script_hex: &str) -> Result<MempoolView> {
    let mut view = MempoolView {
        outputs: Vec::new(),
        spent: HashSet::new(),
    };
    let mempool: Vec<String> = bitcoind.rpc("getrawmempool", &[]).await?;
    for entry in mempool {
        let tx: Value = bitcoind
            .rpc("getrawtransaction", &[json!(entry), json!(true)])
            .await?;
        for input in tx
            .get("vin")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if let (Some(txid), Some(vout)) = (
                input.get("txid").and_then(|v| v.as_str()),
                input.get("vout").and_then(|v| v.as_u64()),
            ) {
                view.spent.insert((txid.to_string(), u32::try_from(vout)?));
            }
        }
        for out in tx
            .get("vout")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let matches = out
                .get("scriptPubKey")
                .and_then(|s| s.get("hex"))
                .and_then(|h| h.as_str())
                .is_some_and(|h| h == script_hex);
            if !matches {
                continue;
            }
            let n = out.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
            let value_btc = out.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
            view.outputs.push(Utxo {
                txid: entry.clone(),
                vout: u32::try_from(n)?,
                value: (value_btc * 100_000_000.0).round() as u64,
                status: TxStatus {
                    confirmed: false,
                    block_height: None,
                    block_time: None,
                },
            });
        }
    }
    Ok(view)
}

/// A chain service that stops serving raw transactions while switched off, as
/// a chain API does when it is down or rate-limiting. Everything else passes
/// through to `inner`.
pub struct TxLookupOutage {
    inner: std::sync::Arc<dyn BitcoinChainService>,
    down: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl TxLookupOutage {
    /// Wraps `inner`, with the outage controlled by `down`.
    pub fn new(
        inner: std::sync::Arc<dyn BitcoinChainService>,
        down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self { inner, down }
    }
}

#[macros::async_trait]
impl BitcoinChainService for TxLookupOutage {
    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.inner.get_address_utxos(address).await
    }

    async fn get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.inner.get_address_txos(address).await
    }

    async fn get_transaction_status(&self, txid: String) -> Result<TxStatus, ChainServiceError> {
        self.inner.get_transaction_status(txid).await
    }

    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ChainServiceError::Generic(
                "transaction lookups are down".to_string(),
            ));
        }
        self.inner.get_transaction_hex(txid).await
    }

    async fn get_outspend(&self, txid: String, vout: u32) -> Result<Outspend, ChainServiceError> {
        self.inner.get_outspend(txid, vout).await
    }

    async fn broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError> {
        self.inner.broadcast_transaction(tx).await
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        self.inner.recommended_fees().await
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        self.inner.tip_height().await
    }
}
