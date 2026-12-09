//! Integration tests for recovering funds on-chain against a local Spark
//! operator pool and a regtest bitcoind.
//!
//! Every unilateral exit test uses the public two-phase API directly: it calls
//! `prepare_recover_funds` to obtain a quote, asserts the quote is internally
//! consistent (and, where a build follows, that the build matches it), then
//! calls `recover_funds` to produce the signed transaction set. The
//! end-to-end tests additionally broadcast that set to bitcoind and mine it, so
//! the transactions are proven minable, not merely well-formed.
//!
//! Gated behind `local-itest`: each test stands up its own operator cluster, so
//! it runs only under the low-concurrency `make itest`, never the 8-thread
//! `make breez-itest`.
#![cfg(feature = "local-itest")]

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bitcoin::secp256k1::SecretKey;
use bitcoin::transaction::Version;
use bitcoin::{
    Address, Amount, OutPoint, Psbt, Sequence, Transaction, TxIn, TxOut, Txid, absolute::LockTime,
    consensus::encode::deserialize,
};
use breez_sdk_itest::{
    LocalSdk, SignerBackend, build_local_sdk, rebuild_on_empty_storage, wait_for_balance,
};
use breez_sdk_spark::signer::{CpfpSigner, single_key_cpfp_signer};
use breez_sdk_spark::{
    CheckRecoverFundsRequest, CooperativeRecoveryError, CooperativeRecoveryFailure,
    CpfpFundingKind, CpfpFundingStrategy, CpfpInput, ExitLeafSelection, ExitRefundState,
    ExitTransactionStatus, GetInfoRequest, GetInfoResponse, ImportUnilateralExitStateRequest,
    PrepareRecoverFundsRequest, PrepareRecoverFundsResponse, RecoverFundsRequest,
    RecoverFundsResponse, RecoveryFunding, RecoveryMethod, RecoveryTransaction, RecoveryTxKind,
    RecoveryVerdict, SdkError, SdkEvent, SkippedLeaf, SkippedLeafReason, SyncWalletRequest,
};
use rstest::*;
use rstest_reuse::{apply, template};
use spark_itest::fixtures::setup::TestFixtures;
use spark_itest::helpers::{
    FundedUtxo, deposit_with_amount, fund_p2tr_utxo, fund_p2tr_utxo_unmined,
    fund_p2tr_utxo_with_key, fund_p2wpkh_utxo, fund_p2wpkh_utxo_with_key, sign_cpfp_psbt_p2tr,
    submit_package_with_csv_retry, wait_for_event,
};
use spark_wallet::is_ephemeral_anchor_output;

// The exit fee rate the tests build at, in sat/vByte (the public API unit). 1
// sat/vByte is the mainnet min-relay floor.
const FEE_RATE: u64 = 1;
// The same rate in sat/kW (250 sat/kW == 1 sat/vByte): the unit assert_fee_rate's
// weight-based math and direct spark-wallet calls (which take sat/kW) expect.
const FEE_RATE_KW: u64 = FEE_RATE * 250;
const LEAF_SATS: u64 = 200_000;
const CPFP_SATS: u64 = 200_000;

// The Turnkey case needs the `turnkey` feature and TURNKEY_* credentials;
// default builds run seed-only.
#[cfg(feature = "turnkey")]
#[template]
#[rstest]
#[case::seed(SignerBackend::Seed)]
#[case::turnkey(SignerBackend::Turnkey)]
fn each_backend(#[case] backend: SignerBackend) {}

#[cfg(not(feature = "turnkey"))]
#[template]
#[rstest]
#[case::seed(SignerBackend::Seed)]
fn each_backend(#[case] backend: SignerBackend) {}

async fn new_local_sdk(backend: SignerBackend) -> Result<LocalSdk> {
    let fixtures = Arc::new(TestFixtures::new().await?);
    build_local_sdk(fixtures, backend, None).await
}

/// Through the side-channel `SparkWallet`, whose deposit claim needs only the
/// operators, not the SSP.
async fn deposit_and_claim(sdk: &LocalSdk, amount: Amount) -> Result<()> {
    deposit_with_amount(&sdk.spark_wallet, &sdk.fixtures.bitcoind, amount.to_sat()).await
}

/// Every leaf in an exit state, mapped to its chain as node ids root first. The
/// SDK exposes no leaf listing, and the chain is the half that decides whether a
/// leaf can be exited at all, so comparing these compares what matters.
fn exit_state_chains(exit_state: &str) -> Result<HashMap<String, Vec<String>>> {
    let envelope: serde_json::Value = serde_json::from_str(exit_state)?;
    let pedigrees = envelope["pedigrees"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("exit state carries no pedigrees"))?;
    let mut chains = HashMap::new();
    for pedigree in pedigrees {
        let leaf_id = pedigree["leaf"]["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("exported leaf has no id"))?
            .to_string();
        let mut chain: Vec<String> = pedigree["ancestors"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("exported leaf has no ancestor list"))?
            .iter()
            .map(|a| {
                a["id"]
                    .as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| anyhow::anyhow!("exported ancestor has no id"))
            })
            .collect::<Result<Vec<String>>>()?;
        chain.reverse();
        chain.push(leaf_id.clone());
        chains.insert(leaf_id, chain);
    }
    Ok(chains)
}

/// The default single-key CPFP signer over `key`, as every test funds its exit.
/// A mechanical wrapper over the public `single_key_cpfp_signer`; it does not
/// stand in for the exit API itself, which every test calls directly.
fn signer_for(key: &[u8]) -> Result<Arc<dyn CpfpSigner>> {
    single_key_cpfp_signer(key.to_vec()).map_err(|e| anyhow::anyhow!("build signer: {e}"))
}

fn cpfp_input(utxo: &FundedUtxo) -> CpfpInput {
    CpfpInput::P2tr {
        txid: utxo.outpoint.txid.to_string(),
        vout: utxo.outpoint.vout,
        value_sats: utxo.witness_utxo.value.to_sat(),
        pubkey: hex::encode(
            utxo.secret_key
                .public_key(&bitcoin::key::Secp256k1::new())
                .serialize(),
        ),
    }
}

/// A `CpfpInput` matching a funded UTXO's script type (P2TR or P2WPKH).
fn cpfp_input_for(utxo: &FundedUtxo) -> CpfpInput {
    let pubkey = hex::encode(
        utxo.secret_key
            .public_key(&bitcoin::key::Secp256k1::new())
            .serialize(),
    );
    let txid = utxo.outpoint.txid.to_string();
    let vout = utxo.outpoint.vout;
    let value = utxo.witness_utxo.value.to_sat();
    if utxo.witness_utxo.script_pubkey.is_p2tr() {
        CpfpInput::P2tr {
            txid,
            vout,
            value_sats: value,
            pubkey,
        }
    } else {
        CpfpInput::P2wpkh {
            txid,
            vout,
            value_sats: value,
            pubkey,
        }
    }
}

/// A deterministic secret key, so several UTXOs can share one signer.
fn fixed_key(byte: u8) -> SecretKey {
    SecretKey::from_slice(&[byte; 32]).expect("valid secret key")
}

/// The P2TR (key-path) regtest address for `key`, used as an exit destination
/// independent of the funding UTXOs.
fn p2tr_address(key: &SecretKey) -> Address {
    let secp = bitcoin::key::Secp256k1::new();
    let (xonly, _) = key.public_key(&secp).x_only_public_key();
    Address::p2tr(&secp, xonly, None, bitcoin::Network::Regtest)
}

/// The dust limit of a P2TR output, the per-branch terminal-change reserve the
/// quote bakes into its funding figures for P2TR funding.
fn p2tr_dust() -> u64 {
    p2tr_address(&fixed_key(0x01))
        .script_pubkey()
        .minimal_non_dust()
        .to_sat()
}

fn decode_tx(hex_str: &str) -> Result<Transaction> {
    let bytes = hex::decode(hex_str)?;
    Ok(deserialize::<Transaction>(&bytes)?)
}

/// Not on-chain: still to be broadcast, whatever it is waiting for.
fn unconfirmed(entry: &RecoveryTransaction) -> bool {
    !matches!(entry.status, ExitTransactionStatus::Confirmed { .. })
}

fn is_package(entry: &RecoveryTransaction) -> bool {
    matches!(entry.kind, RecoveryTxKind::Node | RecoveryTxKind::Refund)
}

/// Internal consistency of a non-empty unilateral exit quote, independent of how
/// it will be funded: the summary fields agree with each other and echo the
/// request.
/// `dust` is the funding kind's terminal-change dust reserve (330 for P2TR).
///
/// Grounded in `spark::services::quote_unilateral_exit`: `per_branch[i] = estimated_cost +
/// dust`, `single_utxo_funding = sum(per_branch) + fanout_fee`, `total_fee =
/// sum(estimated_cost) + fanout_fee + refund_fee`, so `single_utxo_funding -
/// (total_fee - refund_fee) == n*dust`, and `fanout_fee == 0` iff a single
/// branch. Per node, an entry is one transaction's CPFP fee plus dust and
/// carries no sweep share, so the dust identity counts entries and adds the
/// sweep back, and the fan-out appears as soon as there is more than one entry.
fn assert_quote_consistent(
    quote: &PrepareRecoverFundsResponse,
    fee_rate_sat_per_vbyte: u64,
    destination: &str,
    dust: u64,
) {
    let n = quote.leaves.len() as u64;
    assert!(n > 0, "assert_quote_consistent expects a non-empty quote");
    assert!(
        quote
            .leaves
            .iter()
            .all(|l| l.method == RecoveryMethod::Unilateral)
            && quote.cooperative_fee_sats == 0,
        "assert_quote_consistent expects a unilateral exit alone"
    );

    // recoverable_value_sats is exactly the selected leaves' total.
    assert_eq!(
        quote.recoverable_value_sats,
        quote.leaves.iter().map(|l| l.value_sats).sum::<u64>(),
        "recoverable_value_sats must equal the sum of selected leaf values"
    );

    // One funding recommendation per branch, or per transaction, each naming a
    // selected leaf.
    let funding = quoted_funding(quote);
    let per_node = funding.strategy == CpfpFundingStrategy::PerNode;
    if per_node {
        assert!(
            funding.per_branch.len() >= quote.leaves.len(),
            "every selected leaf has at least one transaction to fund"
        );
    } else {
        assert_eq!(
            funding.per_branch.len(),
            quote.leaves.len(),
            "one per-branch funding entry per selected leaf"
        );
    }
    let leaf_ids: HashSet<&String> = quote.leaves.iter().map(|l| &l.leaf_id).collect();
    for b in &funding.per_branch {
        assert!(
            leaf_ids.contains(&b.leaf_id),
            "per-branch entry names unselected leaf {}",
            b.leaf_id
        );
        assert!(b.funding_sats > 0, "a per-branch funding amount is zero");
    }

    // A single entry never fans out; several do at a positive rate.
    let entries = funding.per_branch.len() as u64;
    if entries == 1 {
        assert_eq!(
            quote.fanout_fee_sats, 0,
            "a single entry has no fan-out fee"
        );
    } else if fee_rate_sat_per_vbyte > 0 {
        assert!(
            quote.fanout_fee_sats > 0,
            "several entries carry a positive fan-out fee at a positive rate"
        );
    }
    assert!(
        quote.fanout_fee_sats <= quote.total_fee_sats,
        "fan-out fee is part of the total fee"
    );

    // Funding identities from quote_unilateral_exit.
    assert_eq!(
        funding.single_utxo_sats,
        funding
            .per_branch
            .iter()
            .map(|b| b.funding_sats)
            .sum::<u64>()
            + quote.fanout_fee_sats,
        "single_utxo_sats = sum(per_branch) + fanout_fee"
    );
    if per_node {
        assert_eq!(
            funding.single_utxo_sats + quote.sweep_fee_sats
                - (quote.total_fee_sats - quote.refund_fee_sats),
            entries * dust,
            "per node, single_utxo_sats reserves one dust output per transaction and no sweep"
        );
    } else {
        assert_eq!(
            funding.single_utxo_sats - (quote.total_fee_sats - quote.refund_fee_sats),
            n * dust,
            "single_utxo_sats reserves exactly one dust output per branch above the funded fees"
        );
    }

    // The quote echoes the request verbatim.
    assert_eq!(
        quote.fee_rate_sat_per_vbyte, fee_rate_sat_per_vbyte,
        "quote echoes the requested fee rate"
    );
    assert_eq!(
        quote.destination, destination,
        "quote echoes the destination"
    );
}

fn quoted_funding(quote: &PrepareRecoverFundsResponse) -> &RecoveryFunding {
    quote
        .funding
        .as_ref()
        .expect("the unilateral exit needs funding")
}

/// Cross-checks a built exit against the quote it was built from: the value and
/// the leaf set always match (both derive from the same selection). The fee
/// relationship is context-dependent and asserted by the individual tests.
fn assert_build_matches_quote(quote: &PrepareRecoverFundsResponse, built: &RecoverFundsResponse) {
    assert_eq!(
        built.recoverable_value_sats, quote.recoverable_value_sats,
        "built recoverable value must match the quote"
    );
    assert_eq!(
        built.refund_fee_sats, quote.refund_fee_sats,
        "built refund fee must match the quote"
    );
    let mut q: Vec<(&String, u64)> = quote
        .leaves
        .iter()
        .map(|l| (&l.leaf_id, l.value_sats))
        .collect();
    let mut b: Vec<(&String, u64)> = built
        .leaves
        .iter()
        .map(|l| (&l.leaf_id, l.value_sats))
        .collect();
    q.sort();
    b.sort();
    assert_eq!(q, b, "built leaf set must match the quote's");
}

/// Outpoint to value for every output in the set plus the external funding
/// UTXOs, so a transaction's fee is `sum(input values) - sum(outputs)`.
fn output_value_map(
    resp: &RecoverFundsResponse,
    external: &[&FundedUtxo],
) -> Result<HashMap<OutPoint, u64>> {
    let mut map = HashMap::new();
    for entry in &resp.transactions {
        for hex in [Some(&entry.tx_hex), entry.cpfp_tx_hex.as_ref()]
            .into_iter()
            .flatten()
        {
            let tx = decode_tx(hex)?;
            let txid = tx.compute_txid();
            for (vout, out) in tx.output.iter().enumerate() {
                map.insert(
                    OutPoint {
                        txid,
                        vout: u32::try_from(vout)?,
                    },
                    out.value.to_sat(),
                );
            }
        }
    }
    for utxo in external {
        map.insert(utxo.outpoint, utxo.witness_utxo.value.to_sat());
    }
    Ok(map)
}

/// Total value spent by `tx`. `None` if any input's prevout is absent from
/// `map` (an external UTXO not passed in).
fn tx_input_value(tx: &Transaction, map: &HashMap<OutPoint, u64>) -> Option<u64> {
    tx.input
        .iter()
        .map(|i| map.get(&i.previous_output).copied())
        .sum()
}

/// Sum of the CPFP package fees in the set. Computed from the transactions
/// themselves to avoid a sub-dust probe, which bitcoind would reject.
fn sum_package_fees(resp: &RecoverFundsResponse, external: &[&FundedUtxo]) -> Result<u64> {
    let map = output_value_map(resp, external)?;
    let mut total: u64 = 0;
    for entry in &resp.transactions {
        if is_package(entry) {
            let child = decode_tx(entry.cpfp_tx_hex.as_ref().expect("package child"))?;
            let cin = tx_input_value(&child, &map).expect("child input values known");
            let cout: u64 = child.output.iter().map(|o| o.value.to_sat()).sum();
            total = total.saturating_add(cin - cout);
        }
    }
    Ok(total)
}

/// Assert every CPFP package, the fan-out, and the sweep pay at least the target
/// fee rate for their actual weight (the code rounds up, so a package is never
/// below the target). With `near_exact`, packages must also not overpay by more
/// than 1 sat (holds for P2TR, whose witness is fixed-size).
fn assert_fee_rate(
    resp: &RecoverFundsResponse,
    external: &[&FundedUtxo],
    rate: u64,
    near_exact: bool,
) -> Result<()> {
    let map = output_value_map(resp, external)?;
    let target = |weight: u64| weight.saturating_mul(rate).div_ceil(1000);
    for entry in &resp.transactions {
        let (fee, weight) = match entry.kind {
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                let parent = decode_tx(&entry.tx_hex)?;
                let child = decode_tx(
                    entry
                        .cpfp_tx_hex
                        .as_ref()
                        .expect("package carries a CPFP child"),
                )?;
                let child_in = tx_input_value(&child, &map).expect("child input values known");
                let child_out: u64 = child.output.iter().map(|o| o.value.to_sat()).sum();
                (
                    child_in - child_out,
                    parent.weight().to_wu() + child.weight().to_wu(),
                )
            }
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::FanOut | RecoveryTxKind::Sweep => {
                let tx = decode_tx(&entry.tx_hex)?;
                let tx_in = tx_input_value(&tx, &map).expect("input values known");
                let tx_out: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
                (tx_in - tx_out, tx.weight().to_wu())
            }
        };
        let t = target(weight);
        assert!(
            fee >= t,
            "{:?} fee {fee} is below the target rate ({t} for weight {weight}, rate {rate})",
            entry.kind
        );
        if near_exact && matches!(entry.kind, RecoveryTxKind::Node | RecoveryTxKind::Refund) {
            assert!(
                fee <= t + 1,
                "{:?} fee {fee} overpays the target {t} (weight {weight})",
                entry.kind
            );
        }
    }
    Ok(())
}

/// Broadcast a node/refund package (parent `tx_hex` + child `cpfp_tx_hex`) as a
/// 1p1c package, retrying until any relative CSV matures, then mine a block.
async fn broadcast_and_mine(sdk: &LocalSdk, entry: &RecoveryTransaction) -> Result<()> {
    let parent = decode_tx(&entry.tx_hex)?;
    let child = decode_tx(
        entry
            .cpfp_tx_hex
            .as_ref()
            .expect("node/refund entry must carry a CPFP child"),
    )?;
    submit_package_with_csv_retry(&sdk.fixtures.bitcoind, &parent, &child).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    Ok(())
}

/// Broadcasts one transaction of a unilateral exit and mines it.
async fn mine(sdk: &LocalSdk, entry: &RecoveryTransaction) -> Result<()> {
    match entry.kind {
        RecoveryTxKind::Cooperative => {
            anyhow::bail!("a unilateral exit carries no cooperative recovery")
        }
        RecoveryTxKind::Node | RecoveryTxKind::Refund => broadcast_and_mine(sdk, entry).await,
        RecoveryTxKind::FanOut | RecoveryTxKind::Sweep => {
            let tx = decode_tx(&entry.tx_hex)?;
            sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
            sdk.fixtures.bitcoind.generate_blocks(1).await?;
            Ok(())
        }
    }
}

/// Broadcast and confirm only the fan-out entry, leaving the per-branch chains
/// unbroadcast.
async fn confirm_fan_out(sdk: &LocalSdk, resp: &RecoverFundsResponse) -> Result<String> {
    let fan_out = resp
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::FanOut))
        .expect("a fan-out entry");
    let tx = decode_tx(&fan_out.tx_hex)?;
    sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    Ok(fan_out.txid.clone())
}

/// Broadcast and mine the entire built exit in list (topological) order:
/// node/refund entries as 1p1c packages, the fan-out and the sweep on their own.
/// Then assert every transaction is retrievable from a block (mined, not merely
/// accepted) and that the sweep pays `destination`. This is the "the built set
/// can actually be mined" check.
async fn assert_all_mined(
    sdk: &LocalSdk,
    built: &RecoverFundsResponse,
    destination: &Address,
) -> Result<()> {
    for entry in &built.transactions {
        mine(sdk, entry).await?;
    }

    // Every entry now reads back from a block: bitcoind mined it.
    for entry in &built.transactions {
        let txid = Txid::from_str(&entry.txid)?;
        let mined = sdk.fixtures.bitcoind.get_transaction(&txid).await?;
        assert_eq!(
            mined.compute_txid(),
            txid,
            "{:?} {} was not mined",
            entry.kind,
            entry.txid
        );
    }

    let sweep_txid = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .map(|t| Txid::from_str(&t.txid))
        .expect("the set terminates in a sweep")?;
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    assert!(
        sweep
            .output
            .iter()
            .any(|o| o.script_pubkey == destination.script_pubkey()),
        "the sweep must pay the destination"
    );
    Ok(())
}

/// A fresh single-UTXO quote of every leaf and its build, funded by one P2TR UTXO of
/// `funding_sats`. Returns the quote, the built set, and the funding UTXO so a
/// test can assert on all three.
async fn quote_then_build_single(
    sdk: &LocalSdk,
    funding_sats: u64,
    fee_rate_sat_per_vbyte: u64,
) -> Result<(
    PrepareRecoverFundsResponse,
    RecoverFundsResponse,
    FundedUtxo,
)> {
    let utxo = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(funding_sats)).await?;
    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: utxo.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let signer = signer_for(&utxo.secret_key.secret_bytes())?;
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&utxo)],
            },
            Some(signer),
        )
        .await?;
    Ok((quote, built, utxo))
}

/// Nothing on-chain yet: the quote is internally consistent, the build matches
/// it, every node/refund entry is unconfirmed and carries a CPFP child, and a
/// single sweep terminates the set.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_nothing_confirmed(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.to_string();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.leaves.len(), 1, "expected a single selected leaf");
    assert!(quote.recoverable_value_sats > 0);
    assert!(quote.total_fee_sats > 0);
    assert_quote_consistent(&quote, FEE_RATE, &destination, p2tr_dust());
    let unfunded = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: None,
            funding_strategy: None,
            destination: destination.clone(),
            selection: ExitLeafSelection::All,
        })
        .await;
    assert!(
        matches!(unfunded, Err(SdkError::InvalidInput(_))),
        "an exit with steps left needs a funding kind: {unfunded:?}"
    );

    let signer = signer_for(&cpfp.secret_key.secret_bytes())?;
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);

    let sweeps: Vec<_> = resp
        .transactions
        .iter()
        .filter(|t| matches!(t.kind, RecoveryTxKind::Sweep))
        .collect();
    assert_eq!(sweeps.len(), 1, "exactly one sweep expected");
    assert!(sweeps[0].cpfp_tx_hex.is_none(), "sweep has no CPFP child");
    assert!(
        matches!(
            resp.transactions.last().map(|t| &t.kind),
            Some(RecoveryTxKind::Sweep)
        ),
        "sweep must be last"
    );

    let packages: Vec<_> = resp.transactions.iter().filter(|t| is_package(t)).collect();
    assert!(!packages.is_empty(), "expected node/refund packages");
    for entry in &packages {
        assert!(
            entry.cpfp_tx_hex.is_some(),
            "unconfirmed package must carry a CPFP child"
        );
        assert!(unconfirmed(entry));
    }
    assert!(
        resp.transactions
            .iter()
            .any(|t| t.csv_timelock_blocks.is_some_and(|b| b > 0)),
        "at least one entry (the refund) carries a positive CSV timelock"
    );
    Ok(())
}

/// A full single-leaf exit is broadcast and mined end to end: every transaction
/// lands in a block and the sweep pays the destination. The build reproduces the
/// quote's value, leaf set, and (fresh, single-UTXO) total fee exactly.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_full_exit_and_sweep(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());

    let signer = signer_for(&cpfp.secret_key.secret_bytes())?;
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer),
        )
        .await?;
    assert_build_matches_quote(&quote, &built);
    assert_eq!(
        built.total_fee_sats, quote.total_fee_sats,
        "a fresh single-UTXO build reproduces the quote's total fee exactly"
    );

    assert_all_mined(&sdk, &built, &destination).await?;

    // Value conservation, the feature's core guarantee: the funding UTXO plus the
    // recovered leaf value, minus the exact on-chain fee, lands at the
    // destination. P2TR signatures are fixed size, so the fee is exact and the
    // swept amount equals the quote with no slack.
    let sweep_txid = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .map(|t| Txid::from_str(&t.txid))
        .expect("the built set terminates in a sweep")?;
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    let swept = sweep
        .output
        .iter()
        .find(|o| o.script_pubkey == destination.script_pubkey())
        .map(|o| o.value.to_sat())
        .expect("the sweep pays the destination");
    let expected = CPFP_SATS + built.recoverable_value_sats - built.total_fee_sats;
    assert_eq!(
        swept, expected,
        "swept {swept} must equal funding ({CPFP_SATS}) + recoverable \
         ({}) - total fee ({})",
        built.recoverable_value_sats, built.total_fee_sats
    );
    Ok(())
}

/// A leaf received in a transfer is claimed with a fee ladder, so its refund has
/// no anchor. Its exit pays the refund's fee out of the leaf, with a child the
/// SDK signs with the leaf's key, and the sweep takes that child's output. Mined
/// end to end, so the child's signature and the package's relay are proven.
#[test_log::test(tokio::test)]
async fn test_exit_of_a_leaf_received_with_a_fee_ladder() -> Result<()> {
    let sender = new_local_sdk(SignerBackend::Seed).await?;
    let sdk = build_local_sdk(Arc::clone(&sender.fixtures), SignerBackend::Seed, None).await?;
    deposit_and_claim(&sender, Amount::from_sat(LEAF_SATS)).await?;
    let address = sdk.spark_wallet.get_spark_address()?;
    let mut events = sdk.spark_wallet.subscribe_events();
    sender
        .spark_wallet
        .transfer(LEAF_SATS, &address, None)
        .await?;
    wait_for_event(&mut events, 30, "TransferClaimed", |event| match &event {
        spark_wallet::WalletEvent::TransferClaimed(_) => Ok(Some(event)),
        _ => Ok(None),
    })
    .await?;

    let leaves = sdk.spark_wallet.list_leaves().await?;
    let [leaf] = leaves.available.as_slice() else {
        anyhow::bail!("expected one received leaf, got {}", leaves.available.len());
    };
    let refund_tx = leaf.refund_tx.as_ref().context("the leaf has no refund")?;
    assert!(
        !refund_tx.output.iter().any(is_ephemeral_anchor_output),
        "the claim signed a fee ladder, so the refund has no anchor"
    );

    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.clone();
    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());
    assert!(
        quote.refund_fee_sats > 0,
        "the refund pays its own fee out of the leaf"
    );

    let signer = signer_for(&cpfp.secret_key.secret_bytes())?;
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer),
        )
        .await?;
    assert_build_matches_quote(&quote, &built);
    assert_eq!(
        built.total_fee_sats, quote.total_fee_sats,
        "a fresh single-UTXO build reproduces the quote's total fee exactly"
    );

    let refund_entry = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Refund)
        .expect("the exit drives the refund");
    let refund = decode_tx(&refund_entry.tx_hex)?;
    let child = decode_tx(
        refund_entry
            .cpfp_tx_hex
            .as_ref()
            .context("the refund carries the child that pays its fee")?,
    )?;
    assert_eq!(
        child.input[0].previous_output,
        OutPoint {
            txid: refund.compute_txid(),
            vout: 0
        },
        "the child spends the refund's own output"
    );
    assert_eq!(child.input.len(), 1, "the funding pays nothing for it");
    assert_eq!(
        built.refund_fee_sats,
        refund.output[0].value.to_sat() - child.output[0].value.to_sat(),
        "the refund fee is what the child takes out of the leaf"
    );

    assert_all_mined(&sdk, &built, &destination).await?;

    let sweep_txid = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .map(|t| Txid::from_str(&t.txid))
        .expect("the built set terminates in a sweep")?;
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    assert!(
        sweep
            .input
            .iter()
            .any(|i| i.previous_output.txid == child.compute_txid()),
        "the sweep takes the child's output"
    );
    let swept = sweep
        .output
        .iter()
        .find(|o| o.script_pubkey == destination.script_pubkey())
        .map(|o| o.value.to_sat())
        .expect("the sweep pays the destination");
    assert_eq!(
        swept,
        CPFP_SATS + built.recoverable_value_sats - built.total_fee_sats,
        "the destination gets the funding and the leaf, less every fee"
    );
    Ok(())
}

/// Re-running a completed exit re-drives nothing, and says so rather than going
/// quiet. The swept leaf is left out even when named by id, and the quote's
/// `exit_chain_state` shows its refund swept: that is what tells a finished exit
/// from one that never started.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_completed_exit_rerun_builds_nothing(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    // Captured before the quote is moved, to name the leaf on the retry.
    let exited_leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_all_mined(&sdk, &built, &destination).await?;

    // The wallet still holds the exited leaf, but its value has been delivered, so
    // a new exit covers only what arrived since.
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let requote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(
        requote.recoverable_value_sats, LEAF_SATS,
        "only the new deposit is recoverable, not the swept leaf on top"
    );
    assert!(
        requote
            .leaves
            .iter()
            .all(|l| !exited_leaf_ids.contains(&l.leaf_id)),
        "a swept leaf is not quoted again"
    );

    let rerun_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: exited_leaf_ids.clone(),
            },
        })
        .await?;
    assert!(
        rerun_quote.leaves.is_empty(),
        "a swept leaf is left out even when named: {:?}",
        rerun_quote.leaves
    );
    assert!(
        rerun_quote.skipped.is_empty(),
        "a swept leaf is not listed as skipped: {:?}",
        rerun_quote.skipped
    );
    assert!(
        exited_leaf_ids.iter().all(|leaf_id| {
            rerun_quote
                .exit_chain_state
                .refunds
                .iter()
                .any(|r| r.leaf_id == *leaf_id && matches!(r.state, ExitRefundState::Swept))
        }),
        "the quote shows the named leaf's refund swept: {:?}",
        rerun_quote.exit_chain_state.refunds
    );
    let rerun = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: rerun_quote,
                funding_inputs: Vec::new(),
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert!(
        rerun.leaves.is_empty() && rerun.transactions.is_empty(),
        "an empty quote builds nothing and needs no funding"
    );

    // Whether it finished is asked of the exit that was built, not read off one
    // rebuilt from nothing.
    let checked = sdk
        .sdk
        .check_recover_funds(CheckRecoverFundsRequest { recovery: built })
        .await?;
    assert!(
        matches!(checked.verdict, RecoveryVerdict::Done),
        "the exit that ran reports itself finished: {:?}",
        checked.verdict
    );
    assert!(
        checked
            .recovery
            .transactions
            .iter()
            .all(|t| matches!(t.status, ExitTransactionStatus::Confirmed { .. })),
        "every step of it, the sweep included"
    );
    let verdict = check(&sdk, checked.recovery).await?;
    assert!(
        matches!(verdict, RecoveryVerdict::Done),
        "read back as the check returned it, the exit is still finished: {verdict:?}"
    );
    Ok(())
}

/// Confirming the first package then re-preparing brings it back `Confirmed`
/// with no CPFP child, while later entries stay unconfirmed with their children.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_first_package_confirmed_resumes(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    let first_pkg = first
        .transactions
        .iter()
        .find(|t| is_package(t))
        .expect("a node/refund package");
    let confirmed_txid = first_pkg.txid.clone();
    broadcast_and_mine(&sdk, first_pkg).await?;

    // The first pass spent our CPFP UTXO chain, so fund a fresh one.
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    let resumed = second
        .transactions
        .iter()
        .find(|t| t.txid == confirmed_txid)
        .expect("the confirmed package must still appear");
    assert!(matches!(
        resumed.status,
        ExitTransactionStatus::Confirmed { .. }
    ));
    assert!(
        resumed.cpfp_tx_hex.is_none(),
        "a confirmed step carries no CPFP child"
    );
    assert!(
        second
            .transactions
            .iter()
            .any(|t| is_package(t) && unconfirmed(t)),
        "later packages remain unconfirmed"
    );
    Ok(())
}

/// A quote prepared before a step of the exit confirmed is refused by the build,
/// and preparing again with the same request builds from what is now on-chain.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_build_refuses_a_quote_the_chain_moved_past(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    let first_pkg = first
        .transactions
        .iter()
        .find(|t| is_package(t))
        .expect("a node/refund package");
    let confirmed_txid = first_pkg.txid.clone();
    broadcast_and_mine(&sdk, first_pkg).await?;

    // The first pass spent our CPFP UTXO chain, so fund a fresh one.
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, SdkError::StaleRecoveryQuote { .. }),
        "got {err:?}"
    );

    let fresh_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: fresh_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    let resumed = second
        .transactions
        .iter()
        .find(|t| t.txid == confirmed_txid)
        .expect("the mined package must still appear");
    assert!(matches!(
        resumed.status,
        ExitTransactionStatus::Confirmed { .. }
    ));
    Ok(())
}

/// A confirmed fan-out is not part of the quote's chain state, so a quote
/// prepared before it confirmed still builds, funded from the fan-out's outputs.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_build_after_only_the_fan_out_confirmed(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS * 4)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let fan_out_txid = confirm_fan_out(&sdk, &first).await?;

    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;
    assert!(
        !second
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the confirmed fan-out is not built again"
    );
    assert!(
        funded_from(&second, &fan_out_txid)?,
        "the build is paid out of the confirmed fan-out's outputs"
    );
    assert_eq!(second.leaves.len(), 2);
    Ok(())
}

/// The sweep opts into RBF (BIP125): every input signals it, and once broadcast
/// with confirmed ancestors bitcoind reports the sweep as `bip125-replaceable`.
/// So an under-fee sweep sitting unconfirmed can be replaced by a higher-fee
/// rebuild. bitcoind rejects replacement of non-signaling txs by default, so
/// this would fail if the sweep inputs fell back to the default (non-RBF) sequence.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_sweep_is_rbf_replaceable(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    // Captured before the quote is moved: the mined leaf drops out of the available
    // set, so the higher-rate re-quote must force it back in by id.
    let leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    // Confirm everything up to the sweep so it has no unconfirmed ancestors; then
    // its reported replaceability reflects only the sweep's own signaling.
    let mut sweep: Option<Transaction> = None;
    for entry in &resp.transactions {
        match entry.kind {
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                broadcast_and_mine(&sdk, entry).await?;
            }
            RecoveryTxKind::FanOut => {
                let tx = decode_tx(&entry.tx_hex)?;
                sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
                sdk.fixtures.bitcoind.generate_blocks(1).await?;
            }
            RecoveryTxKind::Sweep => sweep = Some(decode_tx(&entry.tx_hex)?),
        }
    }
    let sweep = sweep.expect("a sweep transaction");

    // Structural: every sweep input opts into RBF.
    for (i, input) in sweep.input.iter().enumerate() {
        assert!(
            input.sequence.is_rbf(),
            "sweep input {i} must signal RBF, got sequence {:#010x}",
            input.sequence.0
        );
    }

    // Policy: broadcast (without mining) and confirm bitcoind sees it replaceable.
    let sweep_txid = sdk.fixtures.bitcoind.broadcast_transaction(&sweep).await?;
    let entry: serde_json::Value = sdk
        .fixtures
        .bitcoind
        .rpc(
            "getmempoolentry",
            &[serde_json::json!(sweep_txid.to_string())],
        )
        .await?;
    assert_eq!(
        entry
            .get("bip125-replaceable")
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "bitcoind must report the sweep as BIP125-replaceable: {entry}"
    );

    // Now actually replace it: re-quote the same exit at a higher fee rate and
    // rebuild. The refund is a fixed pre-signed tx confirmed on-chain, so the
    // rebuild spends the same refund outpoint (a higher fee just shrinks the
    // output), conflicting with the pending sweep. The mined leaf is no longer
    // available, so force it back in by id.
    //
    // +2 sat/vByte, not +1: the rebuild adopts the confirmed refund and drops the
    // original sweep's terminal CPFP-change input, so the replacement is a smaller
    // one-input tx. BIP125 rule 4 makes it pay its own vsize over the original fee,
    // which a single-sat bump on the smaller tx cannot cover.
    let higher_rate = FEE_RATE + 2;
    let bump_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: higher_rate,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::Specific { leaf_ids },
        })
        .await?;
    let bumped = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: bump_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    let higher_sweep = bumped
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Sweep))
        .map(|t| decode_tx(&t.tx_hex))
        .expect("the rebuild re-emits a sweep over the pending refund")?;

    // A distinct transaction that conflicts with the original on a shared input.
    assert_ne!(
        higher_sweep.compute_txid(),
        sweep_txid,
        "the higher-fee sweep must be a different transaction"
    );
    let original_inputs: HashSet<OutPoint> =
        sweep.input.iter().map(|i| i.previous_output).collect();
    assert!(
        higher_sweep
            .input
            .iter()
            .any(|i| original_inputs.contains(&i.previous_output)),
        "the replacement must spend one of the original sweep's inputs"
    );

    // Broadcast the replacement: bitcoind accepts it and evicts the original.
    let higher_txid = sdk
        .fixtures
        .bitcoind
        .broadcast_transaction(&higher_sweep)
        .await?;
    let mempool: Vec<String> = sdk.fixtures.bitcoind.rpc("getrawmempool", &[]).await?;
    assert!(
        mempool.contains(&higher_txid.to_string()),
        "the higher-fee replacement must be in the mempool: {mempool:?}"
    );
    assert!(
        !mempool.contains(&sweep_txid.to_string()),
        "the original sweep must be evicted by its replacement: {mempool:?}"
    );
    Ok(())
}

// Every multi-leaf test here builds its leaves from separate deposits, i.e.
// independent single-leaf trees with no shared ancestor. The shared-ancestor
// case (two leaves under one intermediate: the emitted-once dedup and the
// dependency threading across a skipped shared ancestor) is unit-tested in
// spark-wallet `exit_build_tests::build_dedups_shared_ancestors_and_threads_dependencies`.
// TODO: add an integration test that exits two leaves sharing a real on-chain
// ancestor once the fixture can split one deposit into multiple leaves (needs
// the SSP / a tree-split op).

/// Two leaves funded by a single CPFP input, driven end to end: the quote reports a
/// positive fan-out fee and selects both leaves, the build emits a fan-out, and the
/// whole set (fan-out, both branches, sweep) mines, with the funding UTXO plus both
/// recovered leaves landing at the destination minus the exact on-chain fee.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_multi_leaf_fan_out_and_sweep(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let funding_sats = CPFP_SATS * 4;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(funding_sats)).await?;
    let destination = cpfp.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.leaves.len(), 2, "expected two selected leaves");
    assert!(
        quote.fanout_fee_sats > 0,
        "a single funding input across two branches has a fan-out fee"
    );
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());

    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &built);
    assert!(
        built
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "a single funding input across two branches must produce a fan-out"
    );

    // Only the fan-out can go out first: everything else waits on it, or on the
    // node above it. The fan-out itself has no timelock, so it is ready.
    let ready: Vec<&RecoveryTransaction> = built
        .transactions
        .iter()
        .filter(|t| t.status == ExitTransactionStatus::Ready)
        .collect();
    assert_eq!(ready.len(), 1, "one transaction to send first, not several");
    assert_eq!(ready[0].kind, RecoveryTxKind::FanOut);
    assert!(
        built
            .transactions
            .iter()
            .filter(|t| t.status == ExitTransactionStatus::WaitingForDependencies)
            .all(|t| !t.depends_on.is_empty()),
        "everything held back is held back by something it names"
    );

    // Drive the whole set on-chain: the fan-out, both branches (each node and its
    // refund with a CPFP child), and the single sweep that folds both leaves.
    assert_all_mined(&sdk, &built, &destination).await?;

    // Value conservation across both branches: the funding UTXO plus both recovered
    // leaves, minus the exact on-chain fee, lands at the destination. P2TR
    // signatures are fixed size, so the fee is exact and there is no slack.
    let sweep_txid = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .map(|t| Txid::from_str(&t.txid))
        .expect("the built set terminates in a sweep")?;
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    let swept = sweep
        .output
        .iter()
        .find(|o| o.script_pubkey == destination.script_pubkey())
        .map(|o| o.value.to_sat())
        .expect("the sweep pays the destination");
    let expected = funding_sats + built.recoverable_value_sats - built.total_fee_sats;
    assert_eq!(
        swept, expected,
        "swept {swept} must equal funding ({funding_sats}) + recoverable \
         ({}) - total fee ({})",
        built.recoverable_value_sats, built.total_fee_sats
    );
    Ok(())
}

/// The feature's core promise: with the operators offline, a wallet still exits.
/// Two leaves are claimed and synced while the operators are up, persisting each
/// leaf's full exit chain to the durable tree store. The operators are then
/// stopped, and the exit is prepared, built, and driven fully on-chain sourcing
/// every chain from local storage alone. Broadcasting goes to bitcoind, not the
/// operators, so an offline exit confirms and sweeps like an online one.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_multi_leaf_offline_exit(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;

    // Wait for both claimed leaves to finalize to Available and sync into the
    // durable tree store. This needs the operators (the Creating -> Available
    // transition and the leaf download), so it must complete before they stop;
    // afterwards the exit sources everything it needs from local storage. The
    // sync waits for a collection pass that began after those leaves were
    // stored, so going offline below cannot race the background collection.
    let balance = wait_for_balance(&sdk.sdk, Some(LEAF_SATS * 2), None, 60).await?;
    assert_eq!(
        balance,
        LEAF_SATS * 2,
        "both claimed leaves are synced into the durable store"
    );

    let funding_sats = CPFP_SATS * 4;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(funding_sats)).await?;
    let destination = cpfp.address.clone();

    // Take the operators offline. Everything below must source from local storage.
    sdk.fixtures.stop_operators().await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(
        quote.leaves.len(),
        2,
        "both persisted leaves are exitable with the operators offline"
    );
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());

    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &built);

    // The whole set lands on-chain with the operators still offline: the fan-out,
    // both branches (each node and its refund with a CPFP child), and the sweep.
    assert_all_mined(&sdk, &built, &destination).await?;

    // Value conservation: the funding UTXO plus both recovered leaves, minus the
    // exact on-chain fee, lands at the destination. P2TR signatures are fixed
    // size, so the fee is exact and there is no slack.
    let sweep_txid = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .map(|t| Txid::from_str(&t.txid))
        .expect("the built set terminates in a sweep")?;
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    let swept = sweep
        .output
        .iter()
        .find(|o| o.script_pubkey == destination.script_pubkey())
        .map(|o| o.value.to_sat())
        .expect("the sweep pays the destination");
    let expected = funding_sats + built.recoverable_value_sats - built.total_fee_sats;
    assert_eq!(
        swept, expected,
        "offline exit conserves value: swept {swept} = funding ({funding_sats}) \
         + recoverable ({}) - fee ({})",
        built.recoverable_value_sats, built.total_fee_sats
    );
    Ok(())
}

/// A restored wallet holds exactly the exit state it was handed, chains included.
/// The wallet is built in server mode, so it runs no sync and its store starts
/// and stays empty until the import writes to it: whatever it holds afterwards
/// can only have come from the backup, never from the operators. That is what an
/// exit later plans from, so this is the half of the feature that decides whether
/// a backup is worth anything.
///
/// The leaves here are claimed deposits, and a claimed deposit is a single-node
/// tree, so the chains this compares are one node long. Restoring longer ones is
/// covered by the shared tree-store suite, which drives multi-node chains through
/// every backend; what this adds is the round trip through the SDK's own export
/// and import against real leaves.
#[test_log::test(tokio::test)]
async fn test_import_restores_every_leaf_with_its_chain() -> Result<()> {
    let source = new_local_sdk(SignerBackend::Seed).await?;
    deposit_and_claim(&source, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&source, Amount::from_sat(LEAF_SATS)).await?;
    // Waiting on the balance is what puts both leaves, and their chains, in the
    // store the export reads.
    wait_for_balance(&source.sdk, Some(LEAF_SATS * 2), None, 60).await?;

    let exported = source.sdk.export_unilateral_exit_state().await?;
    let expected = exit_state_chains(&exported.exit_state)?;
    assert_eq!(expected.len(), 2, "both leaves are exported");

    // Same identity, empty store, no sync of its own.
    let restored = rebuild_on_empty_storage(&source).await?;
    let before = restored.sdk.export_unilateral_exit_state().await?;
    assert!(
        exit_state_chains(&before.exit_state)?.is_empty(),
        "the restored wallet starts with nothing, so what it holds later came from the import"
    );

    let imported = restored
        .sdk
        .import_unilateral_exit_state(ImportUnilateralExitStateRequest {
            exit_state: exported.exit_state,
        })
        .await?;
    assert_eq!(imported.imported_leaves, 2);
    assert_eq!(imported.skipped_foreign_leaves, 0);
    assert_eq!(imported.skipped_conflicting_leaves, 0);
    assert_eq!(imported.skipped_chains, 0);

    // Read back through the same door the exit plans from.
    let after = restored.sdk.export_unilateral_exit_state().await?;
    assert_eq!(
        exit_state_chains(&after.exit_state)?,
        expected,
        "the restored wallet holds every leaf on the chain it was exported with"
    );
    Ok(())
}

/// An exit state from a different wallet restores nothing. The leaves in it are
/// real and their chains are complete; the only thing wrong with them is that
/// they record another identity as their owner. Taking them would have the
/// wallet count funds it holds no signing share for.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_importing_another_wallets_state_takes_nothing(
    #[case] backend: SignerBackend,
) -> Result<()> {
    // Two wallets over one operator pool and bitcoind. Each `build_local_sdk`
    // derives its own identity, which is what makes them different parties.
    let fixtures = Arc::new(TestFixtures::new().await?);
    let theirs = build_local_sdk(Arc::clone(&fixtures), backend, None).await?;
    let ours = build_local_sdk(fixtures, backend, None).await?;
    deposit_and_claim(&theirs, Amount::from_sat(LEAF_SATS)).await?;
    wait_for_balance(&theirs.sdk, Some(LEAF_SATS), None, 60).await?;

    let exported = theirs.sdk.export_unilateral_exit_state().await?;
    let imported = ours
        .sdk
        .import_unilateral_exit_state(ImportUnilateralExitStateRequest {
            exit_state: exported.exit_state,
        })
        .await?;

    assert_eq!(imported.imported_leaves, 0);
    assert_eq!(
        imported.skipped_foreign_leaves, 1,
        "the leaf records the other wallet as its owner"
    );
    assert_eq!(imported.skipped_conflicting_leaves, 0);
    assert_eq!(imported.skipped_chains, 0);

    // Nothing to exit, so the quote is empty rather than carrying their leaf.
    let destination = fund_p2tr_utxo(&ours.fixtures.bitcoind, Amount::from_sat(CPFP_SATS))
        .await?
        .address;
    let quote = ours
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert!(
        quote.leaves.is_empty(),
        "another wallet's leaf must not become exitable here"
    );
    Ok(())
}

/// Whether any CPFP child of `exit` spends an output of `txid`, which is how a
/// resume shows it is funded from what an earlier run produced.
fn funded_from(exit: &RecoverFundsResponse, txid: &str) -> Result<bool> {
    let txid = Txid::from_str(txid)?;
    for entry in &exit.transactions {
        let Some(hex) = entry.cpfp_tx_hex.as_ref() else {
            continue;
        };
        if decode_tx(hex)?
            .input
            .iter()
            .any(|i| i.previous_output.txid == txid)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A single leaf carried to a confirmed refund, then resumed. Nothing is left to
/// build, so the resume needs no funding and no signer and goes straight to the
/// sweep: the leaf's own steps come back confirmed and carry no child.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_settled_single_branch_needs_no_further_funding(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let dest = cpfp.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    // Everything but the sweep: the refund lands, so the branch is finished while
    // the money is still sitting in the refund output.
    for entry in built
        .transactions
        .iter()
        .filter(|t| t.kind != RecoveryTxKind::Sweep)
    {
        if entry.cpfp_tx_hex.is_some() {
            broadcast_and_mine(&sdk, entry).await?;
        } else {
            // A step that pays its own fee goes out on its own.
            let tx = decode_tx(&entry.tx_hex)?;
            sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
            sdk.fixtures.bitcoind.generate_blocks(1).await?;
        }
    }

    let resumed_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: None,
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::Specific { leaf_ids },
        })
        .await?;
    assert!(
        resumed_quote.funding.is_none(),
        "only the sweep is left, which pays its fee from the refund"
    );
    let resumed = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: resumed_quote,
                funding_inputs: Vec::new(),
            },
            None,
        )
        .await?;

    assert!(
        resumed
            .transactions
            .iter()
            .filter(|t| t.kind != RecoveryTxKind::Sweep)
            .all(
                |t| matches!(t.status, ExitTransactionStatus::Confirmed { .. })
                    && t.cpfp_tx_hex.is_none()
            ),
        "every step but the sweep is already on-chain and needs nothing sent"
    );
    let sweep = resumed
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .expect("the refund is on-chain and unspent, so there is a sweep to make");
    assert!(unconfirmed(sweep));

    // It is a real transaction: it lands, and the leaf's value arrives at the
    // destination.
    let tx = decode_tx(&sweep.tx_hex)?;
    let sweep_txid = sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    let mined = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    assert!(
        mined
            .output
            .iter()
            .any(|o| o.script_pubkey == dest.script_pubkey()),
        "the sweep pays the destination"
    );
    Ok(())
}

/// Several funding UTXOs put the affordability gate through a re-cost from the
/// tree, which knows nothing of the chain. A branch part-way through its exit
/// must be gated on the children it still builds: priced as a fresh exit, a
/// resume is turned away over work that is already paid for.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_partly_exited_branch_gated_on_what_it_still_builds(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x2a);
    let bitcoind = &sdk.fixtures.bitcoind;
    let u1 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;
    let dest = u1.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input_for(&u1)],
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;

    // The tree goes on-chain; the refund is still ahead of it.
    for entry in built
        .transactions
        .iter()
        .filter(|t| t.kind == RecoveryTxKind::Node && t.cpfp_tx_hex.is_some())
    {
        broadcast_and_mine(&sdk, entry).await?;
    }

    // Two small UTXOs, which is what routes the gate through the re-cost. Between
    // them they cover the refund's child and no more: enough for the work left,
    // short of what a fresh exit of this leaf would have been quoted.
    let a = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(p2tr_dust() + 400), &key).await?;
    let b = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(p2tr_dust() + 400), &key).await?;
    let resumed_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::Specific { leaf_ids },
        })
        .await?;
    let resumed = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: resumed_quote,
                funding_inputs: vec![cpfp_input_for(&a), cpfp_input_for(&b)],
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;

    // It was accepted, and what it built is real: the refund and its child land.
    for entry in resumed.transactions.iter().filter(|t| unconfirmed(t)) {
        match entry.kind {
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                broadcast_and_mine(&sdk, entry).await?;
            }
            _ => {
                let tx = decode_tx(&entry.tx_hex)?;
                sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
                sdk.fixtures.bitcoind.generate_blocks(1).await?;
            }
        }
    }
    Ok(())
}

/// A leaf whose nodes are on-chain is quoted and built for what it has left, not
/// for a fresh exit. Both calls read the chain, so the steps already mined cost
/// nothing and both fees drop to match.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_partly_exited_leaf_is_rebuilt_for_what_is_left(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let dest = cpfp.address.clone();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    let fresh_fee = quote.total_fee_sats;
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    // Put the tree on-chain but stop before the refund.
    for entry in built
        .transactions
        .iter()
        .filter(|t| t.kind == RecoveryTxKind::Node && t.cpfp_tx_hex.is_some())
    {
        broadcast_and_mine(&sdk, entry).await?;
    }

    let resumed_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.to_string(),
            selection: ExitLeafSelection::Specific { leaf_ids },
        })
        .await?;
    assert_eq!(
        resumed_quote.leaves.len(),
        1,
        "the leaf is still worth exiting"
    );
    assert!(
        resumed_quote.total_fee_sats < fresh_fee,
        "the quote reads the chain too, so it prices what is left: {} vs {fresh_fee}",
        resumed_quote.total_fee_sats
    );

    let more_funding = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let resumed = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: resumed_quote,
                funding_inputs: vec![cpfp_input(&more_funding)],
            },
            Some(signer_for(&more_funding.secret_key.secret_bytes())?),
        )
        .await?;
    assert!(
        resumed.total_fee_sats < fresh_fee,
        "a resume is built for less than a fresh exit: {} vs {fresh_fee}",
        resumed.total_fee_sats
    );
    assert!(
        resumed
            .transactions
            .iter()
            .filter(|t| t.kind == RecoveryTxKind::Node)
            .all(
                |t| matches!(t.status, ExitTransactionStatus::Confirmed { .. })
                    && t.cpfp_tx_hex.is_none()
            ),
        "the nodes already mined are reported confirmed and cost nothing to redo"
    );
    Ok(())
}

/// One branch is carried all the way to a swept refund while the others are left
/// untouched, then the exit is resumed. The finished branch is reported confirmed
/// rather than dropped, and the branches still going are funded from the fan-out
/// outputs they were given at the start: their own, not the finished branch's.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_one_settled_branch_leaves_the_other_on_its_own_output(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    for _ in 0..3 {
        deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    }
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS * 6)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let dest = cpfp.address.to_string();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = quote.leaves.iter().map(|l| l.leaf_id.clone()).collect();
    // Three, so settling one still leaves two going and the exit keeps fanning
    // out. With two, one settling drops it to a single branch, which takes a
    // different path entirely.
    assert_eq!(leaf_ids.len(), 3, "three leaves, so the exit fans out");
    let built = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let fan_out_txid = confirm_fan_out(&sdk, &built).await?;

    // Drive one branch only, node then refund, leaving the other where it is.
    let settled_leaf = leaf_ids[0].clone();
    for entry in built
        .transactions
        .iter()
        .filter(|t| t.node_id.as_deref() == Some(settled_leaf.as_str()))
    {
        if entry.cpfp_tx_hex.is_some() {
            broadcast_and_mine(&sdk, entry).await?;
        } else {
            let tx = decode_tx(&entry.tx_hex)?;
            sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
            sdk.fixtures.bitcoind.generate_blocks(1).await?;
        }
    }

    let resumed_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: leaf_ids.clone(),
            },
        })
        .await?;
    let resumed = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: resumed_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;

    // The resume read the fan-out's outputs as its own rather than as a
    // stranger's spend, and built no second one over them.
    assert!(
        !resumed
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the outputs are one per branch already"
    );
    assert!(
        funded_from(&resumed, &fan_out_txid)?,
        "the branches still going are funded from the confirmed fan-out"
    );

    // What the settled branch already did comes back confirmed and needs nothing
    // broadcast; the branch left alone still has work with a child to pay for it.
    let settled: Vec<_> = resumed
        .transactions
        .iter()
        .filter(|t| t.node_id.as_deref() == Some(settled_leaf.as_str()))
        .collect();
    assert!(!settled.is_empty(), "the finished branch is still reported");
    assert!(
        settled.iter().all(
            |t| matches!(t.status, ExitTransactionStatus::Confirmed { .. })
                && t.cpfp_tx_hex.is_none()
        ),
        "a branch already on-chain is confirmed, with nothing left to send"
    );
    for untouched in &leaf_ids[1..] {
        assert!(
            resumed
                .transactions
                .iter()
                .filter(|t| t.node_id.as_deref() == Some(untouched.as_str()))
                .any(unconfirmed),
            "an untouched branch still has work to do"
        );
    }

    // And each was handed real funding, which it would not have been had it been
    // pointed at another branch's output.
    for entry in resumed.transactions.iter().filter(|t| unconfirmed(t)) {
        match entry.kind {
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                broadcast_and_mine(&sdk, entry).await?;
            }
            _ => {
                let tx = decode_tx(&entry.tx_hex)?;
                sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
                sdk.fixtures.bitcoind.generate_blocks(1).await?;
            }
        }
    }
    Ok(())
}

/// Re-preparing at the same fee rate after a fan-out confirms adopts that
/// fan-out in place (same txid, `Confirmed`, no child) rather than rebuilding
/// it, and both leaves remain exitable through its outputs.
/// Re-preparing at the same fee rate after a fan-out confirms funds the branches
/// from that fan-out's outputs, found by following the outpoint the caller was
/// given. No second fan-out is built, and both leaves remain exitable.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_a_confirmed_fan_outs_outputs_fund_the_resume(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS * 4)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let dest = cpfp.address.to_string();

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let fan_out_txid = confirm_fan_out(&sdk, &first).await?;

    // Re-prepare with the same funding outpoint (now spent by the confirmed
    // fan-out) at the same fee rate.
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;
    assert!(
        !second
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "one fan-out is enough: its outputs are one per branch already"
    );
    assert!(
        funded_from(&second, &fan_out_txid)?,
        "the branches are funded from the confirmed fan-out's outputs"
    );
    assert_eq!(second.leaves.len(), 2, "both leaves remain exitable");
    Ok(())
}

/// After a fan-out confirms at a modest rate, re-preparing at a much higher rate
/// can't be funded from the original UTXO and returns `InsufficientCpfpFunds`.
/// Recovery by re-funding is covered in `test_higher_rate_recovers_by_refunding`.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_confirmed_fan_out_insufficient_at_higher_fee(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    // Modest funding: enough for a fan-out at FEE_RATE, but far too little for a
    // fresh fan-out at 40x the rate.
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(20_000)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let dest = cpfp.address.to_string();

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    confirm_fan_out(&sdk, &first).await?;

    let high_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE * 40,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest,
            selection: ExitLeafSelection::All,
        })
        .await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: high_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await
        .expect_err("a 40x fee cannot be funded from the original UTXO");
    assert!(
        matches!(err, SdkError::InsufficientCpfpFunds { .. }),
        "expected InsufficientCpfpFunds, got: {err:?}"
    );
    Ok(())
}

/// Fee exactness at 1 sat/vB: the quote is consistent, and every built CPFP
/// package and the sweep pay exactly the target rate (rounded up) for P2TR
/// funding. The fresh single-UTXO build fee equals the quote fee.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_fees_exact_at_1_sat_per_vb(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let (quote, resp, cpfp) = quote_then_build_single(&sdk, CPFP_SATS, FEE_RATE).await?;
    assert_quote_consistent(&quote, FEE_RATE, &cpfp.address.to_string(), p2tr_dust());
    assert_eq!(resp.total_fee_sats, quote.total_fee_sats);
    assert_fee_rate(&resp, &[&cpfp], FEE_RATE_KW, true)?;
    Ok(())
}

/// Fee exactness at a higher rate (3 sat/vByte == 750 sat/kW) proves the fee is
/// the ceiling of weight x rate / 1000, not a floor or round, and that it scales
/// with the requested rate.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_fees_round_up_at_3_sat_per_vb(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let (quote, resp, cpfp) = quote_then_build_single(&sdk, CPFP_SATS, 3).await?;
    assert_quote_consistent(&quote, 3, &cpfp.address.to_string(), p2tr_dust());
    assert_eq!(resp.total_fee_sats, quote.total_fee_sats);
    assert_fee_rate(&resp, &[&cpfp], 3 * 250, true)?;
    Ok(())
}

/// P2WPKH funding: the quote is consistent (P2WPKH dust reserve), and fees never
/// fall below the target rate (the declared input weight covers the worst-case
/// DER signature, so the package may overpay by a sat but never underpays).
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_fees_p2wpkh_never_below_rate(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2wpkh_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let dust = cpfp.witness_utxo.script_pubkey.minimal_non_dust().to_sat();

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2wpkh),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &cpfp.address.to_string(), dust);

    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input_for(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    // total_fee_sats now reports the fee the built txs actually pay, yet it still
    // equals the quote: the amount held back in each child is fixed by the
    // worst-case input weight, so a P2WPKH witness that comes in a sat under that
    // worst case raises the effective rate, not the sat amount paid.
    assert_eq!(resp.total_fee_sats, quote.total_fee_sats);
    assert_fee_rate(&resp, &[&cpfp], FEE_RATE_KW, false)?;
    Ok(())
}

/// A single leaf funded by several UTXOs: no fan-out, and the first CPFP child
/// spends them all.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_single_leaf_multiple_utxos(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x21);
    let bitcoind = &sdk.fixtures.bitcoind;
    let u1 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS / 2), &key).await?;
    let u2 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS / 2), &key).await?;
    let u3 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS / 2), &key).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: u1.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &u1.address.to_string(), p2tr_dust());

    let funding = vec![
        cpfp_input_for(&u1),
        cpfp_input_for(&u2),
        cpfp_input_for(&u3),
    ];
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding,
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert_eq!(resp.leaves.len(), 1);
    assert!(
        !resp
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "a single leaf never fans out"
    );
    Ok(())
}

/// Two leaves, two UTXOs each large enough for a branch: 1:1 assignment, no
/// fan-out. The quote plans for the single-UTXO fan-out (positive fanout_fee),
/// but funding one sufficient UTXO per branch avoids it, so the built set
/// carries no fan-out transaction. (The per-branch build's actual fee is not
/// the quote's `total_fee - fanout_fee`: the quote sizes every branch's first
/// CPFP child off one representative input, while the build sizes it off the
/// branch's real inputs, so the two costs only approximately agree.)
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_two_leaves_two_utxos_no_fanout(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x22);
    let bitcoind = &sdk.fixtures.bitcoind;
    let u1 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;
    let u2 = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: u1.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.leaves.len(), 2);
    assert!(
        quote.fanout_fee_sats > 0,
        "the quote plans a single-UTXO fan-out"
    );
    assert_quote_consistent(&quote, FEE_RATE, &u1.address.to_string(), p2tr_dust());

    let funding = vec![cpfp_input_for(&u1), cpfp_input_for(&u2)];
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding,
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        !resp
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "two sufficient UTXOs fund the two branches 1:1, no fan-out"
    );
    Ok(())
}

fn per_node_request(
    fee_rate_sat_per_vbyte: u64,
    destination: &Address,
    selection: ExitLeafSelection,
) -> PrepareRecoverFundsRequest {
    PrepareRecoverFundsRequest {
        fee_rate_sat_per_vbyte,
        funding_kind: Some(CpfpFundingKind::P2tr),
        funding_strategy: Some(CpfpFundingStrategy::PerNode),
        destination: destination.to_string(),
        selection,
    }
}

/// Each fee-bumped transaction's txid with the funding outpoints its CPFP child
/// spends: every input but the parent's anchor.
fn child_funding(resp: &RecoverFundsResponse) -> Result<HashMap<String, Vec<OutPoint>>> {
    let mut by_parent = HashMap::new();
    for entry in &resp.transactions {
        let Some(child_hex) = &entry.cpfp_tx_hex else {
            continue;
        };
        let parent = Txid::from_str(&entry.txid)?;
        let funding = decode_tx(child_hex)?
            .input
            .iter()
            .map(|input| input.previous_output)
            .filter(|outpoint| outpoint.txid != parent)
            .collect();
        by_parent.insert(entry.txid.clone(), funding);
    }
    Ok(by_parent)
}

/// One UTXO per transaction, each at the amount quoted for it: no fan-out, and no
/// child spends anything but its own UTXO. A claimed deposit is a single node
/// that is both root and leaf, so the exit bumps two transactions, its node and
/// its refund, both funded under the one leaf.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_per_node_funding_no_fanout(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x31);
    // A key of its own, so the sweep's payment is told apart from the change every
    // child leaves on the funding script.
    let destination = p2tr_address(&fixed_key(0x32));

    let quote = sdk
        .sdk
        .prepare_recover_funds(per_node_request(
            FEE_RATE,
            &destination,
            ExitLeafSelection::All,
        ))
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());
    let funding = quoted_funding(&quote);
    assert_eq!(funding.strategy, CpfpFundingStrategy::PerNode);
    assert_eq!(funding.per_branch.len(), 2, "the node and the refund");
    assert!(
        funding
            .per_branch
            .iter()
            .all(|entry| entry.leaf_id == quote.leaves[0].leaf_id)
    );

    let mut utxos = Vec::new();
    for entry in &funding.per_branch {
        utxos.push(
            fund_p2tr_utxo_with_key(
                &sdk.fixtures.bitcoind,
                Amount::from_sat(entry.funding_sats),
                &key,
            )
            .await?,
        );
    }
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: utxos.iter().map(cpfp_input_for).collect(),
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        !resp
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "one UTXO per transaction needs no fan-out"
    );

    let supplied: HashSet<OutPoint> = utxos.iter().map(|u| u.outpoint).collect();
    let mut used = HashSet::new();
    let spent = child_funding(&resp)?;
    assert_eq!(spent.len(), 2);
    for outpoints in spent.values() {
        assert_eq!(outpoints.len(), 1, "a child spends one funding UTXO");
        assert!(
            supplied.contains(&outpoints[0]),
            "and it is one of the supplied ones"
        );
        assert!(used.insert(outpoints[0]), "and no other child spends it");
    }
    // Funded at exactly the quoted amounts, every package pays exactly the rate.
    assert_fee_rate(&resp, &utxos.iter().collect::<Vec<_>>(), FEE_RATE_KW, true)?;
    assert_all_mined(&sdk, &resp, &destination).await?;
    Ok(())
}

/// One UTXO for a per-node exit is fanned out into an output per transaction, and
/// every child waits for the fan-out, since every child spends one of its outputs.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_per_node_single_utxo_fans_out_per_transaction(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x33);
    let destination = p2tr_address(&fixed_key(0x34));

    let quote = sdk
        .sdk
        .prepare_recover_funds(per_node_request(
            FEE_RATE,
            &destination,
            ExitLeafSelection::All,
        ))
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &destination.to_string(), p2tr_dust());
    let funding = quoted_funding(&quote);
    let single = fund_p2tr_utxo_with_key(
        &sdk.fixtures.bitcoind,
        Amount::from_sat(funding.single_utxo_sats),
        &key,
    )
    .await?;

    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input_for(&single)],
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    let fan_out = resp
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::FanOut))
        .expect("one UTXO for two transactions is fanned out");
    assert_eq!(
        decode_tx(&fan_out.tx_hex)?.output.len(),
        funding.per_branch.len(),
        "one output per transaction"
    );

    let spent = child_funding(&resp)?;
    let mut used = HashSet::new();
    for outpoints in spent.values() {
        assert_eq!(outpoints.len(), 1);
        assert_eq!(outpoints[0].txid.to_string(), fan_out.txid);
        assert!(used.insert(outpoints[0].vout), "each child its own output");
    }
    for entry in resp.transactions.iter().filter(|t| t.cpfp_tx_hex.is_some()) {
        assert!(
            entry.depends_on.contains(&fan_out.txid),
            "{:?} spends a fan-out output, so waits for the fan-out",
            entry.kind
        );
    }
    assert_all_mined(&sdk, &resp, &destination).await?;
    Ok(())
}

/// What per-node funding is for: fund each transaction once, at the highest fee
/// rate you will use, then build the exit once per fee rate. Every build has to
/// spend the same UTXO for the same transaction, or the children signed at
/// different rates would not replace one another. The UTXOs come from separate
/// transactions and are handed over in a different order each time, and the SDK
/// reorders funding itself before it plans, so nothing here relies on order.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_per_node_children_keep_their_utxos_at_every_fee_rate(
    #[case] backend: SignerBackend,
) -> Result<()> {
    const TOP_RATE: u64 = 20;
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x35);
    let destination = p2tr_address(&fixed_key(0x36));

    let discovered = sdk
        .sdk
        .prepare_recover_funds(per_node_request(
            FEE_RATE,
            &destination,
            ExitLeafSelection::All,
        ))
        .await?;
    let leaf_ids: Vec<String> = discovered
        .leaves
        .iter()
        .map(|l| l.leaf_id.clone())
        .collect();
    let selection = || ExitLeafSelection::Specific {
        leaf_ids: leaf_ids.clone(),
    };

    let top = sdk
        .sdk
        .prepare_recover_funds(per_node_request(TOP_RATE, &destination, selection()))
        .await?;
    let mut utxos = Vec::new();
    for entry in &quoted_funding(&top).per_branch {
        utxos.push(
            fund_p2tr_utxo_with_key(
                &sdk.fixtures.bitcoind,
                Amount::from_sat(entry.funding_sats),
                &key,
            )
            .await?,
        );
    }
    let inputs: Vec<CpfpInput> = utxos.iter().map(cpfp_input_for).collect();

    let mut pinned: Option<HashMap<String, Vec<OutPoint>>> = None;
    let mut cheapest = None;
    for (round, rate) in [FEE_RATE, 5, TOP_RATE].into_iter().enumerate() {
        let quote = sdk
            .sdk
            .prepare_recover_funds(per_node_request(rate, &destination, selection()))
            .await?;
        let mut supplied = inputs.clone();
        if round % 2 == 1 {
            supplied.reverse();
        }
        let resp = sdk
            .sdk
            .recover_funds(
                RecoverFundsRequest {
                    prepared: quote,
                    funding_inputs: supplied,
                },
                Some(signer_for(&key.secret_bytes())?),
            )
            .await?;
        assert!(
            !resp
                .transactions
                .iter()
                .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
            "funded for {TOP_RATE} sat/vB, {rate} sat/vB needs no fan-out"
        );
        let spent = child_funding(&resp)?;
        match &pinned {
            None => pinned = Some(spent),
            Some(first) => assert_eq!(
                &spent, first,
                "at {rate} sat/vB every transaction keeps the UTXO it had at {FEE_RATE}"
            ),
        }
        cheapest.get_or_insert(resp);
    }

    // And the children signed at the lowest rate go through on their own.
    assert_all_mined(&sdk, &cheapest.expect("built at least once"), &destination).await?;
    Ok(())
}

/// Two leaves, two UTXOs where one is too small for its branch and there are not
/// enough inputs to combine, so the exit falls back to a fan-out.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_two_leaves_undersized_utxo_fans_out(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x23);
    let bitcoind = &sdk.fixtures.bitcoind;
    let big = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;
    let tiny = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(500), &key).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: big.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.leaves.len(), 2);

    let funding = vec![cpfp_input_for(&big), cpfp_input_for(&tiny)];
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding,
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        resp.transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "an undersized UTXO with no room to combine forces a fan-out"
    );
    Ok(())
}

/// Two leaves, three UTXOs: one branch covered by a single UTXO, the other by
/// two combined. Subset assignment avoids a fan-out.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_two_leaves_subset_assignment_no_fanout(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x24);
    let bitcoind = &sdk.fixtures.bitcoind;
    let big = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;
    let a = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(3_000), &key).await?;
    let b = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(3_000), &key).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: big.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.leaves.len(), 2);

    let funding = vec![cpfp_input_for(&big), cpfp_input_for(&a), cpfp_input_for(&b)];
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding,
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        !resp
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the three UTXOs partition across the two branches, so no fan-out is needed \
         (the combining logic itself is unit-tested in the planner)"
    );
    Ok(())
}

/// A generously-funded fan-out carries per-branch headroom, so re-preparing at a
/// higher rate is still funded from its outputs, with no re-funding needed.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_higher_rate_is_funded_from_the_fan_out_within_headroom(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS * 4)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let dest = cpfp.address.to_string();

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let fan_out_txid = confirm_fan_out(&sdk, &first).await?;

    // Twice the rate still fits within the generous headroom.
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE * 2,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest,
            selection: ExitLeafSelection::All,
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;
    assert!(
        !second
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the headroom is in the outputs already there; no second fan-out"
    );
    assert!(
        funded_from(&second, &fan_out_txid)?,
        "the higher rate is paid out of the confirmed fan-out's outputs"
    );
    assert_eq!(second.leaves.len(), 2);
    Ok(())
}

/// When a higher rate cannot be funded from the original UTXO, the caller
/// recovers by passing the confirmed fan-out's outputs (plus extra funding) as
/// inputs: a fresh fan-out at the higher rate then succeeds.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_higher_rate_recovers_by_refunding(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x25);
    let key_bytes = key.secret_bytes();
    let bitcoind = &sdk.fixtures.bitcoind;
    let cpfp = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(20_000), &key).await?;
    let dest = cpfp.address.to_string();
    let pubkey = hex::encode(key.public_key(&bitcoin::key::Secp256k1::new()).serialize());

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: vec![cpfp_input_for(&cpfp)],
            },
            Some(signer_for(&key_bytes)?),
        )
        .await?;
    let fan_out_txid = confirm_fan_out(&sdk, &first).await?;

    let high_rate = FEE_RATE * 40;
    let high_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: high_rate,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest.clone(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: high_quote,
                funding_inputs: vec![cpfp_input_for(&cpfp)],
            },
            Some(signer_for(&key_bytes)?),
        )
        .await
        .expect_err("the higher rate can't be funded from the original UTXO");
    assert!(matches!(err, SdkError::InsufficientCpfpFunds { .. }));

    // Recovery: spend the confirmed fan-out's outputs plus a fresh larger UTXO.
    let fan_entry = first
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::FanOut))
        .expect("a fan-out entry");
    let fan_tx = decode_tx(&fan_entry.tx_hex)?;
    let extra = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS * 4), &key).await?;
    let mut funding = vec![cpfp_input_for(&extra)];
    for (vout, out) in fan_tx.output.iter().enumerate() {
        funding.push(CpfpInput::P2tr {
            txid: fan_out_txid.clone(),
            vout: u32::try_from(vout)?,
            value_sats: out.value.to_sat(),
            pubkey: pubkey.clone(),
        });
    }
    let recovery_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: high_rate,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: dest,
            selection: ExitLeafSelection::All,
        })
        .await?;
    let recovered = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: recovery_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key_bytes)?),
        )
        .await?;
    assert_eq!(recovered.leaves.len(), 2);
    assert!(
        recovered
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the recovery builds a fresh fan-out at the higher rate"
    );
    Ok(())
}

/// Selecting every leaf at an astronomically high rate finds no profitable leaf (the
/// exit cost exceeds every leaf's value): the quote is empty (no leaves, all fee
/// fields zero) and building it yields no transactions rather than erroring.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_no_profitable_leaves_all(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE * 500,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert!(
        quote.leaves.is_empty(),
        "expected no leaves at 500x the base rate, got: {:?}",
        quote.leaves
    );
    assert_eq!(quote.recoverable_value_sats, 0);
    assert_eq!(quote.total_fee_sats, 0);
    assert_eq!(quote.fanout_fee_sats, 0);
    assert!(quote.funding.is_none());
    let [skipped] = quote.skipped.as_slice() else {
        anyhow::bail!("expected the leaf listed as skipped: {:?}", quote.skipped);
    };
    assert_eq!(skipped.value_sats, LEAF_SATS);
    assert_eq!(skipped.reason, SkippedLeafReason::FeeExceedsValue);

    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await
        .expect("an empty quote builds to an empty set, not an error");
    assert!(resp.leaves.is_empty());
    assert!(
        resp.transactions.is_empty(),
        "an empty exit must carry no transactions"
    );
    Ok(())
}

/// Specific selection exits exactly the named leaf, ignoring other leaves added
/// to the wallet in the meantime.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_specific_ignores_other_leaves(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let first_id = sdk.spark_wallet.list_leaves().await?.available[0]
        .id
        .to_string();
    // A second leaf appears after the first is chosen.
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: vec![first_id.clone()],
            },
        })
        .await?;
    assert_eq!(quote.leaves.len(), 1, "only the named leaf is exited");
    assert_eq!(quote.leaves[0].leaf_id, first_id);
    assert_quote_consistent(&quote, FEE_RATE, &cpfp.address.to_string(), p2tr_dust());

    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert_eq!(resp.leaves[0].leaf_id, first_id);
    Ok(())
}

/// Preparing twice with identical parameters (nothing broadcast) yields an
/// identical quote, and building each yields an identical transaction set: both
/// phases are deterministic.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_prepare_is_idempotent(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let request = || PrepareRecoverFundsRequest {
        fee_rate_sat_per_vbyte: FEE_RATE,
        funding_kind: Some(CpfpFundingKind::P2tr),
        funding_strategy: None,
        destination: cpfp.address.to_string(),
        selection: ExitLeafSelection::All,
    };

    let quote_a = sdk.sdk.prepare_recover_funds(request()).await?;
    let quote_b = sdk.sdk.prepare_recover_funds(request()).await?;
    assert_eq!(
        (
            quote_a.recoverable_value_sats,
            quote_a.total_fee_sats,
            quote_a.fanout_fee_sats,
            quoted_funding(&quote_a).single_utxo_sats
        ),
        (
            quote_b.recoverable_value_sats,
            quote_b.total_fee_sats,
            quote_b.fanout_fee_sats,
            quoted_funding(&quote_b).single_utxo_sats
        ),
        "identical requests produce identical quote figures"
    );

    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote_a,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote_b,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let a: Vec<&String> = first.transactions.iter().map(|t| &t.txid).collect();
    let b: Vec<&String> = second.transactions.iter().map(|t| &t.txid).collect();
    assert_eq!(a, b, "identical params produce identical txids");
    Ok(())
}

/// Preparing at a higher rate quotes a higher fee, and building it replaces the
/// fee-bearing transactions: the sweep pays a different fee, so its txid changes
/// (RBF).
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_higher_rate_changes_sweep_txid(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let funding = vec![cpfp_input(&cpfp)];
    let key = cpfp.secret_key.secret_bytes();
    let request = |rate| PrepareRecoverFundsRequest {
        fee_rate_sat_per_vbyte: rate,
        funding_kind: Some(CpfpFundingKind::P2tr),
        funding_strategy: None,
        destination: cpfp.address.to_string(),
        selection: ExitLeafSelection::All,
    };
    let sweep_txid = |resp: &RecoverFundsResponse| {
        resp.transactions
            .iter()
            .find(|t| matches!(t.kind, RecoveryTxKind::Sweep))
            .map(|t| t.txid.clone())
            .expect("a sweep")
    };

    let low_quote = sdk.sdk.prepare_recover_funds(request(FEE_RATE)).await?;
    let high_quote = sdk.sdk.prepare_recover_funds(request(FEE_RATE * 3)).await?;
    assert!(
        high_quote.total_fee_sats > low_quote.total_fee_sats,
        "a higher rate quotes a higher total fee"
    );

    let low = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: low_quote,
                funding_inputs: funding.clone(),
            },
            Some(signer_for(&key)?),
        )
        .await?;
    let high = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: high_quote,
                funding_inputs: funding,
            },
            Some(signer_for(&key)?),
        )
        .await?;
    assert_ne!(
        sweep_txid(&low),
        sweep_txid(&high),
        "a higher rate re-signs the sweep at a different fee"
    );
    Ok(())
}

/// Empty funding is rejected by the build.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_empty_funding_rejected(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await
        .expect_err("no funding inputs");
    assert!(matches!(err, SdkError::InvalidInput(_)), "got: {err:?}");
    Ok(())
}

/// An explicit selection with no leaf ids is rejected up front by prepare.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_explicit_empty_list_rejected(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let err = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::Specific { leaf_ids: vec![] },
        })
        .await
        .expect_err("no leaves named");
    assert!(matches!(err, SdkError::InvalidInput(_)), "got: {err:?}");
    Ok(())
}

/// A zero fee rate is accepted: the quote's total fee is zero and every built
/// transaction carries no fee.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_zero_fee_rate_succeeds(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: 0,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_eq!(quote.total_fee_sats, 0, "a zero fee rate quotes a zero fee");
    assert_quote_consistent(&quote, 0, &cpfp.address.to_string(), p2tr_dust());

    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_eq!(
        resp.total_fee_sats, 0,
        "a zero fee rate produces zero-fee txs"
    );
    assert_eq!(resp.leaves.len(), 1);
    Ok(())
}

/// One leaf funded by a P2TR and a P2WPKH UTXO sharing a key: the single-key
/// signer signs both input types.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_mixed_p2tr_p2wpkh_funding(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let key = fixed_key(0x31);
    let bitcoind = &sdk.fixtures.bitcoind;
    let taproot = fund_p2tr_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;
    let segwit = fund_p2wpkh_utxo_with_key(bitcoind, Amount::from_sat(CPFP_SATS), &key).await?;

    // The quote is sized for the first (P2TR) input kind.
    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: taproot.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &taproot.address.to_string(), p2tr_dust());

    let funding = vec![cpfp_input_for(&taproot), cpfp_input_for(&segwit)];
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: funding,
            },
            Some(signer_for(&key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        resp.transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::Sweep)),
        "the mixed-funding exit still produces a sweep"
    );
    Ok(())
}

/// Single leaf, single UTXO: the quote's `funding.single_utxo_sats` carries
/// sweep-fee headroom above the hard build minimum (`sum(package fees) + dust`).
/// Funding that recommendation builds; funding exactly the hard minimum still
/// builds; one sat below it returns `InsufficientCpfpFunds` reporting that
/// minimum.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_single_leaf_funding_boundary(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;

    // A generous probe: get the quote and the actual package fees.
    let (quote, probe, generous) = quote_then_build_single(&sdk, CPFP_SATS, FEE_RATE).await?;
    let dust = generous
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();
    assert_quote_consistent(&quote, FEE_RATE, &generous.address.to_string(), dust);
    // The hard build minimum for one leaf: CPFP package fees + one dust reserve.
    let minimum = sum_package_fees(&probe, &[&generous])? + dust;
    let recommendation = quoted_funding(&quote).single_utxo_sats;
    assert!(
        recommendation > minimum,
        "the single-UTXO recommendation ({recommendation}) reserves sweep-fee headroom above the hard minimum ({minimum})",
    );

    // The quote's recommendation funds the exit.
    let (_, recommended, _) = quote_then_build_single(&sdk, recommendation, FEE_RATE).await?;
    assert_eq!(recommended.leaves.len(), 1);

    // Exactly the hard minimum funds it; one sat less does not.
    let (_, exact, _) = quote_then_build_single(&sdk, minimum, FEE_RATE).await?;
    assert_eq!(exact.leaves.len(), 1, "the hard minimum funds the exit");

    let short = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(minimum - 1)).await?;
    let short_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: short.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: short_quote,
                funding_inputs: vec![cpfp_input(&short)],
            },
            Some(signer_for(&short.secret_key.secret_bytes())?),
        )
        .await
        .expect_err("one sat short cannot fund the exit");
    assert!(
        matches!(err, SdkError::InsufficientCpfpFunds { required_sats, .. } if required_sats == minimum),
        "got: {err:?} (expected required {minimum})"
    );
    Ok(())
}

/// Two leaves, one UTXO (fan-out). The quote is internally consistent and plans a
/// fan-out. The exact single-UTXO funding minimum is taken from the SDK's own
/// `InsufficientCpfpFunds` report (by funding a floor below it), not from the
/// quote's `funding.single_utxo_sats`: that figure is a close lower-bound estimate
/// sized off one representative input, so it can sit a little under the amount the
/// build actually needs to complete both branches. Funding the reported minimum
/// builds both leaves with a fan-out; one sat less fails.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_two_leaf_fanout_funding_boundary(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;

    // A generous single-UTXO probe: its 2-leaf quote (with a fan-out) and its
    // built set (for the package fees).
    let (quote, probe, generous) = quote_then_build_single(&sdk, CPFP_SATS * 4, FEE_RATE).await?;
    assert_eq!(quote.leaves.len(), 2);
    assert!(quote.fanout_fee_sats > 0);
    assert_quote_consistent(&quote, FEE_RATE, &generous.address.to_string(), p2tr_dust());
    assert!(
        probe
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "a single UTXO across two branches funds a fan-out"
    );
    let dust = generous
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    // Funding a floor below the fan-out minimum makes the build report the exact
    // requirement.
    let budget_floor = sum_package_fees(&probe, &[&generous])? + 2 * dust;
    let floor = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(budget_floor)).await?;
    let floor_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: floor.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let required = match sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: floor_quote,
                funding_inputs: vec![cpfp_input(&floor)],
            },
            Some(signer_for(&floor.secret_key.secret_bytes())?),
        )
        .await
    {
        Err(SdkError::InsufficientCpfpFunds { required_sats, .. }) => required_sats,
        other => panic!("expected the fan-out requirement at the budget floor, got {other:?}"),
    };

    // Funding exactly the reported requirement builds both leaves with a fan-out.
    let (_, built, _) = quote_then_build_single(&sdk, required, FEE_RATE).await?;
    assert_eq!(built.leaves.len(), 2);
    assert!(
        built
            .transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::FanOut)),
        "the reported minimum funds a two-branch fan-out exit"
    );

    // One sat less fails.
    let short = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(required - 1)).await?;
    let short_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: short.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let err = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: short_quote,
                funding_inputs: vec![cpfp_input(&short)],
            },
            Some(signer_for(&short.secret_key.secret_bytes())?),
        )
        .await
        .expect_err("one sat short of the fan-out requirement");
    assert!(
        matches!(err, SdkError::InsufficientCpfpFunds { .. }),
        "got: {err:?}"
    );
    Ok(())
}

/// A `Custom` funding input (here a P2TR script declared explicitly with its
/// signed input weight) is honored: the exit builds.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_custom_funding_input(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let utxo = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let script_pubkey_hex = hex::encode(utxo.witness_utxo.script_pubkey.as_bytes());

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::Custom {
                script_pubkey_hex: script_pubkey_hex.clone(),
                signed_input_weight: 230,
            }),
            funding_strategy: None,
            destination: utxo.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    assert_quote_consistent(&quote, FEE_RATE, &utxo.address.to_string(), p2tr_dust());

    let custom = CpfpInput::Custom {
        txid: utxo.outpoint.txid.to_string(),
        vout: utxo.outpoint.vout,
        value_sats: utxo.witness_utxo.value.to_sat(),
        script_pubkey_hex,
        signed_input_weight: 230,
    };
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![custom],
            },
            Some(signer_for(&utxo.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert!(
        resp.transactions
            .iter()
            .any(|t| matches!(t.kind, RecoveryTxKind::Sweep)),
        "the custom-funded exit still produces a sweep"
    );
    Ok(())
}

/// All node packages confirmed, refund not: re-preparing shows every node
/// `Confirmed` (no CPFP child), while the refund and sweep stay unconfirmed and
/// the refund's CPFP resumes off the last confirmed node's on-chain change.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_all_nodes_confirmed_resumes_at_refund(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    // Broadcast and confirm every node package (topological order), not the refund.
    let node_txids: Vec<String> = first
        .transactions
        .iter()
        .filter(|t| matches!(t.kind, RecoveryTxKind::Node))
        .map(|t| t.txid.clone())
        .collect();
    assert!(!node_txids.is_empty(), "expected at least one node package");
    for entry in &first.transactions {
        if matches!(entry.kind, RecoveryTxKind::Node) {
            broadcast_and_mine(&sdk, entry).await?;
        }
    }

    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    for txid in &node_txids {
        let node = second
            .transactions
            .iter()
            .find(|t| &t.txid == txid)
            .expect("the confirmed node must still appear");
        assert!(
            matches!(node.status, ExitTransactionStatus::Confirmed { .. }),
            "node {txid} should be confirmed"
        );
        assert!(
            node.cpfp_tx_hex.is_none(),
            "a confirmed node carries no CPFP child"
        );
    }
    let refund = second
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Refund))
        .expect("a refund entry");
    assert!(unconfirmed(refund), "the refund is still unconfirmed");
    assert!(
        refund.cpfp_tx_hex.is_some(),
        "the unconfirmed refund carries a CPFP child"
    );
    Ok(())
}

/// The SDK accepts declared funding that is not yet confirmed on-chain: a
/// single-leaf exit prepares from an unmined funding UTXO, and a CPFP child
/// spends that outpoint.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_unconfirmed_funding_accepted(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo_unmined(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let resp = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: quote.clone(),
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&quote, &resp);
    assert_eq!(resp.leaves.len(), 1);
    let spends_funding = resp
        .transactions
        .iter()
        .filter_map(|t| t.cpfp_tx_hex.as_ref())
        .filter_map(|h| decode_tx(h).ok())
        .any(|tx| tx.input.iter().any(|i| i.previous_output == cpfp.outpoint));
    assert!(
        spends_funding,
        "a CPFP child spends the unconfirmed funding UTXO"
    );
    Ok(())
}

// ===========================================================================
// Foreign-CPFP resume: a tree already partially confirmed by a THIRD PARTY's
// fee-bump (a CPFP child whose fee comes from a UTXO that is not the exit's
// funding, and whose change pays a script the exit does not recognize) must
// still resume, funding the remaining frontier from our own supplied inputs.
//
// TREE SHAPE: a claimed deposit is a single-node tree — `create_tree_root`
// (spark `services/deposit.rs`) creates exactly one node that is simultaneously
// the ROOT and the LEAF, plus that leaf's refund. So:
//   - ROOT and LEAF "confirmed-foreign" coincide: the single node is both, and
//     `test_node_confirmed_by_foreign_cpfp_resumes` covers both at once.
//   - There is NO INTERMEDIATE node to confirm, so the intermediate level is
//     unreachable with this harness and is intentionally not tested (it would
//     need a multi-level tree via a tree-split / SSP op the local fixture can't
//     produce — the same limitation the file already notes for shared-ancestor
//     multi-leaf trees). The intermediate "not ours" path is unit-covered in
//     spark-wallet's `exit_build_tests`.
//   - The REFUND level is covered by
//     `test_refund_confirmed_by_foreign_cpfp_is_adopted`.

/// A CPFP child that confirms `parent_tx` but whose change pays `foreign`'s own
/// key — a script the exit never funds, so on resume the confirming change is not
/// recognizable as ours. v3/TRUC, anchor spent last, flat `fee_sat`.
fn build_foreign_cpfp_child(
    parent_tx: &Transaction,
    foreign: &FundedUtxo,
    fee_sat: u64,
) -> Result<Transaction> {
    let (anchor_vout, anchor_out) = parent_tx
        .output
        .iter()
        .enumerate()
        .find(|(_, o)| is_ephemeral_anchor_output(o))
        .expect("parent carries an ephemeral anchor to bump");
    let rbf = Sequence(0xffff_fffd);
    let change_value = foreign
        .witness_utxo
        .value
        .to_sat()
        .checked_sub(fee_sat)
        .expect("the foreign UTXO covers the CPFP fee");
    let unsigned = Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![
            TxIn {
                previous_output: foreign.outpoint,
                sequence: rbf,
                ..Default::default()
            },
            TxIn {
                previous_output: OutPoint {
                    txid: parent_tx.compute_txid(),
                    vout: u32::try_from(anchor_vout)?,
                },
                sequence: rbf,
                ..Default::default()
            },
        ],
        output: vec![TxOut {
            value: Amount::from_sat(change_value),
            script_pubkey: foreign.address.script_pubkey(),
        }],
    };
    let mut psbt = Psbt::from_unsigned_tx(unsigned)?;
    psbt.inputs[0].witness_utxo = Some(foreign.witness_utxo.clone());
    psbt.inputs[1].witness_utxo = Some(anchor_out.clone());
    sign_cpfp_psbt_p2tr(&psbt, &foreign.secret_key)
}

/// Like [`assert_fee_rate`] (`near_exact = false`) but for a RESUMED, partially
/// confirmed set: `Confirmed` node/refund entries carry no CPFP child, so they are
/// skipped rather than unwrapped. Every still-driven package and the sweep must
/// still pay at least the target rate for its actual weight.
fn assert_unconfirmed_fee_rate(
    resp: &RecoverFundsResponse,
    external: &[&FundedUtxo],
    rate: u64,
) -> Result<()> {
    let map = output_value_map(resp, external)?;
    let target = |weight: u64| weight.saturating_mul(rate).div_ceil(1000);
    for entry in &resp.transactions {
        let (fee, weight) = match entry.kind {
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                // A confirmed (adopted / already-on-chain) step has no child to bump.
                let Some(child_hex) = entry.cpfp_tx_hex.as_ref() else {
                    continue;
                };
                let parent = decode_tx(&entry.tx_hex)?;
                let child = decode_tx(child_hex)?;
                let child_in = tx_input_value(&child, &map).expect("child input values known");
                let child_out: u64 = child.output.iter().map(|o| o.value.to_sat()).sum();
                (
                    child_in - child_out,
                    parent.weight().to_wu() + child.weight().to_wu(),
                )
            }
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::FanOut | RecoveryTxKind::Sweep => {
                let tx = decode_tx(&entry.tx_hex)?;
                let tx_in = tx_input_value(&tx, &map).expect("input values known");
                let tx_out: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
                (tx_in - tx_out, tx.weight().to_wu())
            }
        };
        let t = target(weight);
        assert!(
            fee >= t,
            "{:?} fee {fee} is below the target rate ({t} for weight {weight}, rate {rate})",
            entry.kind
        );
    }
    Ok(())
}

/// The confirmed-resume counterpart of [`assert_all_mined`]: broadcast and mine a
/// partially confirmed exit. Already-`Confirmed` node/refund/fan-out entries are
/// on-chain, so they are skipped rather than re-broadcast; every unconfirmed entry
/// is driven, and the sweep is broadcast last. Then assert every entry reads back
/// from a block and the sweep pays `destination`.
async fn assert_resumed_all_mined(
    sdk: &LocalSdk,
    built: &RecoverFundsResponse,
    destination: &Address,
) -> Result<()> {
    let mut sweep_txid: Option<Txid> = None;
    for entry in &built.transactions {
        match entry.kind {
            RecoveryTxKind::Cooperative => {
                anyhow::bail!("a unilateral exit carries no cooperative recovery")
            }
            RecoveryTxKind::Node | RecoveryTxKind::Refund => {
                if matches!(entry.status, ExitTransactionStatus::Confirmed { .. }) {
                    continue;
                }
                broadcast_and_mine(sdk, entry).await?;
            }
            RecoveryTxKind::FanOut => {
                if matches!(entry.status, ExitTransactionStatus::Confirmed { .. }) {
                    continue;
                }
                let tx = decode_tx(&entry.tx_hex)?;
                sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
                sdk.fixtures.bitcoind.generate_blocks(1).await?;
            }
            RecoveryTxKind::Sweep => {
                let tx = decode_tx(&entry.tx_hex)?;
                let txid = sdk.fixtures.bitcoind.broadcast_transaction(&tx).await?;
                sdk.fixtures.bitcoind.generate_blocks(1).await?;
                sweep_txid = Some(txid);
            }
        }
    }

    for entry in &built.transactions {
        let txid = Txid::from_str(&entry.txid)?;
        let mined = sdk.fixtures.bitcoind.get_transaction(&txid).await?;
        assert_eq!(
            mined.compute_txid(),
            txid,
            "{:?} {} was not mined",
            entry.kind,
            entry.txid
        );
    }

    let sweep_txid = sweep_txid.expect("the resumed set terminates in a sweep");
    let sweep = sdk.fixtures.bitcoind.get_transaction(&sweep_txid).await?;
    assert!(
        sweep
            .output
            .iter()
            .any(|o| o.script_pubkey == destination.script_pubkey()),
        "the resumed sweep must pay the destination"
    );
    Ok(())
}

/// A tree node confirmed on-chain by a FOREIGN CPFP (change paying a third-party
/// script) still resumes: the node comes back `Confirmed` with no child, and the
/// frontier below it (the leaf's refund) is driven fresh from our own funding. A
/// claimed deposit is a single-node tree, so this covers the root and leaf levels
/// of the "not ours" path.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_node_confirmed_by_foreign_cpfp_resumes(#[case] backend: SignerBackend) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = first_quote
        .leaves
        .iter()
        .map(|l| l.leaf_id.clone())
        .collect();
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    let node_pkg = first
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Node))
        .expect("a node package");
    let node_txid = node_pkg.txid.clone();
    let node_tx = decode_tx(&node_pkg.tx_hex)?;
    let foreign = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let foreign_child = build_foreign_cpfp_child(&node_tx, &foreign, 5_000)?;
    submit_package_with_csv_retry(&sdk.fixtures.bitcoind, &node_tx, &foreign_child).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;

    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.clone();
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: leaf_ids.clone(),
            },
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    let resumed_node = second
        .transactions
        .iter()
        .find(|t| t.txid == node_txid)
        .expect("the foreign-confirmed node must still appear");
    assert!(
        matches!(resumed_node.status, ExitTransactionStatus::Confirmed { .. }),
        "the node confirmed by a foreign CPFP resumes as Confirmed"
    );
    assert!(
        resumed_node.cpfp_tx_hex.is_none(),
        "a confirmed node carries no CPFP child, even when a third party confirmed it"
    );

    let refund = second
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Refund))
        .expect("a refund entry");
    assert!(
        unconfirmed(refund),
        "the refund below the confirmed node resumes unconfirmed"
    );
    let refund_child = decode_tx(
        refund
            .cpfp_tx_hex
            .as_ref()
            .expect("the driven refund carries a fresh CPFP child"),
    )?;
    assert!(
        refund_child
            .input
            .iter()
            .any(|i| i.previous_output == cpfp.outpoint),
        "the refund's CPFP child funds the frontier from our freshly-supplied UTXO"
    );

    assert_unconfirmed_fee_rate(&second, &[&cpfp], FEE_RATE_KW)?;
    assert_resumed_all_mined(&sdk, &second, &destination).await?;
    Ok(())
}

/// A leaf's refund confirmed on-chain by a FOREIGN CPFP is adopted on resume via
/// the refund-address scan (recognition is address-based, independent of who paid
/// the fee): it comes back `Confirmed` with the same txid and no rebuilt child,
/// and the resumed exit sweeps it. The refund level of the foreign-confirmation
/// coverage.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_refund_confirmed_by_foreign_cpfp_is_adopted(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;

    let first_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: cpfp.address.to_string(),
            selection: ExitLeafSelection::All,
        })
        .await?;
    let leaf_ids: Vec<String> = first_quote
        .leaves
        .iter()
        .map(|l| l.leaf_id.clone())
        .collect();
    let first = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: first_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    let node_pkg = first
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Node))
        .expect("a node package")
        .clone();
    broadcast_and_mine(&sdk, &node_pkg).await?;

    let refund_pkg = first
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Refund))
        .expect("a refund package");
    let refund_txid = refund_pkg.txid.clone();
    let refund_tx = decode_tx(&refund_pkg.tx_hex)?;
    let foreign = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let foreign_child = build_foreign_cpfp_child(&refund_tx, &foreign, 5_000)?;
    submit_package_with_csv_retry(&sdk.fixtures.bitcoind, &refund_tx, &foreign_child).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;

    let cpfp = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let destination = cpfp.address.clone();
    let second_quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: leaf_ids.clone(),
            },
        })
        .await?;
    let second = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: second_quote,
                funding_inputs: vec![cpfp_input(&cpfp)],
            },
            Some(signer_for(&cpfp.secret_key.secret_bytes())?),
        )
        .await?;

    let resumed_refund = second
        .transactions
        .iter()
        .find(|t| matches!(t.kind, RecoveryTxKind::Refund))
        .expect("a refund entry");
    assert!(
        matches!(
            resumed_refund.status,
            ExitTransactionStatus::Confirmed { .. }
        ),
        "the foreign-confirmed refund resumes as Confirmed"
    );
    assert_eq!(
        resumed_refund.txid, refund_txid,
        "adopts the on-chain refund, not a freshly built one"
    );
    assert!(
        resumed_refund.cpfp_tx_hex.is_none(),
        "an adopted refund carries no rebuilt CPFP child"
    );

    assert_unconfirmed_fee_rate(&second, &[&cpfp], FEE_RATE_KW)?;
    assert_resumed_all_mined(&sdk, &second, &destination).await?;
    Ok(())
}

/// The operators broadcast a leaf's refund in their version once the refund's
/// timelock and 50 more blocks have passed since the leaf's node tx confirmed.
/// A recovery prepared after that reports that refund's fee, and its sweep pays
/// out the leaf's value less the fees paid from it.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_refund_broadcast_by_the_operators_is_swept(
    #[case] backend: SignerBackend,
) -> Result<()> {
    let sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let (started_quote, started, _funding) =
        quote_then_build_single(&sdk, CPFP_SATS, FEE_RATE).await?;
    let [leaf] = started_quote.leaves.as_slice() else {
        anyhow::bail!("expected one leaf, got {}", started_quote.leaves.len());
    };
    let own_refund = started
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Refund)
        .expect("the exit has a refund");
    let refund_timelock = own_refund
        .csv_timelock_blocks
        .expect("a refund has a relative timelock");
    for entry in &started.transactions {
        if entry.kind == RecoveryTxKind::Node {
            mine(&sdk, entry).await?;
        }
    }

    sdk.fixtures
        .bitcoind
        .generate_filler_blocks(u64::from(refund_timelock) + 50)
        .await?;
    // Both versions of the refund have the same input.
    let refunded = decode_tx(&own_refund.tx_hex)?.input[0].previous_output;
    wait_for_mempool_spend(&sdk, refunded).await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;

    let destination = p2tr_address(&fixed_key(0x42));
    let quote = sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte: FEE_RATE,
            funding_kind: None,
            funding_strategy: None,
            destination: destination.to_string(),
            selection: ExitLeafSelection::Specific {
                leaf_ids: vec![leaf.leaf_id.clone()],
            },
        })
        .await?;
    let refund_value = quote
        .exit_chain_state
        .refunds
        .iter()
        .find_map(|refund| match &refund.state {
            ExitRefundState::OnChain { value_sats, .. } => Some(*value_sats),
            ExitRefundState::Swept => None,
        })
        .context("the quote shows no refund on-chain")?;
    assert_eq!(quote.recoverable_value_sats, leaf.value_sats);
    assert!(
        refund_value < leaf.value_sats,
        "the operators' refund pays its fee out of the leaf"
    );
    assert_eq!(quote.refund_fee_sats, leaf.value_sats - refund_value);
    assert!(quote.funding.is_none(), "only the sweep is left");
    assert_eq!(
        quote.total_fee_sats,
        quote.refund_fee_sats + quote.sweep_fee_sats
    );

    let built = recover(&sdk, quote.clone()).await?;
    assert_build_matches_quote(&quote, &built);
    assert_eq!(built.sweep_fee_sats, quote.sweep_fee_sats);
    assert_eq!(built.total_fee_sats, quote.total_fee_sats);
    let refund = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Refund)
        .expect("the refund on-chain is listed");
    assert_ne!(
        refund.txid, own_refund.txid,
        "the refund on-chain is the operators' version"
    );
    assert!(matches!(
        refund.status,
        ExitTransactionStatus::Confirmed { .. }
    ));
    let sweep = built
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Sweep)
        .expect("the recovery ends in its sweep");
    let paid_out: u64 = decode_tx(&sweep.tx_hex)?
        .output
        .iter()
        .map(|o| o.value.to_sat())
        .sum();
    assert_eq!(
        paid_out,
        built.recoverable_value_sats - built.refund_fee_sats - built.sweep_fee_sats,
        "the sweep pays out the value less the fees paid from it"
    );
    mine(&sdk, sweep).await?;
    Ok(())
}

/// A leaf whose exit started is recoverable, is reported once, and leaves the
/// total once a check saw its sweep confirm. A device without a record of the
/// leaf checks on-chain whether its refund was swept.
#[apply(each_backend)]
#[test_log::test(tokio::test)]
async fn test_an_exit_is_recoverable_until_swept(#[case] backend: SignerBackend) -> Result<()> {
    let mut sdk = new_local_sdk(backend).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let (quote, built, utxo) = quote_then_build_single(&sdk, CPFP_SATS, FEE_RATE).await?;
    let [leaf] = quote.leaves.as_slice() else {
        anyhow::bail!("expected one leaf, got {}", quote.leaves.len());
    };
    let (first, rest) = built
        .transactions
        .split_first()
        .expect("an exit has transactions");
    assert_eq!(first.kind, RecoveryTxKind::Node);

    mine(&sdk, first).await?;
    wait_for_recoverable_funds_event(&mut sdk, leaf.value_sats).await?;
    let pending = prepare_recovery(
        &sdk,
        &utxo.address,
        FEE_RATE,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    let pending: Vec<(&str, RecoveryMethod)> = pending
        .leaves
        .iter()
        .map(|l| (l.leaf_id.as_str(), l.method))
        .collect();
    assert_eq!(
        pending,
        [(leaf.leaf_id.as_str(), RecoveryMethod::Unilateral)]
    );
    assert!(
        !sync_reports_funds(&mut sdk).await?,
        "funds already reported are not reported again"
    );

    let (sweep, steps) = rest.split_last().expect("an exit ends in its sweep");
    assert_eq!(sweep.kind, RecoveryTxKind::Sweep);
    for entry in steps {
        mine(&sdk, entry).await?;
    }
    let restorable = matches!(backend, SignerBackend::Seed);
    if restorable {
        wait_for_leaf_status(&sdk, &leaf.leaf_id, "Exited").await?;
        let mut restored = rebuild_on_empty_storage(&sdk).await?;
        wait_for_recoverable_funds_event(&mut restored, leaf.value_sats)
            .await
            .context("a restored device reports an exit whose refund is not swept")?;
    }

    mine(&sdk, sweep).await?;
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        leaf.value_sats,
        "a sync does not check the chain for a leaf it has a record of"
    );
    wait_for_verdict(&sdk, &built, |verdict| {
        matches!(verdict, RecoveryVerdict::Done)
    })
    .await?;
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        0,
        "check_recover_funds found the sweep in a block and took the leaf out"
    );
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        0,
        "the leaf stays out after a sync"
    );
    let after = prepare_recovery(
        &sdk,
        &utxo.address,
        FEE_RATE,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    assert!(after.leaves.is_empty(), "a swept exit is not quoted");
    assert!(after.skipped.is_empty(), "nor listed as skipped");
    if restorable {
        let mut restored = rebuild_on_empty_storage(&sdk).await?;
        restored.sdk.sync_wallet(SyncWalletRequest {}).await?;
        assert_eq!(get_info(&restored).await?.recoverable_funds_sats, 0);
        assert!(
            !funds_reported(&mut restored),
            "a restored device does not report a swept exit"
        );
    }
    Ok(())
}

/// The watchtower broadcasts a renewal's direct split node tx once the owner's
/// exit stalls past its 50-block timelock, taking the leaf's funds on-chain.
/// Seed only: a Turnkey signer cannot co-sign a recovery yet.
#[test_log::test(tokio::test)]
async fn test_watchtower_exited_funds_are_recovered() -> Result<()> {
    let mut sdk = new_local_sdk(SignerBackend::Seed).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let destination = p2tr_address(&fixed_key(0x40));

    // Twice: the watchtower leaves the first split node alone, at the top of the
    // tree it has no parent to time it against. The second hangs off the first.
    let partner = build_local_sdk(Arc::clone(&sdk.fixtures), SignerBackend::Seed, None).await?;
    transfer_until_renewed(&sdk, &partner).await?;
    transfer_until_renewed(&sdk, &partner).await?;
    let leaf_id = single_leaf_id(&sdk).await?.to_string();
    let leaf_value = sdk.spark_wallet.get_balance().await?;

    // Start the exit and stop after its first transaction: that confirmation is
    // what starts the watchtower's clock on the split node below it.
    let funding = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let started = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: prepare_recovery(&sdk, &destination, FEE_RATE, ExitLeafSelection::All)
                    .await?,
                funding_inputs: vec![cpfp_input(&funding)],
            },
            Some(signer_for(&funding.secret_key.secret_bytes())?),
        )
        .await?;
    let first_node = started
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Node)
        .expect("the exit broadcasts at least one node");
    submit_package_with_csv_retry(
        &sdk.fixtures.bitcoind,
        &decode_tx(&first_node.tx_hex)?,
        &decode_tx(
            first_node
                .cpfp_tx_hex
                .as_deref()
                .expect("a node has a CPFP child"),
        )?,
    )
    .await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    wait_for_recoverable_funds_event(&mut sdk, leaf_value).await?;
    let info = get_info(&sdk).await?;
    assert_eq!(
        info.recoverable_funds_sats, leaf_value,
        "a leaf whose exit started is recoverable"
    );
    assert_eq!(info.balance_sats, 0, "the funds left the spendable balance");

    // Past the 50-block timelock, with room for the operators to see the blocks.
    sdk.fixtures.bitcoind.generate_blocks(60).await?;

    let prepared = wait_for_cooperative_funds(&sdk, &destination).await?;
    let [leaf] = prepared.leaves.as_slice() else {
        anyhow::bail!("expected one leaf, got {}", prepared.leaves.len());
    };
    let leaf = leaf.clone();
    assert_eq!(leaf.leaf_id, leaf_id);
    assert_eq!(leaf.method, RecoveryMethod::Cooperative);
    assert_eq!(leaf.value_sats, leaf_value);
    assert_eq!(prepared.recoverable_value_sats, leaf_value);
    assert_eq!(prepared.total_fee_sats, prepared.cooperative_fee_sats);
    assert!(
        prepared.funding.is_none(),
        "a cooperative recovery needs no funding"
    );
    assert!(
        !funds_reported(&mut sdk),
        "the funds were reported when their exit started"
    );
    assert_eq!(get_info(&sdk).await?.recoverable_funds_sats, leaf_value);
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let stored = stored_leaves(&sdk).await?;
    assert_eq!(
        stored,
        HashMap::from([(leaf_id.clone(), "WatchtowerExited".to_string())]),
        "a refresh keeps the leaf, and none of its ancestors as a leaf"
    );
    wait_for_verdict(&sdk, &started, |verdict| {
        matches!(verdict, RecoveryVerdict::Redo { .. })
    })
    .await
    .context("the watchtower spent an output the exit builds on")?;
    // An app stores the recovery that check_recover_funds returns. For that
    // stored recovery, check_recover_funds returns Redo too.
    let stored = sdk
        .sdk
        .check_recover_funds(CheckRecoverFundsRequest {
            recovery: started.clone(),
        })
        .await?
        .recovery;
    let verdict = check(&sdk, stored).await?;
    assert!(
        matches!(verdict, RecoveryVerdict::Redo { .. }),
        "{verdict:?}"
    );
    for selection in [
        ExitLeafSelection::All,
        ExitLeafSelection::Specific {
            leaf_ids: vec![leaf_id.clone()],
        },
    ] {
        let quoted = prepare_recovery(&sdk, &destination, FEE_RATE, selection).await?;
        let [quoted] = quoted.leaves.as_slice() else {
            anyhow::bail!("expected the leaf alone, got {:?}", quoted.leaves);
        };
        assert_eq!(quoted.leaf_id, leaf_id);
        assert_eq!(quoted.method, RecoveryMethod::Cooperative);
    }

    // A leaf still in the balance joins the same recovery as a unilateral exit.
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let mixed = prepare_recovery(&sdk, &destination, FEE_RATE, ExitLeafSelection::All).await?;
    let [cooperative, unilateral] = mixed.leaves.as_slice() else {
        anyhow::bail!("expected two leaves, got {:?}", mixed.leaves);
    };
    assert_eq!(cooperative.leaf_id, leaf_id);
    assert_eq!(cooperative.method, RecoveryMethod::Cooperative);
    assert_eq!(unilateral.method, RecoveryMethod::Unilateral);
    assert_eq!(
        mixed.recoverable_value_sats,
        cooperative.value_sats + unilateral.value_sats
    );
    assert_eq!(mixed.cooperative_fee_sats, prepared.cooperative_fee_sats);
    assert_eq!(
        mixed.total_fee_sats,
        mixed.cooperative_fee_sats
            + mixed.cpfp_fee_sats
            + mixed.fanout_fee_sats
            + mixed.refund_fee_sats
            + mixed.sweep_fee_sats
    );
    let funded: Vec<&str> = quoted_funding(&mixed)
        .per_branch
        .iter()
        .map(|b| b.leaf_id.as_str())
        .collect();
    assert_eq!(
        funded,
        [unilateral.leaf_id.as_str()],
        "only the unilateral exit is funded"
    );
    let mixed_funding = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let both = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: mixed.clone(),
                funding_inputs: vec![cpfp_input(&mixed_funding)],
            },
            Some(signer_for(&mixed_funding.secret_key.secret_bytes())?),
        )
        .await?;
    assert_build_matches_quote(&mixed, &both);
    assert!(both.failed.is_empty(), "{:?}", both.failed);
    let (co_signed, exit) = both
        .transactions
        .split_first()
        .expect("a recovery has transactions");
    assert_eq!(co_signed.kind, RecoveryTxKind::Cooperative);
    assert!(
        exit.iter().all(|t| t.kind != RecoveryTxKind::Cooperative),
        "the cooperative recovery comes first"
    );
    assert!(matches!(check(&sdk, both).await?, RecoveryVerdict::Valid));
    let unaffordable = prepare_recovery(
        &sdk,
        &destination,
        leaf.value_sats,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    assert!(
        unaffordable.leaves.is_empty(),
        "funds that cannot pay the fee are left out of the quote"
    );
    assert_eq!(
        unaffordable.skipped,
        vec![SkippedLeaf {
            leaf_id: leaf_id.clone(),
            value_sats: leaf.value_sats,
            reason: SkippedLeafReason::FeeExceedsValue,
        }],
        "and listed with the reason"
    );
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        leaf.value_sats
    );

    let free = prepare_recovery(&sdk, &destination, 0, ExitLeafSelection::RecoverableOnly).await?;
    let exit_fee_sats = free.cooperative_fee_sats;
    assert!(
        exit_fee_sats > 0 && exit_fee_sats < prepared.cooperative_fee_sats,
        "the direct split node tx paid its fee out of the leaf"
    );
    let (_, free) = recover_single(&sdk, free).await?;
    assert_eq!(
        decode_tx(&free.tx_hex)?.output[0].value.to_sat(),
        leaf.value_sats - exit_fee_sats,
        "the operators co-sign a recovery that pays no fee"
    );

    let (first, recovery) = recover_single(&sdk, prepared.clone()).await?;
    assert_eq!(recovery.kind, RecoveryTxKind::Cooperative);
    assert_eq!(recovery.status, ExitTransactionStatus::Ready);
    let recovery_tx = decode_tx(&recovery.tx_hex)?;
    assert_eq!(
        recovery_tx.output[0].script_pubkey,
        destination.script_pubkey()
    );
    assert_eq!(
        recovery_tx.output[0].value.to_sat(),
        leaf.value_sats - prepared.cooperative_fee_sats,
        "the recovery pays the quoted fee"
    );
    let (_, stored) = recover_single(&sdk, prepared.clone()).await?;
    assert_eq!(
        stored.tx_hex, recovery.tx_hex,
        "the same fee rate returns the stored recovery, signature included"
    );
    sdk.fixtures
        .bitcoind
        .broadcast_transaction(&recovery_tx)
        .await?;
    assert!(
        !sync_reports_funds(&mut sdk).await?,
        "funds already reported are not reported again"
    );
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        leaf.value_sats,
        "the funds are recoverable until their recovery confirms"
    );
    let again = prepare_recovery(
        &sdk,
        &destination,
        FEE_RATE,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    let (_, stored) = recover_single(&sdk, again).await?;
    assert_eq!(
        stored.tx_hex, recovery.tx_hex,
        "and once the recovery is on the network"
    );
    let mut restored = rebuild_on_empty_storage(&sdk).await?;
    wait_for_recoverable_funds_event(&mut restored, leaf.value_sats)
        .await
        .context("a restored device reports a recovery that has not confirmed")?;

    // A recovery paying less than the one on the network cannot replace it, not
    // even one co-signed before.
    let watchtower_exit = recovery_tx.input[0].previous_output;
    let failure = refused(&sdk, &destination, 0).await?;
    assert_eq!(failure.leaf_id, leaf_id);
    assert_eq!(failure.output_txid, watchtower_exit.txid.to_string());
    assert_eq!(failure.output_vout, watchtower_exit.vout);
    assert!(
        matches!(
            failure.error,
            CooperativeRecoveryError::ReplacementFeeTooLow { .. }
        ),
        "the stored zero-fee recovery is not returned: {:?}",
        failure.error
    );
    let elsewhere = p2tr_address(&fixed_key(0x41));
    let failure = refused(&sdk, &elsewhere, FEE_RATE).await?;
    let CooperativeRecoveryError::ReplacementFeeTooLow {
        required_fee_sats,
        required_fee_rate_sat_per_vbyte,
    } = failure.error
    else {
        anyhow::bail!("expected ReplacementFeeTooLow, got {:?}", failure.error);
    };
    assert!(required_fee_sats > prepared.cooperative_fee_sats - exit_fee_sats);
    let bumped = prepare_recovery(
        &sdk,
        &destination,
        required_fee_rate_sat_per_vbyte,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    let (bumped, replacement) = recover_single(&sdk, bumped).await?;
    assert_ne!(replacement.txid, recovery.txid);
    sdk.fixtures
        .bitcoind
        .broadcast_transaction(&decode_tx(&replacement.tx_hex)?)
        .await?;
    for recovery in [&first, &bumped] {
        assert!(matches!(
            check(&sdk, recovery.clone()).await?,
            RecoveryVerdict::Valid
        ));
    }

    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        leaf.value_sats,
        "a sync does not check the chain for a leaf it has a record of"
    );
    for recovery in [&first, &bumped] {
        wait_for_verdict(&sdk, recovery, |verdict| {
            matches!(verdict, RecoveryVerdict::Done)
        })
        .await
        .context("a recovery is done once any recovery of the output confirmed")?;
    }
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        0,
        "check_recover_funds found a recovery in a block and took the leaf out"
    );
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    assert_eq!(
        get_info(&sdk).await?.recoverable_funds_sats,
        0,
        "the leaf stays out after a sync"
    );
    assert_eq!(
        stored_leaves(&sdk).await?.get(&leaf_id).map(String::as_str),
        Some("WatchtowerExitRecovered"),
        "a refresh keeps the recovered leaf"
    );
    assert_eq!(
        get_info(&restored).await?.recoverable_funds_sats,
        leaf.value_sats,
        "another device counts the funds until it has found the recovery"
    );
    wait_for_empty_quote(&restored, &destination).await?;
    assert_eq!(
        get_info(&restored).await?.recoverable_funds_sats,
        0,
        "prepare_recover_funds found a recovery in a block and took the leaf out"
    );
    let mut restored = rebuild_on_empty_storage(&sdk).await?;
    restored.sdk.sync_wallet(SyncWalletRequest {}).await?;
    assert_eq!(get_info(&restored).await?.recoverable_funds_sats, 0);
    assert!(
        !funds_reported(&mut restored),
        "a restored device does not report a recovery that confirmed"
    );
    let after = prepare_recovery(
        &sdk,
        &destination,
        FEE_RATE,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    assert!(after.leaves.is_empty(), "recovered funds are not quoted");
    assert!(after.skipped.is_empty(), "nor listed as skipped");
    let response = recover(&sdk, prepared).await?;
    assert!(
        response.leaves.is_empty()
            && response.transactions.is_empty()
            && response.failed.is_empty(),
        "a quote from before the recovery confirmed co-signs nothing: {response:?}"
    );
    Ok(())
}

/// A leaf renewed once at a zero timelock is the node with the 50-block direct
/// tx, and has no direct refund spending it. When the owner's exit stalls, the
/// watchtower broadcasts that direct tx, and the operators co-sign a recovery of
/// its output. Seed only: a Turnkey signer cannot co-sign a recovery yet.
#[test_log::test(tokio::test)]
async fn test_a_zero_timelock_leafs_own_watchtower_exit_is_recovered() -> Result<()> {
    let mut sdk = new_local_sdk(SignerBackend::Seed).await?;
    deposit_and_claim(&sdk, Amount::from_sat(LEAF_SATS)).await?;
    let destination = p2tr_address(&fixed_key(0x42));

    let partner = build_local_sdk(Arc::clone(&sdk.fixtures), SignerBackend::Seed, None).await?;
    transfer_until_renewed(&sdk, &partner).await?;
    let leaf_id = single_leaf_id(&sdk).await?.to_string();
    let leaf_value = sdk.spark_wallet.get_balance().await?;

    // Confirm the split node above the leaf and stop: the leaf's own node tx
    // never goes out, so its direct tx is the one the watchtower can send.
    let funding = fund_p2tr_utxo(&sdk.fixtures.bitcoind, Amount::from_sat(CPFP_SATS)).await?;
    let started = sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared: prepare_recovery(&sdk, &destination, FEE_RATE, ExitLeafSelection::All)
                    .await?,
                funding_inputs: vec![cpfp_input(&funding)],
            },
            Some(signer_for(&funding.secret_key.secret_bytes())?),
        )
        .await?;
    let split_node = started
        .transactions
        .iter()
        .find(|t| t.kind == RecoveryTxKind::Node)
        .expect("the exit broadcasts the split node");
    submit_package_with_csv_retry(
        &sdk.fixtures.bitcoind,
        &decode_tx(&split_node.tx_hex)?,
        &decode_tx(
            split_node
                .cpfp_tx_hex
                .as_deref()
                .expect("a node has a CPFP child"),
        )?,
    )
    .await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    wait_for_recoverable_funds_event(&mut sdk, leaf_value).await?;

    // Past the 50-block timelock, with room for the operators to see the blocks.
    sdk.fixtures.bitcoind.generate_blocks(60).await?;

    let prepared = wait_for_cooperative_funds(&sdk, &destination).await?;
    let [leaf] = prepared.leaves.as_slice() else {
        anyhow::bail!("expected one leaf, got {:?}", prepared.leaves);
    };
    assert_eq!(leaf.leaf_id, leaf_id);
    assert_eq!(leaf.method, RecoveryMethod::Cooperative);
    assert!(prepared.skipped.is_empty(), "{:?}", prepared.skipped);
    assert_eq!(
        stored_leaves(&sdk).await?.get(&leaf_id).map(String::as_str),
        Some("OnChain"),
        "the leaf's own direct tx took it on-chain"
    );

    let (_, recovery) = recover_single(&sdk, prepared.clone()).await?;
    assert_eq!(recovery.kind, RecoveryTxKind::Cooperative);
    let recovery_tx = decode_tx(&recovery.tx_hex)?;
    assert_eq!(
        recovery_tx.output[0].script_pubkey,
        destination.script_pubkey()
    );
    assert_eq!(
        recovery_tx.output[0].value.to_sat(),
        leaf_value - prepared.cooperative_fee_sats,
        "the recovery pays the quoted fee"
    );

    // The operators now report the leaf as recovered, and co-sign it again from
    // the same output at a higher fee.
    let bumped = prepare_recovery(
        &sdk,
        &destination,
        FEE_RATE * 2,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    let (bumped, replacement) = recover_single(&sdk, bumped).await?;
    assert_ne!(replacement.txid, recovery.txid);
    let replacement_tx = decode_tx(&replacement.tx_hex)?;
    assert_eq!(
        replacement_tx.input[0].previous_output,
        recovery_tx.input[0].previous_output
    );
    sdk.fixtures
        .bitcoind
        .broadcast_transaction(&replacement_tx)
        .await?;
    sdk.fixtures.bitcoind.generate_blocks(1).await?;
    wait_for_verdict(&sdk, &bumped, |verdict| {
        matches!(verdict, RecoveryVerdict::Done)
    })
    .await?;
    assert_eq!(get_info(&sdk).await?.recoverable_funds_sats, 0);
    Ok(())
}

async fn prepare_recovery(
    sdk: &LocalSdk,
    destination: &Address,
    fee_rate_sat_per_vbyte: u64,
    selection: ExitLeafSelection,
) -> Result<PrepareRecoverFundsResponse> {
    Ok(sdk
        .sdk
        .prepare_recover_funds(PrepareRecoverFundsRequest {
            fee_rate_sat_per_vbyte,
            funding_kind: Some(CpfpFundingKind::P2tr),
            funding_strategy: None,
            destination: destination.to_string(),
            selection,
        })
        .await?)
}

async fn recover(
    sdk: &LocalSdk,
    prepared: PrepareRecoverFundsResponse,
) -> Result<RecoverFundsResponse> {
    Ok(sdk
        .sdk
        .recover_funds(
            RecoverFundsRequest {
                prepared,
                funding_inputs: Vec::new(),
            },
            None,
        )
        .await?)
}

async fn recover_single(
    sdk: &LocalSdk,
    prepared: PrepareRecoverFundsResponse,
) -> Result<(RecoverFundsResponse, RecoveryTransaction)> {
    let response = recover(sdk, prepared).await?;
    match (response.transactions.as_slice(), response.failed.as_slice()) {
        ([transaction], []) => {
            let transaction = transaction.clone();
            Ok((response, transaction))
        }
        _ => anyhow::bail!("expected one recovery: {response:?}"),
    }
}

async fn refused(
    sdk: &LocalSdk,
    destination: &Address,
    fee_rate_sat_per_vbyte: u64,
) -> Result<CooperativeRecoveryFailure> {
    let prepared = prepare_recovery(
        sdk,
        destination,
        fee_rate_sat_per_vbyte,
        ExitLeafSelection::RecoverableOnly,
    )
    .await?;
    let response = recover(sdk, prepared).await?;
    match (response.transactions.as_slice(), response.failed.as_slice()) {
        ([], [failure]) => Ok(failure.clone()),
        _ => anyhow::bail!("expected the recovery to be refused: {response:?}"),
    }
}

async fn check(sdk: &LocalSdk, recovery: RecoverFundsResponse) -> Result<RecoveryVerdict> {
    Ok(sdk
        .sdk
        .check_recover_funds(CheckRecoverFundsRequest { recovery })
        .await?
        .verdict)
}

async fn get_info(sdk: &LocalSdk) -> Result<GetInfoResponse> {
    Ok(sdk
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: None,
        })
        .await?)
}

async fn wait_for_recoverable_funds_event(sdk: &mut LocalSdk, total: u64) -> Result<()> {
    let mut reported = Vec::new();
    for _ in 0..30 {
        sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
        while let Ok(event) = sdk.events.try_recv() {
            if let SdkEvent::RecoverableFunds {
                recoverable_funds_sats,
            } = event
            {
                if recoverable_funds_sats == total {
                    return Ok(());
                }
                reported.push(recoverable_funds_sats);
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("no RecoverableFunds event reported {total} sats, only {reported:?}")
}

/// The status of every leaf the wallet stores, read from its exported exit state.
async fn stored_leaves(sdk: &LocalSdk) -> Result<HashMap<String, String>> {
    let exported = sdk.sdk.export_unilateral_exit_state().await?;
    let envelope: serde_json::Value = serde_json::from_str(&exported.exit_state)?;
    envelope["pedigrees"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("exit state carries no pedigrees"))?
        .iter()
        .map(|pedigree| {
            let leaf = &pedigree["leaf"];
            match (leaf["id"].as_str(), leaf["status"].as_str()) {
                (Some(id), Some(status)) => Ok((id.to_string(), status.to_string())),
                _ => anyhow::bail!("exported leaf has no id or status"),
            }
        })
        .collect()
}

/// Every operator connects the blocks mined past a refund's timelock one by
/// one before it reports the refund confirmed.
const LEAF_STATUS_TIMEOUT: Duration = Duration::from_secs(300);

/// Syncs, mining a block between tries, until the wallet stores the leaf in
/// `status`.
async fn wait_for_leaf_status(sdk: &LocalSdk, leaf_id: &str, status: &str) -> Result<()> {
    let deadline = Instant::now() + LEAF_STATUS_TIMEOUT;
    loop {
        sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
        let stored = stored_leaves(sdk).await?.remove(leaf_id);
        if stored.as_deref() == Some(status) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("leaf {leaf_id} is stored as {stored:?}, not {status}");
        }
        sdk.fixtures.bitcoind.generate_blocks(1).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Reads the events waiting, and says whether one reported recoverable funds.
fn funds_reported(sdk: &mut LocalSdk) -> bool {
    let mut reported = false;
    while let Ok(event) = sdk.events.try_recv() {
        reported |= matches!(event, SdkEvent::RecoverableFunds { .. });
    }
    reported
}

async fn sync_reports_funds(sdk: &mut LocalSdk) -> Result<bool> {
    funds_reported(sdk);
    sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
    Ok(funds_reported(sdk))
}

/// Checks `recovery` until its verdict matches: a chain read that fails leaves
/// its transactions as they were.
async fn wait_for_verdict(
    sdk: &LocalSdk,
    recovery: &RecoverFundsResponse,
    expected: impl Fn(&RecoveryVerdict) -> bool,
) -> Result<()> {
    let mut last = None;
    for _ in 0..10 {
        let verdict = check(sdk, recovery.clone()).await?;
        if expected(&verdict) {
            return Ok(());
        }
        last = Some(verdict);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("the verdict stayed {last:?}")
}

/// Prepares a recovery until its quote has no leaves, quoted or skipped: when
/// a chain read fails, the SDK still quotes a recovered leaf.
async fn wait_for_empty_quote(sdk: &LocalSdk, destination: &Address) -> Result<()> {
    let mut last = None;
    for _ in 0..10 {
        let quote = prepare_recovery(
            sdk,
            destination,
            FEE_RATE,
            ExitLeafSelection::RecoverableOnly,
        )
        .await?;
        if quote.leaves.is_empty() && quote.skipped.is_empty() {
            return Ok(());
        }
        last = Some((quote.leaves, quote.skipped));
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("the quote kept its leaves: {last:?}")
}

/// Waits for the leaf to be reported watchtower-exited: before that, the same
/// funds can show up as a leaf only its unilateral exit recovers.
async fn wait_for_cooperative_funds(
    sdk: &LocalSdk,
    destination: &Address,
) -> Result<PrepareRecoverFundsResponse> {
    for _ in 0..30 {
        sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
        let prepared = prepare_recovery(
            sdk,
            destination,
            FEE_RATE,
            ExitLeafSelection::RecoverableOnly,
        )
        .await?;
        if prepared
            .leaves
            .iter()
            .any(|leaf| leaf.method == RecoveryMethod::Cooperative)
        {
            return Ok(prepared);
        }
        sdk.fixtures.bitcoind.generate_blocks(1).await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("no watchtower-exited funds were reported")
}

/// Waits until a transaction in bitcoind's mempool spends `outpoint`.
async fn wait_for_mempool_spend(sdk: &LocalSdk, outpoint: OutPoint) -> Result<()> {
    let prevout = serde_json::json!([{
        "txid": outpoint.txid.to_string(),
        "vout": outpoint.vout,
    }]);
    for _ in 0..600 {
        let spends: Vec<serde_json::Value> = sdk
            .fixtures
            .bitcoind
            .rpc("gettxspendingprevout", std::slice::from_ref(&prevout))
            .await?;
        if spends
            .iter()
            .any(|spend| spend.get("spendingtxid").is_some())
        {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    anyhow::bail!("no transaction in the mempool spends {outpoint}")
}

/// Each transfer takes one interval off the refund timelock, and the wallet
/// renews the leaf once that reaches its threshold. The renewal resets the
/// timelock, which `sdk.spark_wallet` sees as soon as the leaf is back. The
/// SDK's own copy can trail it by several transfers, and transferring until
/// that catches up can renew the leaf a second time.
async fn transfer_until_renewed(sdk: &LocalSdk, partner: &LocalSdk) -> Result<()> {
    let before = chain_len(sdk).await?;
    let mut timelock = held_refund_timelock(sdk).await?;
    for hop in 0..MAX_TRANSFERS_PER_RENEWAL {
        let (from, to) = if hop % 2 == 0 {
            (sdk, partner)
        } else {
            (partner, sdk)
        };
        let address = to.spark_wallet.get_spark_address()?;
        let mut events = to.spark_wallet.subscribe_events();
        let balance = from.spark_wallet.get_balance().await?;
        from.spark_wallet.transfer(balance, &address, None).await?;
        wait_for_event(&mut events, 30, "TransferClaimed", |event| match &event {
            spark_wallet::WalletEvent::TransferClaimed(_) => Ok(Some(event)),
            _ => Ok(None),
        })
        .await?;

        // An even number of hops leaves the leaf where the test expects it.
        if hop % 2 == 1 {
            let held = held_refund_timelock(sdk).await?;
            if held > timelock {
                if renewed(sdk, before).await? {
                    return Ok(());
                }
                anyhow::bail!("the SDK's exit state never showed the renewal");
            }
            timelock = held;
        }
    }

    if renewed(sdk, before).await? {
        return Ok(());
    }
    anyhow::bail!(
        "no renewal after {MAX_TRANSFERS_PER_RENEWAL} transfers; the leaf's refund timelock is {:?}",
        refund_sequence(sdk).await?
    )
}

/// The refund timelock of the one leaf `sdk.spark_wallet` holds.
async fn held_refund_timelock(sdk: &LocalSdk) -> Result<Option<u32>> {
    let leaves = sdk.spark_wallet.list_leaves().await?;
    let [leaf] = leaves.available.as_slice() else {
        anyhow::bail!(
            "expected one available leaf, got {}",
            leaves.available.len()
        );
    };
    Ok(leaf
        .refund_tx
        .as_ref()
        .and_then(|tx| tx.input.first())
        .map(|input| input.sequence.to_consensus_u32()))
}

/// Waits for the renewed leaf's new ancestor to reach the wallet, which fetches
/// it in the background. A fetch made just after the renewal can come back
/// incomplete, and the wallet then holds the leaf off for 30 seconds before
/// fetching again. Each try syncs, since no transfer triggers a fetch any more.
async fn renewed(sdk: &LocalSdk, before: usize) -> Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline {
        if chain_len(sdk).await? > before {
            return Ok(true);
        }
        sdk.sdk.sync_wallet(SyncWalletRequest {}).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(false)
}

async fn refund_sequence(sdk: &LocalSdk) -> Result<Option<u32>> {
    let exported = sdk.sdk.export_unilateral_exit_state().await?;
    let envelope: serde_json::Value = serde_json::from_str(&exported.exit_state)?;
    // The export writes transactions as consensus hex.
    let Some(refund_hex) = envelope["pedigrees"][0]["leaf"]["refund_tx"].as_str() else {
        return Ok(None);
    };
    Ok(decode_tx(refund_hex)?
        .input
        .first()
        .map(|input| input.sequence.to_consensus_u32()))
}

/// The length of the one leaf's exit chain in the SDK's export. Waits for the
/// leaf: `sdk.spark_wallet` often claims a transfer before the SDK's own wallet,
/// which then takes the finished claim from the operators a moment later.
async fn chain_len(sdk: &LocalSdk) -> Result<usize> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let exported = sdk.sdk.export_unilateral_exit_state().await?;
        let chains = exit_state_chains(&exported.exit_state)?;
        if let (1, Some(chain)) = (chains.len(), chains.values().next()) {
            return Ok(chain.len());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("expected one exported chain, got {}", chains.len());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn single_leaf_id(sdk: &LocalSdk) -> Result<spark_wallet::TreeNodeId> {
    let leaves = sdk.spark_wallet.list_leaves().await?;
    match leaves.available.as_slice() {
        [leaf] => Ok(leaf.id.clone()),
        other => anyhow::bail!("expected one available leaf, got {}", other.len()),
    }
}

const MAX_TRANSFERS_PER_RENEWAL: usize = 60;
