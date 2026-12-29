//! The operators do not transfer a leaf once it is exiting, so the SSP can only
//! exit such a leaf unilaterally. When the leaf is worth more than the fees of its
//! unilateral exit, the SSP broadcasts each transaction still to confirm for it,
//! down to the leaf's refund transaction, once that transaction is mature.
//!
//! These transactions have no fee, so the SSP pays for each of them with a CPFP
//! child.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bitcoin::{FeeRate, OutPoint, Sequence, Transaction, Txid, Weight, relative};
use spark::core::{initial_timelock_sequence, next_sequence};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::chain::{BroadcastError, ChainClient, ChainRepository as _, ChainTip};
use crate::fees;
use crate::pool::tx_builder::{
    self, ReplacedChild, bump_due, bump_fee, cpfp_child_weight, max_cpfp_child_inputs,
};
use crate::postgresql::{
    ChainRepository, MatureTransaction, PostgresLeafStore, PostgresUnilateralExitStore,
    StoredCpfpChild,
};
use crate::wakeup::Wakeup;
use crate::wallet::OnchainWallet;
use crate::wallet::onchain::{CONFLICT_CONFIRMATIONS, HeldCoins, Utxo};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Between blocks, the loop runs a pass this often to bring the fee rates up to
/// date.
const UNILATERAL_EXIT_INTERVAL: Duration = Duration::from_mins(1);

const NO_DEADLINE_CONF_TARGET: u32 = 144;

pub struct UnilateralExitDeps {
    pub leaf_store: Arc<PostgresLeafStore>,
    pub unilateral_exit_store: Arc<PostgresUnilateralExitStore>,
    pub chain_repository: Arc<ChainRepository>,
    pub chain_tip: ChainTip,
    pub chain_client: Arc<dyn ChainClient + Send + Sync>,
    pub onchain: Arc<OnchainWallet<ChainRepository>>,
    pub blocks: Wakeup,
}

pub async fn run_unilateral_exit_loop(deps: UnilateralExitDeps, token: CancellationToken) {
    loop {
        if let Err(e) = broadcast_mature(&deps).await {
            error!("could not broadcast the exit transactions of the SSP's leaves: {e}");
        }
        tokio::select! {
            () = token.cancelled() => return,
            () = deps.blocks.waited() => {}
            () = tokio::time::sleep(UNILATERAL_EXIT_INTERVAL) => {}
        }
    }
}

fn blocks(sequence: Sequence) -> u32 {
    match sequence.to_relative_lock_time() {
        Some(relative::LockTime::Blocks(height)) => u32::from(height.value()),
        _ => 0,
    }
}

pub(crate) fn initial_timelock() -> u32 {
    blocks(initial_timelock_sequence().0)
}

/// The timelock of a new refund or node transaction is this many blocks below that
/// of the earlier transaction with the same input.
fn time_lock_interval() -> u32 {
    let initial = initial_timelock_sequence().0;
    next_sequence(initial).map_or(0, |(next, _)| blocks(initial).saturating_sub(blocks(next)))
}

/// The blocks in which a mature transaction can confirm while no other
/// transaction with the same input can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Deadline {
    blocks_left: u64,
    window: u64,
}

/// The timelock of the next transaction to mature with the same input as
/// `mature`: the direct transaction, which the operators' watchtower broadcasts,
/// or the earlier node or refund transaction. If the timelock of `mature` is
/// between zero and the initial timelock, the earlier transaction has a timelock
/// one time lock interval higher. Whoever has that transaction can exit the leaf
/// unilaterally with it.
fn next_timelock(mature: &MatureTransaction) -> Option<u32> {
    let replaced = (mature.timelock > 0 && mature.timelock < initial_timelock())
        .then(|| mature.timelock.saturating_add(time_lock_interval()));
    [mature.direct_timelock, replaced]
        .into_iter()
        .flatten()
        .filter(|timelock| *timelock > mature.timelock)
        .min()
}

fn deadline(mature: &MatureTransaction, tip_height: u64) -> Option<Deadline> {
    let next = next_timelock(mature)?;
    Some(Deadline {
        blocks_left: mature
            .input_confirmation_height
            .saturating_add(u64::from(next))
            .saturating_sub(tip_height.saturating_add(1)),
        window: u64::from(next.saturating_sub(mature.timelock)),
    })
}

fn confirmation_target(deadline: Option<Deadline>) -> u32 {
    deadline.map_or(NO_DEADLINE_CONF_TARGET, |deadline| {
        u32::try_from(deadline.blocks_left)
            .unwrap_or(NO_DEADLINE_CONF_TARGET)
            .clamp(1, NO_DEADLINE_CONF_TARGET)
    })
}

/// A fee estimate is no guarantee, and the fewer blocks are left, the more certain
/// the confirmation has to be. So the SSP raises the estimate as the blocks run
/// out, up to double the estimate when none are left.
fn projected(estimate: FeeRate, deadline: Option<Deadline>) -> FeeRate {
    let Some(deadline) = deadline else {
        return estimate;
    };
    let passed = deadline.window.saturating_sub(deadline.blocks_left);
    let estimate = estimate.to_sat_per_kwu();
    FeeRate::from_sat_per_kwu(
        estimate.saturating_add(
            estimate
                .saturating_mul(passed)
                .checked_div(deadline.window)
                .unwrap_or(0),
        ),
    )
}

async fn broadcast_mature(deps: &UnilateralExitDeps) -> Result<(), BoxError> {
    let Some(tip) = deps.chain_tip.stored() else {
        return Ok(());
    };
    // The leaf store uses the chain record to decide which transactions are
    // mature. While the record is at another block than bitcoind, a transaction
    // that the store treats as unconfirmed may have confirmed already.
    if deps.chain_client.get_best_block_hash().await? != tip.hash {
        return Ok(());
    }
    let unspent = deps.chain_repository.confirmed_unspent_outputs().await?;
    let mut mature: Vec<(MatureTransaction, Option<Deadline>)> = deps
        .leaf_store
        .mature_transactions(&unspent, tip.height)
        .await?
        .into_iter()
        .map(|mature| {
            let deadline = deadline(&mature, tip.height);
            (mature, deadline)
        })
        .collect();
    // The SSP funds the CPFP children of the transactions with the fewest blocks
    // left first, in case the wallet does not have outputs for all of them.
    mature.sort_by_key(|(mature, deadline)| {
        let blocks_left = deadline.map_or(u64::MAX, |deadline| deadline.blocks_left);
        (blocks_left, mature.transaction.compute_txid())
    });

    let parents: HashSet<Txid> = mature
        .iter()
        .map(|(mature, _)| mature.transaction.compute_txid())
        .collect();
    let children = settle_cpfp_children(
        &deps.unilateral_exit_store,
        &deps.chain_repository,
        &parents,
        tip.height,
    )
    .await?;
    let mut estimates = HashMap::new();
    for (mature, deadline) in &mature {
        let stored = children.get(&mature.transaction.compute_txid());
        // Not every error is a fault: bitcoind can refuse the package when it
        // already has the transaction with another CPFP child.
        if let Err(e) = broadcast(deps, mature, *deadline, stored, &mut estimates).await {
            warn!(leaves = ?mature.leaves, "could not broadcast an exit transaction of a leaf: {e}");
        }
    }
    Ok(())
}

/// The stored CPFP children to broadcast again, by the transaction each is the
/// CPFP child of. The function deletes every other unconfirmed CPFP child, so
/// that the wallet no longer keeps its inputs out of coin selection. It also
/// deletes every CPFP child with [`CONFLICT_CONFIRMATIONS`] confirmations.
async fn settle_cpfp_children(
    unilateral_exit_store: &PostgresUnilateralExitStore,
    chain_repository: &ChainRepository,
    mature: &HashSet<Txid>,
    tip_height: u64,
) -> Result<HashMap<Txid, Transaction>, BoxError> {
    let stored = unilateral_exit_store.cpfp_children().await?;
    if stored.is_empty() {
        return Ok(HashMap::new());
    }
    let inputs: Vec<OutPoint> = stored
        .iter()
        .flat_map(StoredCpfpChild::wallet_inputs)
        .collect();
    let txids: Vec<Txid> = stored
        .iter()
        .map(|child| child.child.compute_txid())
        .chain(inputs.iter().map(|input| input.txid))
        .collect();
    let heights = chain_repository.tx_heights(&txids).await?;
    let spenders = chain_repository.get_spenders(&inputs).await?;

    let mut to_broadcast = HashMap::new();
    let mut deleted = Vec::new();
    for child in stored {
        let txid = child.child.compute_txid();
        if let Some(height) = heights.get(&txid) {
            let confirmations = tip_height.saturating_add(1).saturating_sub(*height);
            if confirmations >= CONFLICT_CONFIRMATIONS.cast_unsigned() {
                deleted.push(txid);
            }
            continue;
        }
        let inputs = child.wallet_inputs();
        let input_left_chain = inputs
            .iter()
            .any(|input| !heights.contains_key(&input.txid));
        let conflicted = spenders
            .iter()
            .any(|spender| spender.txid != txid && inputs.contains(&spender.outpoint));
        if input_left_chain || conflicted || !mature.contains(&child.parent) {
            info!(txid = %child.parent, child_txid = %txid, "the CPFP child of an exit transaction can no longer confirm, so the wallet no longer keeps its inputs out of coin selection");
            deleted.push(txid);
        } else {
            to_broadcast.insert(child.parent, child.child);
        }
    }
    unilateral_exit_store.delete_cpfp_children(&deleted).await?;
    Ok(to_broadcast)
}

async fn fee_rate(
    chain_client: &(dyn ChainClient + Send + Sync),
    estimates: &mut HashMap<u32, FeeRate>,
    deadline: Option<Deadline>,
) -> Result<FeeRate, BoxError> {
    let target = confirmation_target(deadline);
    let estimate = if let Some(estimate) = estimates.get(&target) {
        *estimate
    } else {
        let estimate = chain_client
            .estimate_fee_rate(target)
            .await?
            .max(fees::MIN_FEE_RATE);
        estimates.insert(target, estimate);
        estimate
    };
    Ok(projected(estimate, deadline))
}

/// Broadcasts `mature` with the CPFP child stored for it, so that the SSP reuses
/// the wallet inputs from one pass to the next.
async fn broadcast(
    deps: &UnilateralExitDeps,
    mature: &MatureTransaction,
    deadline: Option<Deadline>,
    stored: Option<&Transaction>,
    estimates: &mut HashMap<u32, FeeRate>,
) -> Result<(), BoxError> {
    let txid = mature.transaction.compute_txid();
    let rate = fee_rate(deps.chain_client.as_ref(), estimates, deadline).await?;
    let child = if let Some(stored) = stored {
        match replacement(deps, mature, deadline, stored, rate).await {
            Ok(Some(child)) => child,
            Ok(None) => stored.clone(),
            Err(e) => {
                warn!(%txid, "could not raise the fee of an exit transaction of a leaf: {e}");
                stored.clone()
            }
        }
    } else {
        if !worth_unilateral_exit(mature.value, &mature.remaining, rate) {
            debug!(leaves = ?mature.leaves, value = mature.value, %rate, "leaves are not worth exiting unilaterally at the current fee rate");
            return Ok(());
        }
        let (child, held) = fund_cpfp_child(deps, &mature.transaction, rate).await?;
        deps.unilateral_exit_store
            .set_cpfp_child(&txid, &child)
            .await?;
        drop(held);
        info!(leaves = ?mature.leaves, %txid, child_txid = %child.compute_txid(), %rate, ?deadline, "broadcasting an exit transaction of a leaf");
        child
    };
    let child_txid = child.compute_txid();
    match deps
        .chain_client
        .broadcast_package(&[mature.transaction.clone(), child])
        .await
    {
        Ok(()) | Err(BroadcastError::AlreadyKnown) => Ok(()),
        Err(BroadcastError::UnknownError(reason)) if !refused_for_its_fee(&reason) => {
            // bitcoind will not accept this CPFP child at any fee, so the SSP
            // deletes it and builds another in the next pass.
            deps.unilateral_exit_store
                .delete_cpfp_children(&[child_txid])
                .await?;
            Err(format!("bitcoind refused the CPFP child {child_txid}: {reason}").into())
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether bitcoind refused a transaction for its fee. bitcoind can accept the
/// transaction later: with a CPFP child that has a higher fee, or once its mempool
/// has room.
fn refused_for_its_fee(reason: &str) -> bool {
    [
        "insufficient fee",
        "min relay fee not met",
        "mempool min fee not met",
        "package-fee-too-low",
        "mempool full",
    ]
    .iter()
    .any(|fee_reason| reason.contains(fee_reason))
}

/// The replacement for `stored` has every wallet input of `stored` among its
/// inputs, so the two CPFP children conflict on all of them.
async fn replacement(
    deps: &UnilateralExitDeps,
    mature: &MatureTransaction,
    deadline: Option<Deadline>,
    stored: &Transaction,
    rate: FeeRate,
) -> Result<Option<Transaction>, BoxError> {
    let parent = &mature.transaction;
    let parent_txid = parent.compute_txid();
    let outpoints: Vec<OutPoint> = stored
        .input
        .iter()
        .map(|input| input.previous_output)
        .filter(|outpoint| outpoint.txid != parent_txid)
        .collect();
    let mut coins = deps.onchain.outputs_at(&outpoints).await?;
    if coins.len() != outpoints.len() {
        return Err("the wallet does not have some of the stored CPFP child's inputs".into());
    }
    coins.sort_by_key(|coin| outpoints.iter().position(|o| *o == coin.outpoint));
    let coin_sats: u64 = coins.iter().map(|coin| coin.value).sum();
    let paid = coin_sats.saturating_sub(stored.output.iter().map(|o| o.value.to_sat()).sum());
    let paid_rate = rate_paid(paid, package_weight(parent, coins.len()));
    if !bump_due(paid_rate, rate) || !worth_unilateral_exit(mature.value, &mature.remaining, rate) {
        return Ok(None);
    }

    let earlier = ReplacedChild {
        fee_sats: paid,
        weight: stored.weight(),
    };
    let reused = coins.len();
    let fee = |inputs: usize| {
        let weight = cpfp_child_weight(inputs);
        bump_fee(rate, parent.weight(), 0, weight, Some(earlier))
    };
    let short = |extra: usize| {
        fee(reused.saturating_add(extra))
            .saturating_add(fees::P2TR_DUST_SATS)
            .saturating_sub(coin_sats)
    };
    let held = if short(0) == 0 {
        None
    } else {
        let most = max_cpfp_child_inputs().saturating_sub(reused);
        let (extra, held) = deps.onchain.select_at_most(most, &short).await?;
        coins.extend(extra);
        Some(held)
    };
    let child = signed_cpfp_child(deps, parent, &coins, fee(coins.len())).await?;
    deps.unilateral_exit_store
        .replace_cpfp_child(&parent_txid, &stored.compute_txid(), &child)
        .await?;
    drop(held);
    info!(leaves = ?mature.leaves, txid = %parent_txid, child_txid = %child.compute_txid(), %paid_rate, %rate, ?deadline, "raised the fee of an exit transaction of a leaf");
    Ok(Some(child))
}

fn worth_unilateral_exit(value: u64, txs: &[Transaction], rate: FeeRate) -> bool {
    let cost = txs
        .iter()
        .map(|tx| cpfp_child_fee(tx, 1, rate))
        .fold(0, u64::saturating_add);
    value >= fees::P2TR_DUST_SATS && value > cost
}

fn cpfp_child_fee(parent: &Transaction, inputs: usize, rate: FeeRate) -> u64 {
    let weight = cpfp_child_weight(inputs);
    bump_fee(rate, parent.weight(), 0, weight, None)
}

fn package_weight(parent: &Transaction, inputs: usize) -> Weight {
    parent
        .weight()
        .checked_add(cpfp_child_weight(inputs))
        .unwrap_or(Weight::MAX)
}

fn rate_paid(fee: u64, weight: Weight) -> FeeRate {
    FeeRate::from_sat_per_kwu(
        fee.saturating_mul(1000)
            .checked_div(weight.to_wu())
            .unwrap_or(u64::MAX),
    )
}

async fn fund_cpfp_child(
    deps: &UnilateralExitDeps,
    parent: &Transaction,
    rate: FeeRate,
) -> Result<(Transaction, HeldCoins), BoxError> {
    let need =
        |inputs: usize| cpfp_child_fee(parent, inputs, rate).saturating_add(fees::P2TR_DUST_SATS);
    let (coins, held) = deps
        .onchain
        .select_at_most(max_cpfp_child_inputs(), &need)
        .await?;
    let fee = cpfp_child_fee(parent, coins.len(), rate);
    Ok((signed_cpfp_child(deps, parent, &coins, fee).await?, held))
}

async fn signed_cpfp_child(
    deps: &UnilateralExitDeps,
    parent: &Transaction,
    coins: &[Utxo],
    fee_sats: u64,
) -> Result<Transaction, BoxError> {
    let keys = deps.onchain.keys_for(coins).await?;
    Ok(tx_builder::build_cpfp_child(
        parent,
        coins,
        fee_sats,
        &|address| tx_builder::key_for(&keys, address),
    )?)
}

#[cfg(test)]
mod tests;
