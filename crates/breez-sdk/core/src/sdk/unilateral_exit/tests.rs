use super::*;
use crate::{
    chain::{
        Outspend, TxStatus, Utxo,
        stub::{ChainStub, tx_paying},
    },
    error::SignerError,
};
use std::sync::Arc;

use bitcoin::hashes::Hash;
use spark_wallet::{ChainQuery, ChainResult, ExitBranch, ExitTx};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn refund_tx(status: ExitTxStatus) -> ExitTx {
    ExitTx {
        kind: ExitTxKind::Refund,
        node_id: None,
        txid: Txid::from_byte_array([3; 32]),
        base_tx: Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![],
        },
        to_sign: None,
        cpfp_tx: None,
        csv_timelock_blocks: None,
        depends_on: vec![],
        status,
    }
}

fn build_with_refund(status: ExitTxStatus) -> UnilateralExitBuild {
    UnilateralExitBuild {
        fan_out: None,
        branches: vec![ExitBranch {
            leaf_id: TreeNodeId::from_str("leaf").unwrap(),
            txs: vec![refund_tx(status)],
        }],
        refund_outputs: vec![],
        cpfp_change_inputs: vec![],
        recoverable_value_sat: 0,
        cpfp_fee_sat: 0,
        fanout_fee_sat: 0,
        refund_fee_sat: 0,
    }
}

#[test]
fn a_leaf_with_a_stored_sweep_is_reported_as_swept() {
    let id =
        |n: u8| TreeNodeId::from_str(&format!("00000000-0000-0000-0000-0000000000{n:02}")).unwrap();
    let stored = HashMap::from([(
        id(1).to_string(),
        LeafRecovery {
            leaf_id: id(1).to_string(),
            chain_checked_at: Some(900),
            watchtower_exit_output: None,
            watchtower_exit_recoveries: Vec::new(),
            watchtower_exit_spend: None,
            unilateral_exit_sweep: Some(ChainTransaction {
                txid: "sweep".to_string(),
                block_height: 100,
            }),
        },
    )]);

    let swept = leaves_with_stored_sweep(&[id(1), id(2)], &stored);
    assert_eq!(swept, vec![id(1)]);

    let state = with_swept_refunds(WalletExitChainState::default(), swept);
    assert_eq!(state.refunds.len(), 1);
    assert_eq!(state.refunds[0].leaf_id, id(1));
    assert!(matches!(
        state.refunds[0].state,
        WalletExitRefundState::Swept
    ));
}

#[test]
fn a_sweep_over_verified_refunds_starts_out_waiting_on_them() {
    assert_eq!(
        sweep_initial_status(&build_with_refund(ExitTxStatus::Unconfirmed)),
        ExitTransactionStatus::WaitingForDependencies
    );
}

#[test]
fn a_sweep_over_an_unverified_refund_is_unverified() {
    assert_eq!(
        sweep_initial_status(&build_with_refund(ExitTxStatus::Unverified)),
        ExitTransactionStatus::Unverified
    );
}

fn unsigned_two_input_psbt() -> bitcoin::Psbt {
    let tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![
            bitcoin::TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([1; 32]),
                    vout: 0,
                },
                ..Default::default()
            },
            bitcoin::TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([2; 32]),
                    vout: 0,
                },
                ..Default::default()
            },
        ],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new(),
        }],
    };
    let mut psbt = bitcoin::Psbt::from_unsigned_tx(tx).unwrap();
    for input in &mut psbt.inputs {
        input.witness_utxo = Some(TxOut {
            value: Amount::from_sat(2_000),
            script_pubkey: ScriptBuf::new(),
        });
    }
    psbt
}

fn finalize_input(input: &mut bitcoin::psbt::Input) {
    let mut witness = bitcoin::Witness::new();
    witness.push([0x01u8]);
    input.final_script_witness = Some(witness);
}

/// A `CpfpSigner` that finalizes only the first `finalize` inputs.
struct PartialSigner {
    finalize: usize,
}

#[macros::async_trait]
impl CpfpSigner for PartialSigner {
    async fn sign_psbt(&self, psbt_bytes: Vec<u8>) -> Result<Vec<u8>, SignerError> {
        let mut psbt = bitcoin::Psbt::deserialize(&psbt_bytes).unwrap();
        for input in psbt.inputs.iter_mut().take(self.finalize) {
            finalize_input(input);
        }
        Ok(psbt.serialize())
    }
}

#[test]
fn ensure_all_inputs_finalized_rejects_unsigned() {
    assert!(ensure_all_inputs_finalized(&unsigned_two_input_psbt()).is_err());
}

#[test]
fn ensure_all_inputs_finalized_accepts_finalized() {
    let mut psbt = unsigned_two_input_psbt();
    psbt.inputs.iter_mut().for_each(finalize_input);
    assert!(ensure_all_inputs_finalized(&psbt).is_ok());
}

#[macros::async_test_all]
async fn sign_psbt_via_errors_when_an_input_is_left_unsigned() {
    let result = sign_psbt_via(
        unsigned_two_input_psbt(),
        Some(&PartialSigner { finalize: 1 }),
    )
    .await;
    assert!(matches!(result, Err(SdkError::Signer(_))));
}

#[macros::async_test_all]
async fn signing_without_a_signer_asks_for_one() {
    let result = sign_psbt_via(unsigned_two_input_psbt(), None).await;
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[macros::async_test_all]
async fn sign_psbt_via_succeeds_when_every_input_is_signed() {
    let result = sign_psbt_via(
        unsigned_two_input_psbt(),
        Some(&PartialSigner { finalize: 2 }),
    )
    .await;
    assert!(result.is_ok());
}

/// A transaction spending `parent` under a relative timelock of `csv` blocks.
fn timelocked_tx(parent: Txid, csv: u32) -> Transaction {
    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: OutPoint {
                txid: parent,
                vout: 0,
            },
            sequence: bitcoin::Sequence::from_height(u16::try_from(csv).unwrap()),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

fn model_tx(
    tx: &Transaction,
    csv: Option<u32>,
    depends_on: Vec<String>,
    status: ExitTransactionStatus,
) -> RecoveryTransaction {
    RecoveryTransaction {
        kind: RecoveryTxKind::Node,
        node_id: None,
        txid: tx.compute_txid().to_string(),
        tx_hex: serialize_hex(tx),
        cpfp_tx_hex: None,
        csv_timelock_blocks: csv,
        depends_on,
        status,
    }
}

#[test]
fn only_a_swept_refund_ends_an_exit() {
    let id = |id: &str| TreeNodeId::from_str(id).unwrap();
    let refund = |leaf_id: &str, state| WalletExitRefund {
        leaf_id: id(leaf_id),
        state,
    };
    let state = WalletExitChainState {
        nodes: Vec::new(),
        refunds: vec![
            refund("swept", WalletExitRefundState::Swept),
            refund(
                "on-chain",
                WalletExitRefundState::OnChain {
                    tx: timelocked_tx(Txid::from_byte_array([1; 32]), 0),
                    vout: 0,
                    value: 1_000,
                    block_height: None,
                },
            ),
        ],
        stopped_leaves: vec![id("stopped"), id("on-chain")],
        unverified_nodes: Vec::new(),
        unverifiable_confirmed_nodes: Vec::new(),
    };
    let swept: Vec<&str> = ["swept", "on-chain", "stopped", "open"]
        .into_iter()
        .filter(|leaf_id| is_swept(&state, &id(leaf_id)))
        .collect();
    assert_eq!(swept, vec!["swept"], "a stopped leaf stays recoverable");

    assert_eq!(dropped_leaf_reason(&id("swept"), &state, false), None);
    assert!(matches!(
        dropped_leaf_reason(&id("stopped"), &state, false),
        Some(SkippedLeafReason::NotRecoverable { .. })
    ));
    assert_eq!(
        dropped_leaf_reason(&id("open"), &state, false),
        Some(SkippedLeafReason::Unverified),
        "a leaf the chain read says nothing about"
    );
    assert_eq!(
        dropped_leaf_reason(&id("open"), &state, true),
        None,
        "a sweep an earlier read stored"
    );
}

/// An exited leaf with its refund in a block, and the chain stub that shows it.
struct ExitedLeaf {
    tree_nodes: HashMap<TreeNodeId, TreeNode>,
    leaf_id: TreeNodeId,
    refund_addresses: HashMap<TreeNodeId, Address>,
    refund_outpoint: OutPoint,
    chain: ChainStub,
}

fn exited_leaf(leaf_id: &str, refund_byte: u8) -> ExitedLeaf {
    let mut leaf = spark_wallet::tree_store_tests::create_test_node_with_parent(
        leaf_id,
        None,
        spark_wallet::TreeNodeStatus::Exited,
    );
    let deposit = OutPoint {
        txid: Txid::from_byte_array([refund_byte.wrapping_add(100); 32]),
        vout: 0,
    };
    leaf.node_tx = tx_paying(deposit, 1_000);
    let address = Address::p2tr(
        &bitcoin::secp256k1::Secp256k1::verification_only(),
        leaf.verifying_public_key.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    );
    let refund = tx_paying(
        OutPoint {
            txid: leaf.node_tx.compute_txid(),
            vout: 0,
        },
        900,
    );
    let refund_outpoint = OutPoint {
        txid: Txid::from_byte_array([refund_byte; 32]),
        vout: 0,
    };
    let mut chain = ChainStub::default();
    // The leaf's node tx is in a block.
    chain.outspends.insert(
        (deposit.txid.to_string(), deposit.vout),
        ChainStub::spent(&leaf.node_tx.compute_txid().to_string(), true, Some(90)),
    );
    chain.address_txos.insert(
        address.to_string(),
        vec![Utxo {
            txid: refund_outpoint.txid.to_string(),
            vout: 0,
            value: 900,
            status: TxStatus {
                confirmed: true,
                block_height: Some(95),
                block_time: None,
            },
        }],
    );
    chain
        .transactions
        .insert(refund_outpoint.txid.to_string(), serialize_hex(&refund));
    ExitedLeaf {
        leaf_id: leaf.id.clone(),
        refund_addresses: HashMap::from([(leaf.id.clone(), address)]),
        tree_nodes: HashMap::from([(leaf.id.clone(), leaf)]),
        refund_outpoint,
        chain,
    }
}

impl ExitedLeaf {
    fn refund_spent(mut self, outspend: Outspend) -> Self {
        let outpoint = self.refund_outpoint;
        self.chain
            .outspends
            .insert((outpoint.txid.to_string(), outpoint.vout), outspend);
        self
    }

    async fn checks(self) -> Vec<UpdateLeafRecovery> {
        self.checks_and_requests().await.0
    }

    /// The checks, and how many requests the chain stub received for them.
    async fn checks_and_requests(self) -> (Vec<UpdateLeafRecovery>, usize) {
        let leaves: Vec<TreeNode> = self.tree_nodes.values().cloned().collect();
        let chain = std::sync::Arc::new(self.chain);
        let mut queries = ChainQueries::for_sync(chain.clone());
        queries
            .resolve(|observed| {
                let scan = scan_refund_sweeps(&self.refund_addresses, observed);
                ((), scan.pending)
            })
            .await;
        let checks = exited_leaf_checks(&leaves, &self.refund_addresses, &queries.fetched(), 1_000);
        let requests = chain.requests.load(std::sync::atomic::Ordering::SeqCst);
        (checks, requests)
    }
}

fn checked_leaf(leaf_id: &str, sweep: Option<ChainTransaction>) -> UpdateLeafRecovery {
    UpdateLeafRecovery {
        leaf_id: leaf_id.to_string(),
        chain_checked_at: Some(1_000),
        unilateral_exit_sweep: sweep,
        ..Default::default()
    }
}

#[macros::async_test_all]
async fn an_exited_leaf_is_stored_with_the_sweep_of_its_refund() {
    let swept = exited_leaf("leaf", 5)
        .refund_spent(ChainStub::spent("sweep", true, Some(100)))
        .checks()
        .await;
    // The stub's spender txid does not parse, so the outspend query has no result.
    assert!(swept.is_empty());

    let sweep = Txid::from_byte_array([9; 32]).to_string();
    let swept = exited_leaf("leaf", 5)
        .refund_spent(ChainStub::spent(&sweep, true, Some(100)))
        .checks()
        .await;
    assert_eq!(
        swept,
        vec![checked_leaf(
            "leaf",
            Some(ChainTransaction {
                txid: sweep.clone(),
                block_height: 100,
            })
        )]
    );

    // A refund with no sweep, or with one only in the mempool, gets a check
    // without a sweep.
    for outspend in [Outspend::Unspent, ChainStub::spent(&sweep, false, None)] {
        let open = exited_leaf("leaf", 5).refund_spent(outspend).checks().await;
        assert_eq!(open, vec![checked_leaf("leaf", None)]);
    }
}

#[macros::async_test_all]
async fn the_check_of_an_exited_leaf_takes_two_requests() {
    let sweep = Txid::from_byte_array([9; 32]).to_string();
    for outspend in [ChainStub::spent(&sweep, true, Some(100)), Outspend::Unspent] {
        let (checks, requests) = exited_leaf("leaf", 5)
            .refund_spent(outspend)
            .checks_and_requests()
            .await;
        assert_eq!(checks.len(), 1);
        // The listing of the refund address, and the spend of the refund.
        assert_eq!(requests, 2);
    }
}

#[macros::async_test_all]
async fn an_exited_leaf_without_every_result_is_left_for_the_next_sync() {
    // The query for the refund's spend has no result.
    let missing = exited_leaf("leaf", 5).checks().await;
    assert!(missing.is_empty());

    // The SDK stores a sweep only with the height of its block.
    let sweep = Txid::from_byte_array([9; 32]).to_string();
    let unnamed = exited_leaf("leaf", 5)
        .refund_spent(ChainStub::spent(&sweep, true, None))
        .checks()
        .await;
    assert!(unnamed.is_empty());
}

#[macros::async_test_all]
async fn an_exited_leaf_with_no_refund_at_its_address_stays_to_recover() {
    let mut exited = exited_leaf("leaf", 5);
    for txos in exited.chain.address_txos.values_mut() {
        txos.clear();
    }

    assert_eq!(exited.checks().await, vec![checked_leaf("leaf", None)]);
}

#[test]
fn an_exited_leaf_is_checked_on_its_own_results() {
    let fetched = exited_leaf("fetched", 5);
    let waiting = exited_leaf("waiting", 6);
    let leaves: Vec<TreeNode> = fetched
        .tree_nodes
        .values()
        .chain(waiting.tree_nodes.values())
        .cloned()
        .collect();
    let refund_addresses: HashMap<TreeNodeId, Address> = fetched
        .refund_addresses
        .clone()
        .into_iter()
        .chain(waiting.refund_addresses.clone())
        .collect();
    // Every result for the first leaf, none for the second.
    let observed = vec![Observation {
        query: ChainQuery::RefundAddress {
            leaf_id: fetched.leaf_id.clone(),
            address: refund_addresses[&fetched.leaf_id].clone(),
        },
        result: ChainResult::AddressUtxos(Vec::new()),
    }];

    let checks = exited_leaf_checks(&leaves, &refund_addresses, &observed, 1_000);

    assert_eq!(checks, vec![checked_leaf("fetched", None)]);
}

fn check_of(confirmed: &[(Txid, Option<u32>)], not_confirmed: &[Txid]) -> spark_wallet::ExitCheck {
    spark_wallet::ExitCheck {
        confirmed: confirmed.iter().copied().collect(),
        diverged: false,
        not_confirmed: not_confirmed.iter().copied().collect(),
        unverified: HashSet::new(),
        pending: Vec::new(),
    }
}

/// The check settles an ancestor along the spend chain without asking, so it
/// reports no height for it. Overwriting with that loses the height the
/// caller is holding, which is what a child's timelock counts from.
#[macros::async_test_all]
async fn a_settled_ancestor_keeps_the_height_the_caller_already_had() {
    let txid = Txid::from_byte_array([4; 32]);
    let held = ExitTransactionStatus::Confirmed {
        block_height: Some(880_000),
    };

    assert_eq!(
        status_after_check(held, &check_of(&[(txid, None)], &[]), &txid),
        held,
        "a height-less confirmation does not erase the one held"
    );
    assert_eq!(
        status_after_check(held, &check_of(&[(txid, Some(880_004))], &[]), &txid),
        ExitTransactionStatus::Confirmed {
            block_height: Some(880_004)
        },
        "a height the chain did report wins"
    );
}

/// A transaction the chain reports as not in a block loses its stored
/// `Confirmed`, so a reorg cannot leave the exit reporting `Done` over a
/// transaction that is no longer there. A failed lookup leaves it alone.
#[macros::async_test_all]
async fn a_confirmation_the_chain_contradicts_is_dropped() {
    let txid = Txid::from_byte_array([5; 32]);
    let held = ExitTransactionStatus::Confirmed {
        block_height: Some(880_000),
    };

    assert_eq!(
        status_after_check(held, &check_of(&[], &[txid]), &txid),
        ExitTransactionStatus::WaitingForDependencies,
        "re-derived, so resolve_statuses works out where it really stands"
    );
    assert_eq!(
        status_after_check(held, &check_of(&[], &[]), &txid),
        held,
        "no answer either way leaves the caller's record alone"
    );
}

/// `Unverified` means that the chain service failed a query the SDK needed
/// for the transaction. `status_after_check` replaces it with what the check
/// read: the transaction in a block, a query failed again, or every result
/// the check needed, after which `resolve_statuses` recomputes the status.
#[macros::async_test_all]
async fn a_check_replaces_an_unverified_status_with_what_it_read() {
    let txid = Txid::from_byte_array([6; 32]);
    let unreadable = spark_wallet::ExitCheck {
        unverified: HashSet::from([txid]),
        ..check_of(&[], &[])
    };

    assert_eq!(
        status_after_check(
            ExitTransactionStatus::Unverified,
            &check_of(&[(txid, Some(880_000))], &[]),
            &txid,
        ),
        ExitTransactionStatus::Confirmed {
            block_height: Some(880_000)
        }
    );
    assert_eq!(
        status_after_check(ExitTransactionStatus::Ready, &unreadable, &txid),
        ExitTransactionStatus::Unverified
    );
    assert_eq!(
        status_after_check(
            ExitTransactionStatus::Unverified,
            &check_of(&[], &[]),
            &txid
        ),
        ExitTransactionStatus::WaitingForDependencies
    );
}

/// `resolve_statuses` recomputes everything except `Confirmed` and
/// `Unverified`, so a check that learned nothing about a transaction can leave
/// its status alone and still have it come out up to date.
#[macros::async_test_all]
async fn a_check_that_learned_nothing_leaves_a_recomputable_status_alone() {
    let txid = Txid::from_byte_array([7; 32]);
    for status in [
        ExitTransactionStatus::Ready,
        ExitTransactionStatus::WaitingForDependencies,
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height: Some(880_010),
        },
    ] {
        assert_eq!(
            status_after_check(status, &check_of(&[], &[]), &txid),
            status
        );
    }
}

/// A parent at height 100 with a 6 block timelock is spendable from block
/// 106, so a tip of 105 is enough: the child would be valid in block 106.
#[macros::async_test_all]
async fn a_matured_timelock_is_ready_one_block_early() {
    let parent = model_tx(
        &timelocked_tx(Txid::from_byte_array([9; 32]), 0),
        None,
        vec![],
        ExitTransactionStatus::Confirmed {
            block_height: Some(100),
        },
    );
    let parent_txid = Txid::from_str(&parent.txid).unwrap();
    let child = model_tx(
        &timelocked_tx(parent_txid, 6),
        Some(6),
        vec![parent.txid.clone()],
        ExitTransactionStatus::WaitingForDependencies,
    );
    let chain = ChainStub {
        tip: Some(105),
        heights: HashMap::new(),
        ..Default::default()
    };

    let mut txs = vec![parent, child];
    resolve_statuses(&mut ChainQueries::new(Arc::new(chain)), &mut txs)
        .await
        .unwrap();

    assert_eq!(txs[1].status, ExitTransactionStatus::Ready);
}

#[macros::async_test_all]
async fn an_unmatured_timelock_reports_the_block_it_waits_for() {
    let parent = model_tx(
        &timelocked_tx(Txid::from_byte_array([9; 32]), 0),
        None,
        vec![],
        ExitTransactionStatus::Confirmed {
            block_height: Some(100),
        },
    );
    let parent_txid = Txid::from_str(&parent.txid).unwrap();
    let child = model_tx(
        &timelocked_tx(parent_txid, 6),
        Some(6),
        vec![parent.txid.clone()],
        ExitTransactionStatus::WaitingForDependencies,
    );
    let chain = ChainStub {
        tip: Some(104),
        heights: HashMap::new(),
        ..Default::default()
    };

    let mut txs = vec![parent, child];
    resolve_statuses(&mut ChainQueries::new(Arc::new(chain)), &mut txs)
        .await
        .unwrap();

    assert_eq!(
        txs[1].status,
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height: Some(106)
        }
    );
}

/// The chain service fails the tip height. The SDK requests it once for all
/// the transactions waiting on a timelock.
#[macros::async_test_all]
async fn a_failed_tip_height_is_requested_once() {
    let parent = model_tx(
        &timelocked_tx(Txid::from_byte_array([9; 32]), 0),
        None,
        vec![],
        ExitTransactionStatus::Confirmed {
            block_height: Some(100),
        },
    );
    let parent_txid = Txid::from_str(&parent.txid).unwrap();
    let children: Vec<RecoveryTransaction> = [6, 7, 8]
        .into_iter()
        .map(|csv| {
            model_tx(
                &timelocked_tx(parent_txid, csv),
                Some(csv),
                vec![parent.txid.clone()],
                ExitTransactionStatus::WaitingForDependencies,
            )
        })
        .collect();
    let chain = Arc::new(ChainStub {
        tip: None,
        ..Default::default()
    });

    let mut txs = vec![parent];
    txs.extend(children);
    resolve_statuses(&mut ChainQueries::new(chain.clone()), &mut txs)
        .await
        .unwrap();

    assert_eq!(chain.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        txs[1].status,
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height: Some(106)
        }
    );
}

/// An unconfirmed parent holds the child at its dependencies: the timelock
/// has no height to count from yet.
#[macros::async_test_all]
async fn an_unconfirmed_dependency_outranks_the_timelock() {
    let parent = model_tx(
        &timelocked_tx(Txid::from_byte_array([9; 32]), 0),
        None,
        vec![],
        ExitTransactionStatus::WaitingForDependencies,
    );
    let parent_txid = Txid::from_str(&parent.txid).unwrap();
    let child = model_tx(
        &timelocked_tx(parent_txid, 6),
        Some(6),
        vec![parent.txid.clone()],
        ExitTransactionStatus::WaitingForDependencies,
    );
    let chain = ChainStub {
        tip: Some(999),
        heights: HashMap::new(),
        ..Default::default()
    };

    let mut txs = vec![parent, child];
    resolve_statuses(&mut ChainQueries::new(Arc::new(chain)), &mut txs)
        .await
        .unwrap();

    assert_eq!(txs[1].status, ExitTransactionStatus::WaitingForDependencies);
}

/// The exit a resume builds starts below the node it resumes from, so the
/// height its first timelock counts from is not in the list. It comes from
/// the chain instead.
#[macros::async_test_all]
async fn a_height_outside_the_list_is_read_from_the_chain() {
    let ancestor = Txid::from_byte_array([7; 32]);
    let tx = timelocked_tx(ancestor, 10);
    let chain = ChainStub {
        tip: Some(1_000),
        heights: HashMap::from([(ancestor.to_string(), 500)]),
        ..Default::default()
    };

    let mut txs = vec![model_tx(
        &tx,
        Some(10),
        vec![],
        ExitTransactionStatus::WaitingForDependencies,
    )];
    resolve_statuses(&mut ChainQueries::new(Arc::new(chain)), &mut txs)
        .await
        .unwrap();

    assert_eq!(txs[0].status, ExitTransactionStatus::Ready);
}

/// An unreadable chain leaves the transaction waiting rather than ready:
/// the direction that never sends what the mempool would reject.
#[macros::async_test_all]
async fn an_unreadable_height_leaves_the_timelock_unknown() {
    let tx = timelocked_tx(Txid::from_byte_array([7; 32]), 10);
    let chain = ChainStub {
        tip: Some(1_000),
        heights: HashMap::new(),
        ..Default::default()
    };

    let mut txs = vec![model_tx(
        &tx,
        Some(10),
        vec![],
        ExitTransactionStatus::WaitingForDependencies,
    )];
    resolve_statuses(&mut ChainQueries::new(Arc::new(chain)), &mut txs)
        .await
        .unwrap();

    assert_eq!(
        txs[0].status,
        ExitTransactionStatus::WaitingForTimelock {
            spendable_at_height: None
        }
    );
}

/// A transaction in a block and the next one, whose CPFP child has `funding`
/// as an input.
struct NextToConfirm {
    transactions: Vec<RecoveryTransaction>,
    funding: OutPoint,
    chain: ChainStub,
}

fn next_to_confirm() -> NextToConfirm {
    let confirmed = tx_paying(
        OutPoint {
            txid: Txid::from_byte_array([1; 32]),
            vout: 0,
        },
        1_000,
    );
    let confirmed_txid = confirmed.compute_txid();
    let next_input = OutPoint {
        txid: confirmed_txid,
        vout: 0,
    };
    let next = tx_paying(next_input, 900);
    let funding = OutPoint {
        txid: Txid::from_byte_array([3; 32]),
        vout: 0,
    };
    let mut cpfp = tx_paying(funding, 500);
    cpfp.input.push(bitcoin::TxIn {
        previous_output: OutPoint {
            txid: next.compute_txid(),
            vout: 1,
        },
        ..Default::default()
    });
    let chain = ChainStub {
        heights: HashMap::from([(confirmed_txid.to_string(), 100)]),
        outspends: HashMap::from([(
            (next_input.txid.to_string(), next_input.vout),
            Outspend::Unspent,
        )]),
        ..Default::default()
    };
    NextToConfirm {
        transactions: vec![
            model_tx(
                &confirmed,
                None,
                vec![],
                ExitTransactionStatus::Confirmed {
                    block_height: Some(100),
                },
            ),
            RecoveryTransaction {
                cpfp_tx_hex: Some(serialize_hex(&cpfp)),
                ..model_tx(
                    &next,
                    None,
                    vec![confirmed_txid.to_string()],
                    ExitTransactionStatus::WaitingForDependencies,
                )
            },
        ],
        funding,
        chain,
    }
}

impl NextToConfirm {
    /// Runs `check_recovery_transactions`. Returns whether it found an
    /// outpoint spent by another transaction, the status it gave the next
    /// transaction, and how many requests the chain stub received.
    async fn check(mut self) -> (bool, ExitTransactionStatus, usize) {
        let chain = std::sync::Arc::new(self.chain);
        let mut queries = ChainQueries::new(chain.clone());
        let diverged = check_recovery_transactions(&mut queries, &mut self.transactions)
            .await
            .unwrap();
        let requests = chain.requests.load(std::sync::atomic::Ordering::SeqCst);
        (diverged, self.transactions[1].status, requests)
    }
}

#[macros::async_test_all]
async fn check_finds_the_spent_funding_of_a_cpfp_child() {
    let mut next = next_to_confirm();
    let spender_txid = Txid::from_byte_array([2; 32]).to_string();
    next.chain.outspends.insert(
        (next.funding.txid.to_string(), next.funding.vout),
        ChainStub::spent(&spender_txid, true, Some(101)),
    );

    let (diverged, _, requests) = next.check().await;

    assert!(diverged);
    assert_eq!(
        requests, 3,
        "the transaction in a block, the outpoint of the next one's input, and the funding"
    );
}

/// The SDK could not read the chain for the next transaction while it built
/// the recovery. `check_recovery_transactions` reads every input it needs,
/// the funding of its CPFP child included, and finds it ready.
#[macros::async_test_all]
async fn check_clears_unverified_once_it_reads_what_the_transaction_needs() {
    let mut next = next_to_confirm();
    next.transactions[1].status = ExitTransactionStatus::Unverified;
    next.chain.outspends.insert(
        (next.funding.txid.to_string(), next.funding.vout),
        Outspend::Unspent,
    );

    let (diverged, status, _) = next.check().await;

    assert!(!diverged);
    assert_eq!(status, ExitTransactionStatus::Ready);
}

/// The chain stub fails the query for the funding of the next transaction's
/// CPFP child.
#[macros::async_test_all]
async fn check_reports_a_transaction_it_could_not_read_as_unverified() {
    let (diverged, status, requests) = next_to_confirm().check().await;

    assert!(!diverged);
    assert_eq!(status, ExitTransactionStatus::Unverified);
    assert_eq!(requests, 3);
}
