use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use bitcoin::{
    Address, Amount, CompressedPublicKey, OutPoint, ScriptBuf, Transaction, TxOut, Txid,
    XOnlyPublicKey,
    consensus::encode::{deserialize_hex, serialize_hex},
    secp256k1::PublicKey,
};

use spark_wallet::{
    ConfirmedExitNode as WalletConfirmedExitNode, CpfpInput,
    ExitChainState as WalletExitChainState, ExitCheck, ExitCheckInput,
    ExitNodeConfirmation as WalletExitNodeConfirmation, ExitRefund as WalletExitRefund,
    ExitRefundState as WalletExitRefundState, ExitTxKind, ExitTxStatus, Observation, RefundSweep,
    RefundSweepLookup, TreeNode, TreeNodeId, UnilateralExitBuild, UnilateralExitSkipReason,
    UnilateralExitSkippedLeaf, check_exit_chain, is_ephemeral_anchor_output, leaf_refund_addresses,
    scan_exit_chain, scan_funding, scan_refund_sweeps,
};

use tracing::{debug, trace};

use crate::{
    ChainTransaction, LeafRecovery, Storage, UpdateLeafRecovery,
    chain::BitcoinChainService,
    error::SdkError,
    models::{
        ConfirmedExitNode, CpfpFundingKind, CpfpFundingStrategy, CpfpInput as ModelCpfpInput,
        ExitChainState as ModelExitChainState, ExitNodeConfirmation, ExitRefund, ExitRefundState,
        ExitTransactionStatus, PerBranchFunding, RecoverFundsLeaf, RecoveryFunding, RecoveryMethod,
        RecoveryTransaction, RecoveryTxKind, SkippedLeaf, SkippedLeafReason,
    },
    signer::CpfpSigner,
    utils::time::now_secs,
};

use super::{
    BreezSdk,
    chain_queries::{ChainQueries, batches},
    recover_funds::store_checks,
};

#[derive(Default)]
pub(super) struct UnilateralQuote {
    pub(super) leaves: Vec<RecoverFundsLeaf>,
    pub(super) skipped: Vec<SkippedLeaf>,
    pub(super) recoverable_value_sats: u64,
    pub(super) total_fee_sats: u64,
    pub(super) cpfp_fee_sats: u64,
    pub(super) fanout_fee_sats: u64,
    pub(super) refund_fee_sats: u64,
    pub(super) sweep_fee_sats: u64,
    pub(super) funding: Option<RecoveryFunding>,
    pub(super) exit_chain_state: ModelExitChainState,
}

#[derive(Default)]
pub(super) struct UnilateralBuild {
    pub(super) leaves: Vec<RecoverFundsLeaf>,
    pub(super) recoverable_value_sats: u64,
    pub(super) total_fee_sats: u64,
    pub(super) cpfp_fee_sats: u64,
    pub(super) fanout_fee_sats: u64,
    pub(super) refund_fee_sats: u64,
    pub(super) sweep_fee_sats: u64,
    pub(super) transactions: Vec<RecoveryTransaction>,
}

impl BreezSdk {
    /// Quotes a unilateral exit of the selected leaves: which would exit, the
    /// exact fee for the funding kind, and how much to fund. A leaf whose exit
    /// already finished is left out, and recorded as finished.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn quote_unilateral_exit(
        &self,
        destination: &Address,
        fee_rate_sat_per_vbyte: u64,
        funding_kind: Option<&CpfpFundingKind>,
        funding_strategy: CpfpFundingStrategy,
        selection: spark_wallet::ExitLeafSelection,
        not_unilateral: &HashSet<String>,
        stored: &HashMap<String, LeafRecovery>,
        queries: &mut ChainQueries,
    ) -> Result<UnilateralQuote, SdkError> {
        let dest_script_len = destination.script_pubkey().len();
        // Without a funding kind no CPFP child is quoted, so these are not used.
        let (input_weight, output_script) = match funding_kind {
            Some(kind) => funding_kind_params(kind)?,
            None => (0, ScriptBuf::new()),
        };
        let mut context = self
            .spark_wallet
            .load_selected_exit_context(selection)
            .await?;
        let swept = leaves_with_stored_sweep(&context.leaf_ids, stored);
        // The chain walk below drops them as well, but only while the chain can
        // be read.
        context
            .leaf_ids
            .retain(|leaf_id| !not_unilateral.contains(&leaf_id.to_string()));

        // Ask the chain what these leaves have already done before pricing them,
        // so a leaf part-way out is quoted on the work it has left rather than on
        // a fresh exit, and is not dropped as unprofitable over work already
        // paid for. Every lookup the tree needs happens here.
        let refund_addresses = leaf_refund_addresses(
            &context.tree_nodes,
            &context.leaf_ids,
            self.config.network.into(),
        );
        let (exit_chain_state, sweeps) = resolve_exit_chain_state(
            queries,
            &context.tree_nodes,
            &context.leaf_ids,
            &refund_addresses,
        )
        .await;
        self.store_sweeps(&sweeps, stored).await;
        // A leaf whose exit already finished is not exited again, whether named or
        // not; `exit_chain_state` still reports it as swept or stopped.
        let before = context.leaf_ids.clone();
        context.drop_finished_leaves(&exit_chain_state);
        let mut skipped = skipped_dropped_leaves(&before, &context, &exit_chain_state, stored);

        let quote = self.spark_wallet.quote_unilateral_exit(
            &context,
            sat_per_kw_from_vbyte(fee_rate_sat_per_vbyte),
            input_weight,
            output_script.len(),
            output_script.minimal_non_dust().to_sat(),
            funding_strategy.into(),
            dest_script_len,
            &exit_chain_state,
        )?;
        skipped.extend(quote.skipped_leaves.iter().map(skipped_by_planner));
        // No selected leaves is not an error: return an empty quote.
        let recoverable_value_sats = quote
            .selected_leaves
            .iter()
            .map(|l| l.value)
            .fold(0u64, u64::saturating_add);
        let leaves = quote
            .selected_leaves
            .iter()
            .map(|l| RecoverFundsLeaf {
                leaf_id: l.id.to_string(),
                value_sats: l.value,
                method: RecoveryMethod::Unilateral,
            })
            .collect();
        let per_branch: Vec<PerBranchFunding> = quote
            .per_branch_funding
            .into_iter()
            .map(|(id, funding_sats)| PerBranchFunding {
                leaf_id: id.to_string(),
                funding_sats,
            })
            .collect();
        if funding_kind.is_none() && !per_branch.is_empty() {
            return Err(SdkError::InvalidInput(
                "A funding kind is needed: a transaction of a unilateral exit in the selection \
                 has a CPFP child"
                    .to_string(),
            ));
        }

        debug!(
            selected_leaves = quote.selected_leaves.len(),
            recoverable_value_sats,
            total_fee_sat = quote.total_fee_sat,
            cpfp_fee_sat = quote.cpfp_fee_sat,
            fanout_fee_sat = quote.fanout_fee_sat,
            refund_fee_sat = quote.refund_fee_sat,
            sweep_fee_sat = quote.sweep_fee_sat,
            single_utxo_funding_sat = quote.single_utxo_funding_sat,
            branches = per_branch.len(),
            ?funding_strategy,
            "quote_unilateral_exit: quote ready"
        );

        Ok(UnilateralQuote {
            leaves,
            skipped,
            recoverable_value_sats,
            total_fee_sats: quote.total_fee_sat,
            cpfp_fee_sats: quote.cpfp_fee_sat,
            fanout_fee_sats: quote.fanout_fee_sat,
            refund_fee_sats: quote.refund_fee_sat,
            sweep_fee_sats: quote.sweep_fee_sat,
            funding: (!per_branch.is_empty()).then_some(RecoveryFunding {
                single_utxo_sats: quote.single_utxo_funding_sat,
                per_branch,
                strategy: funding_strategy,
            }),
            exit_chain_state: exit_chain_state_model(with_swept_refunds(exit_chain_state, swept)),
        })
    }

    /// Builds and signs a unilateral exit of exactly `leaf_ids` from the actual
    /// funding UTXOs, in topological broadcast order, without broadcasting.
    ///
    /// It reads on-chain state first: an already-confirmed fan-out or CPFP node
    /// is not rebuilt, and a leaf refund already on-chain (recognized by the
    /// leaf's refund address, so any refund variant counts) is swept directly.
    /// Re-running after partial progress therefore resumes rather than restarts.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn build_unilateral_exit(
        &self,
        destination: &Address,
        leaf_ids: Vec<TreeNodeId>,
        fee_rate_sat_per_vbyte: u64,
        funding_inputs: Vec<ModelCpfpInput>,
        single_utxo_funding_sats: u64,
        funding_strategy: CpfpFundingStrategy,
        exit_chain_state: &ModelExitChainState,
        signer: Option<&dyn CpfpSigner>,
        queries: &mut ChainQueries,
    ) -> Result<UnilateralBuild, SdkError> {
        let btc_network: bitcoin::Network = self.config.network.into();
        let dest_script_len = destination.script_pubkey().len();

        let supplied = funding_inputs
            .into_iter()
            .map(|i| i.into_funding_input(btc_network))
            .collect::<Result<Vec<_>, SdkError>>()?;
        let supplied_any = !supplied.is_empty();

        // A prior run spends the funding it was given, so what the caller hands
        // back may name outputs that are gone. Follow them to what they became
        // before planning, so the plan is made over what can actually be spent.
        let funding_inputs = resolve_funding(queries, supplied).await;
        // Followed to nothing: a previous run spent all of it. That is a
        // shortfall, not a malformed request.
        if supplied_any && funding_inputs.is_empty() {
            return Err(SdkError::insufficient_cpfp_funds(single_utxo_funding_sats));
        }
        let fee_rate_sat_per_kw = sat_per_kw_from_vbyte(fee_rate_sat_per_vbyte);
        let chain_state = exit_chain_state_from_model(exit_chain_state)?;
        let context = self
            .spark_wallet
            .load_exit_context(spark_wallet::ExitLeafSelection::Specific(leaf_ids))
            .await?;
        let prepared_exit = self.spark_wallet.prepare_unilateral_exit_plan(
            &context,
            fee_rate_sat_per_kw,
            funding_inputs,
            funding_strategy.into(),
            dest_script_len,
            &chain_state,
        )?;
        if prepared_exit.selected_leaves.is_empty() {
            debug!("build_unilateral_exit: plan selected no leaves, returning empty result");
            return Ok(UnilateralBuild::default());
        }
        trace!(
            selected_leaves = prepared_exit.selected_leaves.len(),
            tree_nodes = prepared_exit.tree_nodes.len(),
            has_fan_out = prepared_exit.fan_out_psbt.is_some(),
            "build_unilateral_exit: plan prepared"
        );

        let leaves: Vec<RecoverFundsLeaf> = prepared_exit
            .selected_leaves
            .iter()
            .map(|l| RecoverFundsLeaf {
                leaf_id: l.id.to_string(),
                value_sats: l.value,
                method: RecoveryMethod::Unilateral,
            })
            .collect();

        let build = self
            .spark_wallet
            .build_unilateral_exit(&prepared_exit, &chain_state, fee_rate_sat_per_kw)
            .await?;
        let recoverable_value_sats = build.recoverable_value_sat;
        let cpfp_fee_sats = build.cpfp_fee_sat;
        let fanout_fee_sats = build.fanout_fee_sat;
        let refund_fee_sats = build.refund_fee_sat;
        let build_fee_sats = cpfp_fee_sats
            .saturating_add(fanout_fee_sats)
            .saturating_add(refund_fee_sats);
        // Captured before the loop below consumes `build.branches`.
        let sweep_status = sweep_initial_status(&build);
        // The child of a refund without an anchor goes out with its refund, so
        // the sweep of the child's output waits on the refund.
        let refund_of_child: HashMap<Txid, Txid> = build
            .branches
            .iter()
            .flat_map(|branch| &branch.txs)
            .filter_map(|tx| Some((tx.cpfp_tx.as_ref()?.compute_txid(), tx.txid)))
            .collect();
        debug!(
            has_fan_out = build.fan_out.is_some(),
            branches = build.branches.len(),
            refund_outputs = build.refund_outputs.len(),
            cpfp_change_inputs = build.cpfp_change_inputs.len(),
            recoverable_value_sats,
            cpfp_fee_sats,
            fanout_fee_sats,
            refund_fee_sats,
            "build_unilateral_exit: build assembled, signing"
        );

        let mut transactions: Vec<RecoveryTransaction> = Vec::new();

        if let Some(fan_out) = build.fan_out {
            trace!(
                txid = %fan_out.txid,
                status = ?fan_out.status,
                needs_signing = fan_out.to_sign.is_some(),
                "build_unilateral_exit: fan-out"
            );
            let tx_hex = match fan_out.to_sign {
                Some(psbt) => sign_psbt_via(psbt, signer).await?,
                None => serialize_hex(&fan_out.base_tx),
            };
            transactions.push(RecoveryTransaction {
                kind: RecoveryTxKind::FanOut,
                node_id: None,
                txid: fan_out.txid.to_string(),
                tx_hex,
                cpfp_tx_hex: None,
                csv_timelock_blocks: fan_out.csv_timelock_blocks,
                depends_on: fan_out.depends_on.iter().map(ToString::to_string).collect(),
                status: initial_status(fan_out.status),
            });
        }

        for branch in build.branches {
            trace!(leaf_id = %branch.leaf_id, txs = branch.txs.len(), "build_unilateral_exit: branch");
            for tx in branch.txs {
                let kind = match tx.kind {
                    ExitTxKind::Node => RecoveryTxKind::Node,
                    ExitTxKind::Refund => RecoveryTxKind::Refund,
                    // The fan-out is emitted above, never inside a branch.
                    ExitTxKind::FanOut => continue,
                };
                trace!(
                    ?kind,
                    node_id = ?tx.node_id.as_ref().map(ToString::to_string),
                    txid = %tx.txid,
                    status = ?tx.status,
                    needs_cpfp_child = tx.to_sign.is_some(),
                    csv_timelock_blocks = ?tx.csv_timelock_blocks,
                    depends_on = tx.depends_on.len(),
                    "build_unilateral_exit: exit tx"
                );
                let cpfp_tx_hex = match (tx.to_sign, tx.cpfp_tx) {
                    (Some(child), _) => Some(sign_psbt_via(child, signer).await?),
                    (None, Some(cpfp_tx)) => Some(serialize_hex(&cpfp_tx)),
                    (None, None) => None,
                };
                transactions.push(RecoveryTransaction {
                    kind,
                    node_id: tx.node_id.map(|id| id.to_string()),
                    txid: tx.txid.to_string(),
                    tx_hex: serialize_hex(&tx.base_tx),
                    cpfp_tx_hex,
                    csv_timelock_blocks: tx.csv_timelock_blocks,
                    depends_on: tx.depends_on.iter().map(ToString::to_string).collect(),
                    status: initial_status(tx.status),
                });
            }
        }

        // A sweep over zero inputs would error: return without one when no refund
        // is on-chain yet. A later run sweeps any refund that surfaces.
        if build.refund_outputs.is_empty() {
            resolve_statuses(queries, &mut transactions).await?;
            debug!("build_unilateral_exit: no refund outputs to sweep, omitting the sweep");
            return Ok(UnilateralBuild {
                leaves,
                recoverable_value_sats,
                total_fee_sats: build_fee_sats,
                cpfp_fee_sats,
                fanout_fee_sats,
                refund_fee_sats,
                sweep_fee_sats: 0,
                transactions,
            });
        }

        let refund_txids: Vec<String> = build
            .refund_outputs
            .iter()
            .map(|r| {
                refund_of_child
                    .get(&r.outpoint.txid)
                    .unwrap_or(&r.outpoint.txid)
                    .to_string()
            })
            .collect();
        let sweep_psbt = self
            .spark_wallet
            .create_refund_sweep_transaction(
                build.refund_outputs,
                build.cpfp_change_inputs,
                destination.clone(),
                fee_rate_sat_per_kw,
            )
            .await?;
        let sweep_fee_sats = sweep_fee(&sweep_psbt);
        let total_fee_sats = build_fee_sats.saturating_add(sweep_fee_sats);
        let sweep_txid = sweep_psbt.unsigned_tx.compute_txid();
        trace!(
            txid = %sweep_txid,
            status = ?sweep_status,
            refund_inputs = refund_txids.len(),
            "build_unilateral_exit: sweep"
        );
        let sweep_tx_hex = finalize_sweep(sweep_psbt, signer).await?;
        transactions.push(RecoveryTransaction {
            kind: RecoveryTxKind::Sweep,
            node_id: None,
            txid: sweep_txid.to_string(),
            tx_hex: sweep_tx_hex,
            cpfp_tx_hex: None,
            csv_timelock_blocks: None,
            depends_on: refund_txids,
            status: sweep_status,
        });

        resolve_statuses(queries, &mut transactions).await?;
        debug!(
            transactions = transactions.len(),
            recoverable_value_sats,
            total_fee_sats,
            sweep_fee_sats,
            "build_unilateral_exit: complete"
        );
        Ok(UnilateralBuild {
            leaves,
            recoverable_value_sats,
            total_fee_sats,
            cpfp_fee_sats,
            fanout_fee_sats,
            refund_fee_sats,
            sweep_fee_sats,
            transactions,
        })
    }

    /// Stores the `sweeps` that `stored` does not hold.
    async fn store_sweeps(&self, sweeps: &[RefundSweep], stored: &HashMap<String, LeafRecovery>) {
        let now = now_secs();
        for sweep in sweeps {
            let Some(transaction) = sweep_in_block(sweep) else {
                continue;
            };
            let leaf_id = sweep.leaf_id.to_string();
            let held = stored
                .get(&leaf_id)
                .is_some_and(|leaf| leaf.unilateral_exit_sweep.as_ref() == Some(&transaction));
            if held {
                continue;
            }
            self.store_leaf_recovery(UpdateLeafRecovery {
                leaf_id,
                chain_checked_at: Some(now),
                unilateral_exit_sweep: Some(transaction),
                ..Default::default()
            })
            .await;
        }
    }
}

/// Checks with the chain service whether the refund of each exited leaf was
/// swept, from the leaf's refund address. The operators report an exited leaf
/// the same either way. It stores the checks of a batch before it starts the
/// next one, and starts none after a failed request. Returns the leaves whose
/// check is complete.
pub(super) async fn store_exited_leaf_checks(
    leaves: &[TreeNode],
    network: bitcoin::Network,
    queries: &mut ChainQueries,
    storage: &dyn Storage,
) -> Vec<String> {
    let mut complete = Vec::new();
    for batch in batches(leaves) {
        if queries.failed() {
            break;
        }
        let refund_addresses = refund_addresses_of(batch, network);
        queries
            .resolve(|observed| ((), scan_refund_sweeps(&refund_addresses, observed).pending))
            .await;
        let checks = exited_leaf_checks(batch, &refund_addresses, &queries.fetched(), now_secs());
        complete.extend(store_checks(storage, checks).await);
    }
    complete
}

fn refund_addresses_of(
    leaves: &[TreeNode],
    network: bitcoin::Network,
) -> HashMap<TreeNodeId, Address> {
    let tree_nodes: HashMap<TreeNodeId, TreeNode> = leaves
        .iter()
        .map(|leaf| (leaf.id.clone(), leaf.clone()))
        .collect();
    let leaf_ids: Vec<TreeNodeId> = leaves.iter().map(|leaf| leaf.id.clone()).collect();
    leaf_refund_addresses(&tree_nodes, &leaf_ids, network)
}

/// What to store for each exited leaf, from the queries with a result: nothing
/// for a leaf with a query still pending, and a check without a sweep for a
/// leaf the results show no sweep for. The funds of such a leaf stay in the
/// total until the chain service shows a sweep of them in a block.
fn exited_leaf_checks(
    leaves: &[TreeNode],
    refund_addresses: &HashMap<TreeNodeId, Address>,
    fetched: &[Observation],
    now: u64,
) -> Vec<UpdateLeafRecovery> {
    let scan = scan_refund_sweeps(refund_addresses, fetched);
    let mut checks = Vec::new();
    for leaf in leaves {
        let sweep = match scan.lookups.get(&leaf.id) {
            Some(RefundSweepLookup::Pending) => continue,
            Some(RefundSweepLookup::Swept(sweep)) => {
                // The SDK stores a sweep only with the height of its block.
                let Some(sweep) = sweep_in_block(sweep) else {
                    continue;
                };
                Some(sweep)
            }
            // A leaf without a refund has no address to look at.
            Some(RefundSweepLookup::NotSwept) | None => None,
        };
        checks.push(UpdateLeafRecovery {
            leaf_id: leaf.id.to_string(),
            chain_checked_at: Some(now),
            unilateral_exit_sweep: sweep,
            ..Default::default()
        });
    }
    checks
}

/// `None` when the chain service did not report the sweep's block.
fn sweep_in_block(sweep: &RefundSweep) -> Option<ChainTransaction> {
    sweep.block_height.map(|block_height| ChainTransaction {
        txid: sweep.txid.to_string(),
        block_height,
    })
}

pub(super) fn has_stored_sweep(stored: &HashMap<String, LeafRecovery>, leaf_id: &str) -> bool {
    stored
        .get(leaf_id)
        .is_some_and(|leaf| leaf.unilateral_exit_sweep.is_some())
}

/// The leaves among `leaf_ids` whose sweep storage holds.
fn leaves_with_stored_sweep(
    leaf_ids: &[TreeNodeId],
    stored: &HashMap<String, LeafRecovery>,
) -> Vec<TreeNodeId> {
    leaf_ids
        .iter()
        .filter(|leaf_id| has_stored_sweep(stored, &leaf_id.to_string()))
        .cloned()
        .collect()
}

/// `state` with the refund of each leaf in `swept` reported as swept. The SDK
/// does not read the exit of such a leaf from the chain: storage holds its
/// sweep.
fn with_swept_refunds(
    mut state: WalletExitChainState,
    swept: Vec<TreeNodeId>,
) -> WalletExitChainState {
    state
        .refunds
        .retain(|refund| !swept.contains(&refund.leaf_id));
    state
        .refunds
        .extend(swept.into_iter().map(|leaf_id| WalletExitRefund {
            leaf_id,
            state: WalletExitRefundState::Swept,
        }));
    state.refunds.sort_by(|a, b| a.leaf_id.cmp(&b.leaf_id));
    state
}

/// The leaves of `before` that `context` dropped although their exit did not
/// finish in a sweep.
fn skipped_dropped_leaves(
    before: &[TreeNodeId],
    context: &spark_wallet::ExitContext,
    state: &WalletExitChainState,
    stored: &HashMap<String, LeafRecovery>,
) -> Vec<SkippedLeaf> {
    let mut skipped = Vec::new();
    for leaf_id in before {
        if context.leaf_ids.contains(leaf_id) {
            continue;
        }
        let Some(leaf) = context.tree_nodes.get(leaf_id) else {
            continue;
        };
        let stored_sweep = stored
            .get(&leaf_id.to_string())
            .is_some_and(|leaf| leaf.unilateral_exit_sweep.is_some());
        if let Some(reason) = dropped_leaf_reason(leaf_id, state, stored_sweep) {
            skipped.push(SkippedLeaf {
                leaf_id: leaf_id.to_string(),
                value_sats: leaf.value,
                reason,
            });
        }
    }
    skipped
}

/// Updates the statuses of `transactions` from the chain. Returns whether a
/// transaction outside them spent an outpoint they still need.
pub(super) async fn check_recovery_transactions(
    queries: &mut ChainQueries,
    transactions: &mut [RecoveryTransaction],
) -> Result<bool, SdkError> {
    let inputs = transactions
        .iter()
        .map(exit_check_input)
        .collect::<Result<Vec<_>, SdkError>>()?;
    let check = resolve_exit_check(queries, &inputs).await;

    for tx in transactions.iter_mut() {
        let txid = Txid::from_str(&tx.txid)
            .map_err(|e| SdkError::InvalidInput(format!("Invalid txid {}: {e}", tx.txid)))?;
        tx.status = status_after_check(tx.status, &check, &txid);
    }

    resolve_statuses(queries, transactions).await?;
    Ok(check.diverged)
}

/// Why a quote leaves out a leaf its context dropped. `None` when the leaf's
/// exit finished in a sweep, which the chain read or a stored sweep shows.
fn dropped_leaf_reason(
    leaf_id: &TreeNodeId,
    state: &WalletExitChainState,
    stored_sweep: bool,
) -> Option<SkippedLeafReason> {
    if stored_sweep || is_swept(state, leaf_id) {
        return None;
    }
    Some(if state.stopped_leaves.contains(leaf_id) {
        SkippedLeafReason::NotRecoverable {
            message: "A transaction the wallet cannot continue from took the leaf's exit \
                      on-chain"
                .to_string(),
        }
    } else {
        // The wallet drops such a leaf from the context only when its own
        // lookup had no result.
        SkippedLeafReason::Unverified
    })
}

fn skipped_by_planner(leaf: &UnilateralExitSkippedLeaf) -> SkippedLeaf {
    SkippedLeaf {
        leaf_id: leaf.id.to_string(),
        value_sats: leaf.value,
        reason: match &leaf.reason {
            UnilateralExitSkipReason::Unprofitable => SkippedLeafReason::FeeExceedsValue,
            UnilateralExitSkipReason::Unexitable(reason) => SkippedLeafReason::NotRecoverable {
                message: format!("The leaf cannot be exited: {reason}"),
            },
        },
    }
}

fn is_swept(state: &WalletExitChainState, leaf_id: &TreeNodeId) -> bool {
    state.refunds.iter().any(|refund| {
        refund.leaf_id == *leaf_id && matches!(refund.state, WalletExitRefundState::Swept)
    })
}

/// The sweep's fee: total input value minus output value.
fn sweep_fee(sweep_psbt: &bitcoin::Psbt) -> u64 {
    let in_value: u64 = sweep_psbt
        .inputs
        .iter()
        .filter_map(|i| i.witness_utxo.as_ref())
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    let out_value: u64 = sweep_psbt
        .unsigned_tx
        .output
        .iter()
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    in_value.saturating_sub(out_value)
}

/// Converts a sat/vByte fee rate (the public API unit) to sat/kW (the exit
/// engine's unit): one vByte is 4 weight units, so 1 sat/vByte is 250 sat/kW.
fn sat_per_kw_from_vbyte(sat_per_vbyte: u64) -> u64 {
    sat_per_vbyte.saturating_mul(250)
}

/// The signed input weight and a representative output scriptPubKey for a
/// funding kind.
fn funding_kind_params(kind: &CpfpFundingKind) -> Result<(u64, ScriptBuf), SdkError> {
    // Only the scriptPubKey length matters here (it fixes output weight and
    // dust), so any valid program of the right size works.
    let witness_script = |version, program: &[u8]| -> Result<ScriptBuf, SdkError> {
        let program = bitcoin::WitnessProgram::new(version, program).map_err(|e| {
            SdkError::Generic(format!("invalid representative witness program: {e}"))
        })?;
        Ok(ScriptBuf::new_witness_program(&program))
    };
    let (weight, script) = match kind {
        CpfpFundingKind::P2wpkh => (
            spark_wallet::p2wpkh_input_weight().to_wu(),
            witness_script(bitcoin::WitnessVersion::V0, &[0u8; 20])?,
        ),
        CpfpFundingKind::P2tr => (
            spark_wallet::p2tr_key_path_input_weight().to_wu(),
            witness_script(bitcoin::WitnessVersion::V1, &[0u8; 32])?,
        ),
        CpfpFundingKind::Custom {
            script_pubkey_hex,
            signed_input_weight,
        } => {
            let script = ScriptBuf::from_hex(script_pubkey_hex).map_err(|e| {
                SdkError::InvalidInput(format!("Invalid funding script_pubkey_hex: {e}"))
            })?;
            // Only native SegWit funding is supported: the exit threads txids from
            // unsigned txs, stable only when the input's scriptSig stays empty.
            // Reject here so the quote fails before funding is gathered.
            if !script.is_witness_program() {
                return Err(SdkError::InvalidInput(
                    "Custom funding must pay to a native SegWit (witness-program) script"
                        .to_string(),
                ));
            }
            (*signed_input_weight, script)
        }
    };
    Ok((weight, script))
}

impl ModelCpfpInput {
    /// Converts into the spark-wallet funding type. Takes `network` to derive
    /// the P2WPKH/P2TR script from a pubkey.
    fn into_funding_input(self, network: bitcoin::Network) -> Result<CpfpInput, SdkError> {
        let parse_txid = |s: &str| {
            Txid::from_str(s)
                .map_err(|e| SdkError::InvalidInput(format!("Invalid funding txid: {e}")))
        };
        match self {
            ModelCpfpInput::P2wpkh {
                txid,
                vout,
                value_sats: value,
                pubkey,
            } => {
                let pk = PublicKey::from_str(&pubkey)
                    .map_err(|e| SdkError::InvalidInput(format!("Invalid funding pubkey: {e}")))?;
                let script_pubkey =
                    Address::p2wpkh(&CompressedPublicKey(pk), network).script_pubkey();
                Ok(CpfpInput {
                    outpoint: OutPoint {
                        txid: parse_txid(&txid)?,
                        vout,
                    },
                    witness_utxo: TxOut {
                        value: Amount::from_sat(value),
                        script_pubkey,
                    },
                    signed_input_weight: spark_wallet::p2wpkh_input_weight().to_wu(),
                })
            }
            ModelCpfpInput::P2tr {
                txid,
                vout,
                value_sats: value,
                pubkey,
            } => {
                let xonly = parse_xonly(&pubkey)?;
                let secp = bitcoin::secp256k1::Secp256k1::verification_only();
                let script_pubkey = Address::p2tr(&secp, xonly, None, network).script_pubkey();
                Ok(CpfpInput {
                    outpoint: OutPoint {
                        txid: parse_txid(&txid)?,
                        vout,
                    },
                    witness_utxo: TxOut {
                        value: Amount::from_sat(value),
                        script_pubkey,
                    },
                    signed_input_weight: spark_wallet::p2tr_key_path_input_weight().to_wu(),
                })
            }
            ModelCpfpInput::Custom {
                txid,
                vout,
                value_sats: value,
                script_pubkey_hex,
                signed_input_weight,
            } => {
                let script_pubkey = ScriptBuf::from_hex(&script_pubkey_hex).map_err(|e| {
                    SdkError::InvalidInput(format!("Invalid funding scriptPubKey hex: {e}"))
                })?;
                // The exit signs/weighs funding inputs as SegWit and spends them in
                // a v3/TRUC anchor package; a legacy input breaks both. Reject it.
                if !script_pubkey.is_witness_program() {
                    return Err(SdkError::InvalidInput(
                        "Custom funding input must pay to a SegWit (witness-program) script"
                            .to_string(),
                    ));
                }
                Ok(CpfpInput {
                    outpoint: OutPoint {
                        txid: parse_txid(&txid)?,
                        vout,
                    },
                    witness_utxo: TxOut {
                        value: Amount::from_sat(value),
                        script_pubkey,
                    },
                    signed_input_weight,
                })
            }
        }
    }
}

/// Parses an x-only pubkey from hex, accepting both x-only (32-byte) and
/// compressed (33-byte) encodings.
fn parse_xonly(pubkey: &str) -> Result<XOnlyPublicKey, SdkError> {
    if let Ok(xonly) = XOnlyPublicKey::from_str(pubkey) {
        return Ok(xonly);
    }
    let pk = PublicKey::from_str(pubkey)
        .map_err(|e| SdkError::InvalidInput(format!("Invalid funding pubkey: {e}")))?;
    Ok(pk.x_only_public_key().0)
}

/// Reads what the chain has already done to `leaf_ids`, before any funding is
/// considered. Also returns the sweeps the results show.
async fn resolve_exit_chain_state(
    queries: &mut ChainQueries,
    tree_nodes: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    refund_addresses: &HashMap<TreeNodeId, Address>,
) -> (WalletExitChainState, Vec<RefundSweep>) {
    let (state, sweeps) = queries
        .resolve(|observed| {
            let scan = scan_exit_chain(tree_nodes, leaf_ids, refund_addresses, observed);
            ((scan.state, scan.sweeps), scan.pending)
        })
        .await;
    debug!(
        nodes = state.nodes.len(),
        refunds = state.refunds.len(),
        "resolve_exit_chain_state: what the chain has already done"
    );
    (state, sweeps)
}

/// Reads back the state a caller carried over from `prepare_recover_funds`.
fn exit_chain_state_from_model(
    state: &ModelExitChainState,
) -> Result<WalletExitChainState, SdkError> {
    Ok(WalletExitChainState {
        nodes: state
            .confirmed_nodes
            .iter()
            .map(|node| {
                Ok(WalletConfirmedExitNode {
                    block_height: node.block_height,
                    node_id: node_id(&node.node_id)?,
                    confirmed_by: match node.confirmed_by {
                        ExitNodeConfirmation::Cpfp => WalletExitNodeConfirmation::Cpfp,
                        ExitNodeConfirmation::Direct => WalletExitNodeConfirmation::Direct,
                    },
                })
            })
            .collect::<Result<_, SdkError>>()?,
        refunds: state
            .refunds
            .iter()
            .map(|refund| {
                let restored = match &refund.state {
                    ExitRefundState::OnChain {
                        tx_hex,
                        vout,
                        value_sats,
                        block_height,
                    } => WalletExitRefundState::OnChain {
                        block_height: *block_height,
                        tx: deserialize_hex(tx_hex).map_err(|e| {
                            SdkError::InvalidInput(format!("Invalid refund transaction: {e}"))
                        })?,
                        vout: *vout,
                        value: *value_sats,
                    },
                    ExitRefundState::Swept => WalletExitRefundState::Swept,
                };
                Ok(WalletExitRefund {
                    leaf_id: node_id(&refund.leaf_id)?,
                    state: restored,
                })
            })
            .collect::<Result<_, SdkError>>()?,
        stopped_leaves: node_ids(&state.stopped_leaf_ids)?,
        unverified_nodes: node_ids(&state.unverified_node_ids)?,
        unverifiable_confirmed_nodes: node_ids(&state.unverifiable_confirmed_node_ids)?,
    })
}

fn node_id(id: &str) -> Result<TreeNodeId, SdkError> {
    TreeNodeId::from_str(id).map_err(|e| SdkError::InvalidInput(format!("Invalid id {id}: {e}")))
}

pub(super) fn node_ids(ids: &[String]) -> Result<Vec<TreeNodeId>, SdkError> {
    ids.iter().map(|id| node_id(id)).collect()
}

/// Restates the wallet's on-chain reading in the API's own types: ids as strings
/// and transactions as hex, so a caller can read what an exit has already done
/// rather than hand an opaque token back.
fn exit_chain_state_model(state: WalletExitChainState) -> ModelExitChainState {
    ModelExitChainState {
        confirmed_nodes: state
            .nodes
            .into_iter()
            .map(|node| ConfirmedExitNode {
                node_id: node.node_id.to_string(),
                confirmed_by: match node.confirmed_by {
                    WalletExitNodeConfirmation::Cpfp => ExitNodeConfirmation::Cpfp,
                    WalletExitNodeConfirmation::Direct => ExitNodeConfirmation::Direct,
                },
                block_height: node.block_height,
            })
            .collect(),
        refunds: state
            .refunds
            .into_iter()
            .map(|refund| ExitRefund {
                leaf_id: refund.leaf_id.to_string(),
                state: match refund.state {
                    WalletExitRefundState::OnChain {
                        tx,
                        vout,
                        value,
                        block_height,
                    } => ExitRefundState::OnChain {
                        tx_hex: serialize_hex(&tx),
                        vout,
                        value_sats: value,
                        block_height,
                    },
                    WalletExitRefundState::Swept => ExitRefundState::Swept,
                },
            })
            .collect(),
        stopped_leaf_ids: ids(state.stopped_leaves),
        unverified_node_ids: ids(state.unverified_nodes),
        unverifiable_confirmed_node_ids: ids(state.unverifiable_confirmed_nodes),
    }
}

fn ids(ids: Vec<TreeNodeId>) -> Vec<String> {
    ids.into_iter().map(|id| id.to_string()).collect()
}

/// Fills in the status of every transaction that is neither on-chain nor
/// unreadable: whether it can go out now, or what it is waiting on. Derived from
/// the whole list, so it is resolved once the list is complete rather than as
/// each entry is built.
///
/// A relative timelock counts from the height of the input being spent, so
/// maturity needs that height and the chain tip. Both are read here rather than
/// fetched again per transaction. A height that cannot be read leaves the
/// transaction waiting rather than ready, the direction that never sends a
/// transaction the mempool would reject.
pub(super) async fn resolve_statuses(
    queries: &mut ChainQueries,
    transactions: &mut [RecoveryTransaction],
) -> Result<(), SdkError> {
    let confirmed: HashSet<&str> = transactions
        .iter()
        .filter(|tx| matches!(tx.status, ExitTransactionStatus::Confirmed { .. }))
        .map(|tx| tx.txid.as_str())
        .collect();
    let met: Vec<bool> = transactions
        .iter()
        .map(|tx| {
            tx.depends_on
                .iter()
                .all(|dep| confirmed.contains(dep.as_str()))
        })
        .collect();

    // Seeded from the list, which already carries the height of everything the
    // exit walk confirmed, so the chain is only asked about inputs from outside
    // it: the ancestor a resumed exit starts from.
    let mut heights: HashMap<Txid, Option<u32>> = transactions
        .iter()
        .filter_map(|tx| match tx.status {
            ExitTransactionStatus::Confirmed {
                block_height: Some(height),
            } => Some((Txid::from_str(&tx.txid).ok()?, Some(height))),
            _ => None,
        })
        .collect();

    let mut resolved = Vec::with_capacity(transactions.len());
    for (tx, met) in transactions.iter().zip(&met) {
        // On-chain, or its own on-chain state unknown: neither leaves anything
        // to wait for.
        if matches!(
            tx.status,
            ExitTransactionStatus::Confirmed { .. } | ExitTransactionStatus::Unverified
        ) {
            resolved.push(tx.status);
            continue;
        }
        if !met {
            resolved.push(ExitTransactionStatus::WaitingForDependencies);
            continue;
        }
        if tx.csv_timelock_blocks.is_none() {
            resolved.push(ExitTransactionStatus::Ready);
            continue;
        }
        let decoded = deserialize_hex::<Transaction>(&tx.tx_hex)
            .map_err(|e| SdkError::InvalidInput(format!("Invalid transaction: {e}")))?;
        let Some(spendable_at) =
            spendable_at_height(queries.chain_service(), &decoded, &mut heights).await
        else {
            resolved.push(ExitTransactionStatus::WaitingForTimelock {
                spendable_at_height: None,
            });
            continue;
        };
        // A transaction is accepted while it would be valid in the next block.
        let matured = queries
            .tip_height()
            .await
            .is_some_and(|tip| tip.saturating_add(1) >= spendable_at);
        resolved.push(if matured {
            ExitTransactionStatus::Ready
        } else {
            ExitTransactionStatus::WaitingForTimelock {
                spendable_at_height: Some(spendable_at),
            }
        });
    }

    for (tx, status) in transactions.iter_mut().zip(resolved) {
        tx.status = status;
    }
    Ok(())
}

/// The status of one kept transaction after a chain read.
///
/// - The chain has it in a block: `Confirmed`, at the height the read reported,
///   or at the height already held when the read settled it along the spend
///   chain instead of asking about it.
/// - The chain service failed a query the read needed for it: `Unverified`.
/// - The chain was asked and reported it is not in a block: reset to a
///   placeholder `resolve_statuses` replaces, discarding a confirmation a reorg
///   has undone.
/// - `Unverified` otherwise: reset to that placeholder as well, because the read
///   had every result it needed for the transaction.
/// - Anything else: left as it is. `resolve_statuses` recomputes every status
///   except `Confirmed` and `Unverified`, and a `Confirmed` may not be dropped
///   on a read that did not contradict it.
fn status_after_check(
    current: ExitTransactionStatus,
    check: &ExitCheck,
    txid: &Txid,
) -> ExitTransactionStatus {
    let held_height = match current {
        ExitTransactionStatus::Confirmed { block_height } => block_height,
        _ => None,
    };
    match (check.confirmed.get(txid), current) {
        (Some(block_height), _) => ExitTransactionStatus::Confirmed {
            block_height: block_height.or(held_height),
        },
        (None, _) if check.unverified.contains(txid) => ExitTransactionStatus::Unverified,
        (None, ExitTransactionStatus::Confirmed { .. }) if check.not_confirmed.contains(txid) => {
            ExitTransactionStatus::WaitingForDependencies
        }
        (None, ExitTransactionStatus::Unverified) => ExitTransactionStatus::WaitingForDependencies,
        (None, _) => current,
    }
}

/// The first block height that can include `tx`, given the relative timelocks on
/// its inputs. `None` when an input's confirmation height cannot be established,
/// which leaves maturity unknown.
async fn spendable_at_height(
    chain: &dyn BitcoinChainService,
    tx: &Transaction,
    heights: &mut HashMap<Txid, Option<u32>>,
) -> Option<u32> {
    let mut spendable_at = None;
    for input in &tx.input {
        let blocks = match input.sequence.to_relative_lock_time() {
            Some(bitcoin::relative::LockTime::Blocks(blocks)) => u32::from(blocks.value()),
            _ => continue,
        };
        if blocks == 0 {
            continue;
        }
        let funded_by = input.previous_output.txid;
        if heights.get(&funded_by).is_none() {
            let height = match chain.get_transaction_status(funded_by.to_string()).await {
                Ok(status) if status.confirmed => status.block_height,
                _ => None,
            };
            heights.insert(funded_by, height);
        }
        let known = heights.get(&funded_by).copied().flatten();
        // One unreadable input is enough to leave the whole transaction unknown:
        // it may be the one that matures last.
        let height = known?;
        spendable_at = Some(spendable_at.unwrap_or(0).max(height.saturating_add(blocks)));
    }
    spendable_at
}

/// Decodes one kept transaction into what the check reads.
fn exit_check_input(tx: &RecoveryTransaction) -> Result<ExitCheckInput, SdkError> {
    let decode = |hex: &str| {
        deserialize_hex::<Transaction>(hex)
            .map_err(|e| SdkError::InvalidInput(format!("Invalid transaction: {e}")))
    };
    Ok(ExitCheckInput {
        tx: decode(&tx.tx_hex)?,
        cpfp: tx.cpfp_tx_hex.as_deref().map(decode).transpose()?,
        confirmed: matches!(tx.status, ExitTransactionStatus::Confirmed { .. }),
    })
}

/// Which kept transactions are in a block, and whether the on-chain state
/// diverged from them, as the chain service reports it.
async fn resolve_exit_check(queries: &mut ChainQueries, inputs: &[ExitCheckInput]) -> ExitCheck {
    let check = queries
        .resolve(|observed| {
            let mut check = check_exit_chain(inputs, observed);
            let pending = std::mem::take(&mut check.pending);
            (check, pending)
        })
        .await;
    debug!(
        confirmed = check.confirmed.len(),
        diverged = check.diverged,
        "resolve_exit_check: read back"
    );
    check
}

/// Follows the supplied funding to what it is worth now. The only chain reading
/// a build does: the tree was read while preparing.
async fn resolve_funding(queries: &mut ChainQueries, supplied: Vec<CpfpInput>) -> Vec<CpfpInput> {
    let resolved = queries
        .resolve(|observed| {
            let scan = scan_funding(&supplied, observed);
            (scan.inputs, scan.pending)
        })
        .await;
    debug!(
        supplied = supplied.len(),
        resolved = resolved.len(),
        "resolve_funding: what the supplied funding is worth now"
    );
    resolved
}

/// The status a built transaction starts at. What an unconfirmed one is waiting
/// for takes the whole list to work out, so [`resolve_statuses`] replaces this.
fn initial_status(status: ExitTxStatus) -> ExitTransactionStatus {
    match status {
        ExitTxStatus::Confirmed { block_height } => {
            ExitTransactionStatus::Confirmed { block_height }
        }
        ExitTxStatus::Unconfirmed => ExitTransactionStatus::WaitingForDependencies,
        ExitTxStatus::Unverified => ExitTransactionStatus::Unverified,
    }
}

/// The sweep's starting status, derived from the refunds it spends. A verified
/// refund is spent-and-dropped once its sweep confirms (the exit then returns
/// with no sweep), so a freshly-returned sweep over verified refunds is never
/// yet on-chain. An unverified refund (its chain lookup failed) could already be
/// on-chain and swept without us knowing, so the sweep is `Unverified`.
fn sweep_initial_status(build: &UnilateralExitBuild) -> ExitTransactionStatus {
    let any_refund_unverified = build
        .branches
        .iter()
        .flat_map(|b| b.txs.iter())
        .any(|t| t.kind == ExitTxKind::Refund && t.status == ExitTxStatus::Unverified);
    if any_refund_unverified {
        ExitTransactionStatus::Unverified
    } else {
        ExitTransactionStatus::WaitingForDependencies
    }
}

/// Signs a PSBT via the external `CpfpSigner`, returning the tx as hex.
/// Ephemeral anchor inputs are finalized here (`OP_TRUE`, no signature).
async fn sign_psbt_via(
    mut psbt: bitcoin::Psbt,
    signer: Option<&dyn CpfpSigner>,
) -> Result<String, SdkError> {
    let signer = signer.ok_or_else(no_signer)?;
    for input in &mut psbt.inputs {
        if let Some(txo) = &input.witness_utxo
            && is_ephemeral_anchor_output(txo)
        {
            input.final_script_witness = Some(bitcoin::Witness::new());
        }
    }
    let out_bytes = signer
        .sign_psbt(psbt.serialize())
        .await
        .map_err(|e| SdkError::Signer(format!("CPFP signer error: {e}")))?;
    let out_psbt = bitcoin::Psbt::deserialize(&out_bytes)
        .map_err(|e| SdkError::Generic(format!("Failed to deserialize signed PSBT: {e}")))?;
    ensure_all_inputs_finalized(&out_psbt)?;
    Ok(serialize_hex(&out_psbt.extract_tx_unchecked_fee_rate()))
}

/// Finalizes the sweep. Refund inputs are already signed by spark-wallet, so the
/// external signer is only invoked when CPFP-change inputs still need it.
async fn finalize_sweep(
    psbt: bitcoin::Psbt,
    signer: Option<&dyn CpfpSigner>,
) -> Result<String, SdkError> {
    let needs_signer = psbt
        .inputs
        .iter()
        .any(|input| input.final_script_witness.is_none());
    let psbt = if needs_signer {
        let out_bytes = signer
            .ok_or_else(no_signer)?
            .sign_psbt(psbt.serialize())
            .await
            .map_err(|e| SdkError::Signer(format!("Sweep signer error: {e}")))?;
        bitcoin::Psbt::deserialize(&out_bytes).map_err(|e| {
            SdkError::Generic(format!("Failed to deserialize signed sweep PSBT: {e}"))
        })?
    } else {
        psbt
    };
    ensure_all_inputs_finalized(&psbt)?;
    Ok(serialize_hex(&psbt.extract_tx_unchecked_fee_rate()))
}

fn no_signer() -> SdkError {
    SdkError::InvalidInput("A signer is needed to sign the funding inputs".to_string())
}

/// Rejects a PSBT with any input the signer left unfinalized (neither a witness
/// nor a scriptSig), so a missing signature fails here instead of at broadcast.
fn ensure_all_inputs_finalized(psbt: &bitcoin::Psbt) -> Result<(), SdkError> {
    if let Some(index) = psbt
        .inputs
        .iter()
        .position(|input| input.final_script_witness.is_none() && input.final_script_sig.is_none())
    {
        return Err(SdkError::Signer(format!(
            "PSBT input {index} was not signed"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
