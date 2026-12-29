//! Checking the leaves of a transfer to the SSP before the SSP provides a
//! service for it.
//!
//! The SSP reads what it has stored first. The leaf store has the exit chains of
//! the SSP's own leaves, and of each leaf the SSP has verified before. The spend
//! check records in the chain record whether the inputs on those chains are
//! spent. The SSP queries the coordinator only for a leaf whose exit chain the
//! store does not have. It queries bitcoind only when the chain record does not
//! have what the check needs.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{Message, Secp256k1, XOnlyPublicKey, schnorr};
use bitcoin::sighash::{Prevouts, SighashCache, TapSighashType};
use bitcoin::{OutPoint, Transaction, TxOut, Txid};
use spark::operator::OperatorPool;
use spark::services::{Transfer, csv_timelock};
use spark::tree::{LeafPedigree, TreeNode};
use tracing::warn;

use crate::chain::spend_check::MAX_OUTPUTS_PER_QUERY;
use crate::chain::{
    CallQueue, ChainError, ChainTip, Synced, TransactionConfirmations, UnspentOutput,
};
use crate::leaves::{AncestorsError, with_ancestors};
use crate::operator_rpc::NodeQuery;
use crate::pool::unilateral_exit::initial_timelock;
use crate::postgresql::{
    ChainRepository, ChainTransaction, ExitChainStep, PostgresLeafStore, StoredChains, exit_chain,
    exiting_steps, refund_step,
};

#[derive(Debug, thiserror::Error)]
pub enum IncomingLeafError {
    #[error("{0}")]
    Refused(String),

    /// The SSP could not check the leaves. Its log has the reason.
    #[error("the SSP could not serve the request")]
    Unavailable,
}

fn refused(leaf: &TreeNode, why: &str) -> IncomingLeafError {
    IncomingLeafError::Refused(format!("leaf {} {why}", leaf.id))
}

fn unavailable(why: impl std::fmt::Display) -> IncomingLeafError {
    warn!("could not check a transfer's leaves: {why}");
    IncomingLeafError::Unavailable
}

#[async_trait::async_trait]
pub trait Ancestors: Send + Sync {
    /// Returns each of `leaves` with every node above it up to its tree's root.
    async fn of(&self, leaves: &[TreeNode]) -> Result<Vec<LeafPedigree>, AncestorsError>;
}

pub struct CoordinatorAncestors {
    pub operator_pool: Arc<OperatorPool>,
    pub network: spark::Network,
}

#[async_trait::async_trait]
impl Ancestors for CoordinatorAncestors {
    async fn of(&self, leaves: &[TreeNode]) -> Result<Vec<LeafPedigree>, AncestorsError> {
        with_ancestors(
            &self.operator_pool,
            self.network,
            leaves,
            NodeQuery::Internal,
        )
        .await
    }
}

/// The SSP accepts a leaf that it could exit unilaterally, provided the
/// operators sign no other transaction that has the tree's funding output, or
/// an output on the leaf's exit chain, as its input.
pub struct IncomingLeafCheck {
    pub leaf_store: Arc<PostgresLeafStore>,
    pub chain_repository: Arc<ChainRepository>,
    pub chain_tip: ChainTip,
    pub ancestors: Arc<dyn Ancestors>,
    pub call_queue: Arc<CallQueue>,
    pub synced: Synced,
    /// The number of confirmations the SSP requires of a tree's funding output.
    pub confirmations: u64,
    /// How long the SSP waits for the bitcoind calls of one check.
    pub timeout: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Spent {
    by: Txid,
    /// `None` while the spender is in the mempool.
    height: Option<u64>,
}

struct ExitChain<'a> {
    leaf: &'a TreeNode,
    /// The leaf's refund first, then each node transaction up to the root's.
    steps: Vec<ExitChainStep>,
    /// The ids of the node transactions, from the leaf's up to the root's.
    transactions: Vec<Txid>,
}

impl ExitChain<'_> {
    fn funding(&self) -> Result<OutPoint, IncomingLeafError> {
        self.steps
            .last()
            .filter(|_| self.steps.len() > 1)
            .map(|root| root.spends)
            .ok_or_else(|| refused(self.leaf, "is in a tree whose root has no input"))
    }

    fn root(&self) -> Option<Txid> {
        self.transactions.last().copied()
    }
}

/// What bitcoind reported for a tree's funding output and, when that output is
/// spent or missing, for the outputs on the exit chains below it.
struct FundingOutputResult {
    unspent: Option<UnspentOutput>,
    spends: HashMap<OutPoint, Spent>,
}

impl IncomingLeafCheck {
    pub async fn check(&self, transfer: &Transfer) -> Result<(), IncomingLeafError> {
        let leaves: Vec<&TreeNode> = transfer.leaves.iter().map(|l| &l.leaf).collect();
        self.check_leaves(&leaves).await
    }

    async fn check_leaves(&self, leaves: &[&TreeNode]) -> Result<(), IncomingLeafError> {
        if !self.synced.is_synced() {
            return Err(unavailable("the chain record is not at bitcoind's tip"));
        }
        let node_txids: Vec<Txid> = leaves
            .iter()
            .map(|leaf| leaf.node_tx.compute_txid())
            .collect();
        let stored = self
            .leaf_store
            .stored_chains(&node_txids)
            .await
            .map_err(unavailable)?;
        let tip_height = self.tip_height();

        let mut unresolved: Vec<ExitChain<'_>> = Vec::new();
        let mut not_stored: Vec<TreeNode> = Vec::new();
        for (leaf, node_txid) in leaves.iter().zip(&node_txids) {
            let Some(transactions) = stored.chains.get(node_txid) else {
                not_stored.push((*leaf).clone());
                continue;
            };
            check_refund(leaf)?;
            let chain = ExitChain::stored(leaf, transactions);
            if !resolved_by_record(&chain, &stored, tip_height, self.confirmations)? {
                unresolved.push(chain);
            }
        }
        if unresolved.is_empty() && not_stored.is_empty() {
            return Ok(());
        }
        self.check_unresolved(unresolved, &not_stored).await
    }

    fn tip_height(&self) -> u64 {
        self.chain_tip.record().map_or(0, |tip| tip.height)
    }

    async fn check_unresolved(
        &self,
        stored: Vec<ExitChain<'_>>,
        not_stored: &[TreeNode],
    ) -> Result<(), IncomingLeafError> {
        let pedigrees = self.verified_pedigrees(not_stored).await?;
        let reported: Vec<ExitChain<'_>> = pedigrees.iter().map(ExitChain::of).collect();
        let roots: Vec<Txid> = reported.iter().filter_map(ExitChain::root).collect();
        let stored_roots = self
            .leaf_store
            .stored_chains(&roots)
            .await
            .map_err(unavailable)?;
        let tip_height = self.tip_height();
        let (resolved, to_query) = funding_outputs(&stored, &reported, &stored_roots, tip_height)?;

        let chains = || stored.iter().chain(&reported);
        let querying = self.query_bitcoind(&to_query, chains());
        let results = match tokio::time::timeout(self.timeout, querying).await {
            Ok(Ok(results)) => results,
            Ok(Err(e)) => return Err(unavailable(e)),
            Err(_) => return Err(unavailable("bitcoind returned no result in time")),
        };

        // The store has only transactions with a valid signature, so the SSP
        // verifies the root of a reported exit chain only when the store does
        // not have that root.
        let roots = stored.iter().map(|_| None).chain(pedigrees.iter().map(|p| {
            Some(p.ancestors.last().unwrap_or(&p.leaf)).filter(|root| {
                !stored_roots
                    .chains
                    .contains_key(&root.node_tx.compute_txid())
            })
        }));
        let unspent = HashMap::new();
        for (chain, unverified_root) in chains().zip(roots) {
            let funding = chain.funding()?;
            if let Some(confirmations) = resolved.get(&funding) {
                let confirmations = Some(*confirmations);
                validate(
                    chain,
                    &unspent,
                    confirmations,
                    tip_height,
                    self.confirmations,
                )?;
                continue;
            }
            let Some(result) = results.get(&funding) else {
                return Err(unavailable("bitcoind was not queried for a funding output"));
            };
            validate_with_bitcoind(
                chain,
                unverified_root,
                result,
                tip_height,
                self.confirmations,
            )?;
        }
        self.keep(&pedigrees, &results).await
    }

    async fn verified_pedigrees(
        &self,
        leaves: &[TreeNode],
    ) -> Result<Vec<LeafPedigree>, IncomingLeafError> {
        if leaves.is_empty() {
            return Ok(Vec::new());
        }
        let pedigrees = match self.ancestors.of(leaves).await {
            Ok(pedigrees) => pedigrees,
            Err(e @ AncestorsError::MissingAncestors(_)) => {
                return Err(IncomingLeafError::Refused(e.to_string()));
            }
            Err(e @ AncestorsError::Query(_)) => return Err(unavailable(e)),
        };
        if pedigrees.len() != leaves.len() {
            return Err(IncomingLeafError::Refused(
                "the operators do not report every leaf of the transfer".to_string(),
            ));
        }
        for pedigree in &pedigrees {
            verify_pedigree(pedigree)?;
        }
        Ok(pedigrees)
    }

    /// Stores the exit chains the SSP verified, and the block of each funding
    /// transaction that bitcoind reported as confirmed, so that the SSP can
    /// check a leaf below them later without a call.
    async fn keep(
        &self,
        pedigrees: &[LeafPedigree],
        results: &HashMap<OutPoint, FundingOutputResult>,
    ) -> Result<(), IncomingLeafError> {
        if !pedigrees.is_empty() {
            self.leaf_store
                .store_nodes(pedigrees)
                .await
                .map_err(unavailable)?;
        }
        let confirmed: Vec<TransactionConfirmations> = results
            .iter()
            .filter_map(|(funding, result)| {
                let output = result.unspent.as_ref()?;
                Some(TransactionConfirmations {
                    txid: funding.txid,
                    best_block: output.best_block,
                    confirmations: output.confirmations,
                })
            })
            .collect();
        if let Err(e) = self.chain_repository.record_tx_blocks(&confirmed).await {
            warn!("could not record the blocks of funding transactions: {e}");
        }
        Ok(())
    }

    async fn query_bitcoind<'a, 'b: 'a>(
        &self,
        funding: &[OutPoint],
        chains: impl Iterator<Item = &'a ExitChain<'b>> + Clone,
    ) -> Result<HashMap<OutPoint, FundingOutputResult>, ChainError> {
        let mut results = HashMap::with_capacity(funding.len());
        for output in funding {
            let unspent = self.call_queue.unspent_output(output).await?;
            let mut spends = HashMap::new();
            if unspent.is_none() {
                let below: HashSet<OutPoint> = chains
                    .clone()
                    .filter(|chain| chain.funding().is_ok_and(|funding| funding == *output))
                    .flat_map(|chain| chain.steps.iter().map(|step| step.spends))
                    .collect();
                let below: Vec<OutPoint> = below.into_iter().collect();
                for chunk in below.chunks(MAX_OUTPUTS_PER_QUERY as usize) {
                    for spend in self.call_queue.get_spends(chunk).await? {
                        spends.insert(
                            spend.outpoint,
                            Spent {
                                by: spend.spender,
                                height: spend.block.map(|block| block.height),
                            },
                        );
                    }
                }
            }
            results.insert(*output, FundingOutputResult { unspent, spends });
        }
        Ok(results)
    }
}

impl<'a> ExitChain<'a> {
    fn stored(leaf: &'a TreeNode, transactions: &[ChainTransaction]) -> Self {
        let mut steps = vec![refund_step(leaf)];
        steps.extend(transactions.iter().map(|transaction| transaction.step));
        Self {
            leaf,
            steps,
            transactions: transactions.iter().map(|t| t.txid).collect(),
        }
    }

    fn of(pedigree: &'a LeafPedigree) -> Self {
        Self {
            leaf: &pedigree.leaf,
            steps: exit_chain(pedigree),
            transactions: std::iter::once(&pedigree.leaf)
                .chain(&pedigree.ancestors)
                .map(|node| node.node_tx.compute_txid())
                .collect(),
        }
    }
}

/// Splits the funding outputs of `stored` and `reported` into those the SSP
/// resolves from the chain record, each with its confirmations, and those it
/// has to query bitcoind for. The SSP could not resolve any chain of `stored`
/// from the chain record.
///
/// A reported exit chain can end in a root the store has, for example when
/// someone renewed the leaf. When the chain record has that tree's funding
/// output as confirmed and unspent, no transaction below that output can be on
/// chain, so the SSP needs no call to bitcoind for that tree.
fn funding_outputs(
    stored: &[ExitChain<'_>],
    reported: &[ExitChain<'_>],
    stored_roots: &StoredChains,
    tip_height: u64,
) -> Result<(HashMap<OutPoint, u64>, Vec<OutPoint>), IncomingLeafError> {
    let mut resolved: HashMap<OutPoint, u64> = HashMap::new();
    let mut to_query: Vec<OutPoint> = Vec::new();
    for chain in stored {
        let funding = chain.funding()?;
        if !to_query.contains(&funding) {
            to_query.push(funding);
        }
    }
    for chain in reported {
        let funding = chain.funding()?;
        if resolved.contains_key(&funding) || to_query.contains(&funding) {
            continue;
        }
        let root_stored = chain
            .root()
            .is_some_and(|root| stored_roots.chains.contains_key(&root));
        match unspent_funding(funding, stored_roots, tip_height).filter(|_| root_stored) {
            Some(confirmations) => {
                resolved.insert(funding, confirmations);
            }
            None => to_query.push(funding),
        }
    }
    Ok((resolved, to_query))
}

/// `unverified_root` is the root when the SSP has no valid signature for it
/// yet. A root that is in a block needs no signature check, because a block
/// contains only valid transactions.
fn validate_with_bitcoind(
    chain: &ExitChain<'_>,
    unverified_root: Option<&TreeNode>,
    result: &FundingOutputResult,
    tip_height: u64,
    confirmations: u64,
) -> Result<(), IncomingLeafError> {
    if let (Some(root), Some(output)) = (unverified_root, &result.unspent)
        && !is_signed_for(&root.node_tx, &output.tx_out)
    {
        return Err(refused(
            chain.leaf,
            "is in a tree whose root has no valid signature",
        ));
    }
    let funding_confirmations = result.unspent.as_ref().map(|output| output.confirmations);
    validate(
        chain,
        &result.spends,
        funding_confirmations,
        tip_height,
        confirmations,
    )
}

/// Returns the confirmations of `funding` when the chain record has it as
/// confirmed and unspent. The chain record watches the funding output of each
/// tree whose root the store has, so the spend check records whether such an
/// output is spent. The record has the funding transaction's block for a tree
/// the SSP made itself, or one the SSP queried bitcoind for before.
fn unspent_funding(funding: OutPoint, stored: &StoredChains, tip_height: u64) -> Option<u64> {
    if stored.states.unchecked.contains(&funding) || stored.states.spent.contains_key(&funding) {
        return None;
    }
    let height = stored.funding_heights.get(&funding.txid)?;
    Some(tip_height.saturating_add(1).saturating_sub(*height))
}

/// Validates a leaf whose exit chain the store has, by the chain record alone.
/// The SSP has a valid signature for each node transaction on that chain.
/// Returns `false` when the spend check has yet to query bitcoind for an output
/// on the chain, or when the record has no block for the tree's funding
/// transaction.
fn resolved_by_record(
    chain: &ExitChain<'_>,
    stored: &StoredChains,
    tip_height: u64,
    confirmations: u64,
) -> Result<bool, IncomingLeafError> {
    if chain
        .steps
        .iter()
        .any(|step| stored.states.unchecked.contains(&step.spends))
    {
        return Ok(false);
    }
    let spends: HashMap<OutPoint, Spent> = chain
        .steps
        .iter()
        .filter_map(|step| stored.states.spent.get(&step.spends))
        .map(|spender| {
            (
                spender.outpoint,
                Spent {
                    by: spender.txid,
                    height: Some(spender.block_height),
                },
            )
        })
        .collect();
    let funding = chain.funding()?;
    let funding_confirmations = if spends.contains_key(&funding) {
        None
    } else {
        let Some(confirmations) = unspent_funding(funding, stored, tip_height) else {
            return Ok(false);
        };
        Some(confirmations)
    };
    validate(
        chain,
        &spends,
        funding_confirmations,
        tip_height,
        confirmations,
    )?;
    Ok(true)
}

/// The SSP signs its own refund at the timelock of the refund in the transfer.
/// That timelock has to be in blocks and at most the initial timelock: with a
/// higher one, the SSP would wait longer than the initial timelock before it
/// could exit the leaf unilaterally. A refund that needs renewal is no reason
/// to refuse the leaf: the SSP renews the leaves of its pool.
fn check_refund(leaf: &TreeNode) -> Result<(), IncomingLeafError> {
    let refund = leaf
        .refund_tx
        .as_ref()
        .ok_or_else(|| refused(leaf, "has no refund"))?;
    if !has_valid_timelock(refund) {
        return Err(refused(
            leaf,
            "has a transaction whose timelock is not in blocks or is above the initial timelock",
        ));
    }
    Ok(())
}

/// This function does not verify the root's signature. Verifying it needs the
/// funding output, and only the chain has that output.
fn verify_pedigree(pedigree: &LeafPedigree) -> Result<(), IncomingLeafError> {
    let leaf = &pedigree.leaf;
    let nodes: Vec<&TreeNode> = std::iter::once(leaf).chain(&pedigree.ancestors).collect();
    for pair in nodes.windows(2) {
        let (Some(node), Some(parent)) = (pair.first(), pair.get(1)) else {
            continue;
        };
        let spent = spent_output(node, parent)
            .ok_or_else(|| refused(leaf, "has a node whose input is no output of its parent"))?;
        if !is_signed_for(&node.node_tx, spent) {
            return Err(refused(
                leaf,
                "has a node transaction without a valid signature",
            ));
        }
    }
    check_refund(leaf)?;
    if !nodes.iter().all(|node| has_valid_timelock(&node.node_tx)) {
        return Err(refused(
            leaf,
            "has a transaction whose timelock is not in blocks or is above the initial timelock",
        ));
    }
    Ok(())
}

fn spent_output<'a>(node: &TreeNode, parent: &'a TreeNode) -> Option<&'a TxOut> {
    node.node_tx
        .input
        .first()
        .filter(|input| input.previous_output.txid == parent.node_tx.compute_txid())
        .and_then(|input| {
            parent
                .node_tx
                .output
                .get(input.previous_output.vout as usize)
        })
}

/// Fails unless the SSP has a valid signature for every node transaction of
/// `pedigree`. The SSP has one for each transaction in `stored`, the ones the
/// store has, and verifies any other against the output above it. The root has
/// to be in `stored`, because only the chain has the output above the root.
pub(crate) fn verify_claimed(
    pedigree: &LeafPedigree,
    stored: &HashSet<Txid>,
) -> Result<(), String> {
    let leaf = &pedigree.leaf;
    let nodes: Vec<&TreeNode> = std::iter::once(leaf).chain(&pedigree.ancestors).collect();
    for pair in nodes.windows(2) {
        let (Some(node), Some(parent)) = (pair.first(), pair.get(1)) else {
            continue;
        };
        if stored.contains(&node.node_tx.compute_txid()) {
            continue;
        }
        if !spent_output(node, parent).is_some_and(|spent| is_signed_for(&node.node_tx, spent)) {
            return Err(format!(
                "leaf {} has a node transaction without a valid signature",
                leaf.id
            ));
        }
    }
    let root = nodes.last().copied().unwrap_or(leaf);
    if !stored.contains(&root.node_tx.compute_txid()) {
        return Err(format!(
            "the SSP has not checked the root of the tree of leaf {}",
            leaf.id
        ));
    }
    Ok(())
}

/// `spends` has the spend of each spent output on the exit chain.
/// `funding_confirmations` is the number of confirmations of the tree's funding
/// output while that output is unspent.
fn validate(
    chain: &ExitChain<'_>,
    spends: &HashMap<OutPoint, Spent>,
    funding_confirmations: Option<u64>,
    tip_height: u64,
    confirmations: u64,
) -> Result<(), IncomingLeafError> {
    let leaf = chain.leaf;
    if exiting_steps(&chain.steps).any(|step| spends.contains_key(&step.spends)) {
        return Err(refused(leaf, "is exiting"));
    }
    for step in &chain.steps {
        if let Some(spent) = spends.get(&step.spends)
            && !chain.transactions.contains(&spent.by)
        {
            return Err(refused(
                leaf,
                "is below an output that a conflicting transaction spends",
            ));
        }
    }

    let funding = chain.funding()?;
    let funding_confirmations = match (spends.get(&funding), funding_confirmations) {
        // The root is the spend of the funding output, so the funding
        // transaction has at least as many confirmations as the root. The SSP
        // uses the root's confirmations for the funding output.
        (Some(spent), _) => spent.height.map_or(0, |height| {
            tip_height.saturating_add(1).saturating_sub(height)
        }),
        (None, Some(funding_confirmations)) => funding_confirmations,
        (None, None) => {
            return Err(refused(
                leaf,
                "is in a tree whose funding output is not on chain",
            ));
        }
    };
    if funding_confirmations < confirmations {
        return Err(refused(
            leaf,
            "is in a tree whose funding output has too few confirmations",
        ));
    }
    Ok(())
}

fn has_valid_timelock(transaction: &Transaction) -> bool {
    let in_blocks = transaction
        .input
        .first()
        .is_some_and(|input| input.sequence.is_height_locked());
    in_blocks && csv_timelock(transaction).unwrap_or(0) <= initial_timelock()
}

fn is_signed_for(transaction: &Transaction, spent: &TxOut) -> bool {
    if !spent.script_pubkey.is_p2tr() || transaction.input.len() != 1 {
        return false;
    }
    let signed = || {
        let key = XOnlyPublicKey::from_slice(spent.script_pubkey.as_bytes().get(2..)?).ok()?;
        let witness = transaction.input.first()?.witness.nth(0)?;
        let signature = schnorr::Signature::from_slice(witness).ok()?;
        let sighash = SighashCache::new(transaction)
            .taproot_key_spend_signature_hash(
                0,
                &Prevouts::All(std::slice::from_ref(spent)),
                TapSighashType::Default,
            )
            .ok()?;
        Secp256k1::verification_only()
            .verify_schnorr(
                &signature,
                &Message::from_digest(*sighash.as_byte_array()),
                &key,
            )
            .ok()
    };
    signed().is_some()
}

#[cfg(test)]
mod tests;
