use bitcoin::{Txid, hashes::Hash};
use spark_wallet::tree_store_tests::create_test_node_with_parent;

use crate::{
    StoredWatchtowerExitOutput,
    chain::stub::{ChainStub, tx_paying},
};

use super::*;

#[test]
fn a_silent_payment_address_is_no_recovery_destination() {
    let result = parse_destination(
        "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv",
        Network::Mainnet,
    );
    assert!(matches!(
        result,
        Err(SdkError::InvalidInput(message))
            if message == "Silent payment addresses are not supported for fund recovery"
    ));
}

const LEAF_ID: &str = "00000000-0000-0000-0000-00000000000a";
const OTHER_LEAF_ID: &str = "00000000-0000-0000-0000-00000000000b";

fn stored_leaf(leaf_id: &str) -> LeafRecovery {
    LeafRecovery {
        leaf_id: leaf_id.to_string(),
        chain_checked_at: None,
        watchtower_exit_output: None,
        watchtower_exit_recoveries: Vec::new(),
        watchtower_exit_spend: None,
        unilateral_exit_sweep: None,
    }
}

fn in_block(txid: &str) -> ChainTransaction {
    ChainTransaction {
        txid: txid.to_string(),
        block_height: 100,
    }
}

fn by_leaf_id(exits: Vec<LeafRecovery>) -> HashMap<String, LeafRecovery> {
    exits
        .into_iter()
        .map(|leaf| (leaf.leaf_id.clone(), leaf))
        .collect()
}

#[test]
fn a_watchtower_exited_leaf_without_an_output_is_skipped() {
    let leaf = create_test_node_with_parent(LEAF_ID, None, TreeNodeStatus::WatchtowerExited);
    let skipped = |stored: Option<&LeafRecovery>, lookup: Option<&WatchtowerExitLookup>| {
        skipped_cooperative_leaf(&leaf, stored, lookup).map(|skipped| skipped.reason)
    };

    assert_eq!(
        skipped(None, Some(&WatchtowerExitLookup::NotFound)),
        Some(SkippedLeafReason::FundsNotFound)
    );
    assert_eq!(
        skipped(
            Some(&stored_leaf(LEAF_ID)),
            Some(&WatchtowerExitLookup::NotFound)
        ),
        Some(SkippedLeafReason::FundsNotFound)
    );
    assert_eq!(
        skipped(None, Some(&WatchtowerExitLookup::Pending)),
        Some(SkippedLeafReason::Unverified)
    );
    assert!(matches!(
        skipped(None, Some(&WatchtowerExitLookup::Unrecoverable)),
        Some(SkippedLeafReason::NotRecoverable { .. })
    ));
    assert_eq!(skipped(None, None), None, "an output was found");
    let recovered = LeafRecovery {
        watchtower_exit_spend: Some(in_block("recovery")),
        ..stored_leaf(LEAF_ID)
    };
    assert_eq!(
        skipped(Some(&recovered), Some(&WatchtowerExitLookup::NotFound)),
        None,
        "a finished recovery is not listed"
    );

    let on_chain = create_test_node_with_parent(LEAF_ID, None, TreeNodeStatus::OnChain);
    assert_eq!(
        skipped_cooperative_leaf(&on_chain, None, Some(&WatchtowerExitLookup::NotFound)),
        None,
        "its unilateral exit is quoted"
    );
}

#[test]
fn a_new_leaf_is_stored_unless_its_status_leaves_its_funds_open() {
    let id = |n: u8| format!("00000000-0000-0000-0000-0000000000{n:02}");
    let leaves: Vec<TreeNode> = [
        TreeNodeStatus::WatchtowerExited,
        TreeNodeStatus::OnChain,
        TreeNodeStatus::ParentExited,
        TreeNodeStatus::WatchtowerExitRecovered,
        TreeNodeStatus::Exited,
        TreeNodeStatus::WatchtowerExitRecovered,
    ]
    .into_iter()
    .zip(1u8..)
    .map(|(status, n)| create_test_node_with_parent(&id(n), None, status))
    .collect();
    // The sixth leaf has a stored recovery.
    let stored = by_leaf_id(vec![stored_leaf(&id(6))]);

    let new = new_leaves(&leaves, &stored);

    let ids = |leaves: &[TreeNode]| -> Vec<String> {
        leaves.iter().map(|leaf| leaf.id.to_string()).collect()
    };
    assert_eq!(
        new.to_recover
            .iter()
            .map(|update| update.leaf_id.clone())
            .collect::<Vec<_>>(),
        vec![id(1), id(2), id(3)]
    );
    assert!(
        new.to_recover
            .iter()
            .all(|update| update.chain_checked_at.is_none())
    );
    assert_eq!(ids(&new.recovered), vec![id(4)]);
    assert_eq!(ids(&new.exited), vec![id(5)]);
}

#[test]
fn a_leaf_too_small_to_send_out_is_stored_without_a_chain_check() {
    let leaf = |id: &str, status, value| {
        let mut leaf = create_test_node_with_parent(id, None, status);
        leaf.value = value;
        leaf
    };
    let recovered = |value| leaf(LEAF_ID, TreeNodeStatus::WatchtowerExitRecovered, value);
    let exited = |value| leaf(OTHER_LEAF_ID, TreeNodeStatus::Exited, value);

    // A recovery to a P2WPKH output is 99 vbytes, and the dust limit of
    // that output is 294 sats.
    assert!(can_be_sent_out(&recovered(393)));
    assert!(!can_be_sent_out(&recovered(392)));
    // A taproot key-path input is 57.5 vbytes.
    assert!(can_be_sent_out(&exited(59)));
    assert!(!can_be_sent_out(&exited(58)));
    // A leaf in another status gets no chain check to begin with.
    assert!(can_be_sent_out(&leaf(
        LEAF_ID,
        TreeNodeStatus::WatchtowerExited,
        1
    )));

    let new = new_leaves(&[recovered(392), exited(58)], &HashMap::new());
    assert!(new.recovered.is_empty() && new.exited.is_empty());
    assert_eq!(
        new.to_recover
            .iter()
            .map(|update| update.leaf_id.as_str())
            .collect::<Vec<_>>(),
        vec![LEAF_ID, OTHER_LEAF_ID]
    );
    let new = new_leaves(&[recovered(393), exited(59)], &HashMap::new());
    assert!(new.to_recover.is_empty());
    assert_eq!((new.recovered.len(), new.exited.len()), (1, 1));
}

#[test]
fn the_funds_to_recover_are_those_of_leaves_not_taken_out() {
    let leaf = |leaf_id: &str| {
        create_test_node_with_parent(leaf_id, None, TreeNodeStatus::WatchtowerExited)
    };
    let leaves = [leaf(LEAF_ID), leaf(OTHER_LEAF_ID)];
    let value = leaves[0].value;
    let new_leaf_ids = HashSet::from([LEAF_ID.to_string(), OTHER_LEAF_ID.to_string()]);
    let funds = |other: Option<LeafRecovery>, new_leaf_ids: &HashSet<String>| {
        let stored = by_leaf_id(std::iter::once(stored_leaf(LEAF_ID)).chain(other).collect());
        recoverable_funds(&leaves, &stored, new_leaf_ids)
    };

    assert_eq!(
        funds(Some(stored_leaf(OTHER_LEAF_ID)), &new_leaf_ids),
        (value.saturating_mul(2), 2)
    );
    assert_eq!(
        funds(Some(stored_leaf(OTHER_LEAF_ID)), &HashSet::new()),
        (value.saturating_mul(2), 0),
        "a leaf stored before is not found again"
    );
    assert_eq!(
        funds(None, &HashSet::from([LEAF_ID.to_string()])),
        (value.saturating_mul(2), 1),
        "a leaf without a stored recovery is counted"
    );
    let recovered = LeafRecovery {
        watchtower_exit_spend: Some(in_block("recovery")),
        ..stored_leaf(OTHER_LEAF_ID)
    };
    assert_eq!(funds(Some(recovered), &new_leaf_ids), (value, 1));
    let swept = LeafRecovery {
        unilateral_exit_sweep: Some(in_block("sweep")),
        ..stored_leaf(OTHER_LEAF_ID)
    };
    assert_eq!(funds(Some(swept), &new_leaf_ids), (value, 1));
}

fn stored_output() -> StoredWatchtowerExitOutput {
    StoredWatchtowerExitOutput {
        txid: Txid::from_byte_array([3u8; 32]).to_string(),
        vout: 0,
        amount_sats: 9_500,
        script_pubkey: "5120".to_string(),
        block_height: 100,
    }
}

#[test]
fn a_leaf_with_a_stored_output_and_no_check_time_is_counted_and_checked_again() {
    let leaf = create_test_node_with_parent(LEAF_ID, None, TreeNodeStatus::WatchtowerExitRecovered);
    let leaves = std::slice::from_ref(&leaf);
    let incomplete = LeafRecovery {
        watchtower_exit_output: Some(stored_output()),
        ..stored_leaf(LEAF_ID)
    };
    let complete = LeafRecovery {
        chain_checked_at: Some(1_000),
        ..incomplete.clone()
    };

    let stored = by_leaf_id(vec![incomplete]);
    let new = new_leaves(leaves, &stored);
    assert_eq!(new.recovered.len(), 1);
    assert!(new.to_recover.is_empty() && new.exited.is_empty());
    assert_eq!(
        recoverable_funds(leaves, &stored, &HashSet::new()).0,
        leaf.value
    );

    let stored = by_leaf_id(vec![complete]);
    let new = new_leaves(leaves, &stored);
    assert!(new.recovered.is_empty());
    assert_eq!(
        recoverable_funds(leaves, &stored, &HashSet::new()).0,
        leaf.value
    );
}

#[test]
fn a_leaf_without_a_looked_up_exit_is_built_on_an_assumed_output_or_fails() {
    let leaf = RecoverFundsLeaf {
        leaf_id: LEAF_ID.to_string(),
        value_sats: 10_000,
        method: RecoveryMethod::Cooperative,
    };
    let assumed = spark_wallet::WatchtowerExitOutput {
        leaf_id: create_test_node_with_parent(LEAF_ID, None, TreeNodeStatus::WatchtowerExited).id,
        outpoint: OutPoint {
            txid: Txid::from_byte_array([7u8; 32]),
            vout: 1,
        },
        tx_out: bitcoin::TxOut {
            value: Amount::from_sat(9_500),
            script_pubkey: ScriptBuf::new(),
        },
    };
    let missing = |lookup: WatchtowerExitLookup, has_assumed: bool| MissingExit {
        lookup,
        assumed: has_assumed.then(|| assumed.clone()),
    };

    // The lookup has no result: the SDK builds on the output it assumes.
    let pending = missing(WatchtowerExitLookup::Pending, true);
    let Unresolved::Exit(exit) = unresolved_exit(&leaf, Some(&pending), None, false).unwrap()
    else {
        panic!("expected an exit");
    };
    assert_eq!(exit.output, assumed);

    // The lookup shows the leaf's funds elsewhere: the leaf fails, and the
    // entry names the output the SDK assumed.
    for lookup in [
        WatchtowerExitLookup::NotFound,
        WatchtowerExitLookup::Unrecoverable,
        WatchtowerExitLookup::Unilateral,
    ] {
        let elsewhere = missing(lookup, true);
        let Unresolved::Failed(failure) =
            unresolved_exit(&leaf, Some(&elsewhere), None, false).unwrap()
        else {
            panic!("expected a failure");
        };
        assert_eq!(failure.output_txid, assumed.outpoint.txid.to_string());
        assert_eq!(failure.output_vout, 1);
        assert!(matches!(
            failure.error,
            CooperativeRecoveryError::Generic { .. }
        ));
    }

    // Without any output the prepare response does not match the wallet.
    let no_output = missing(WatchtowerExitLookup::Pending, false);
    assert!(unresolved_exit(&leaf, Some(&no_output), None, false).is_err());
    assert!(unresolved_exit(&leaf, None, None, false).is_err());

    // A leaf the wallet no longer lists still has its stored output.
    let stored = LeafRecovery {
        watchtower_exit_output: Some(stored_output()),
        ..stored_leaf(LEAF_ID)
    };
    assert!(matches!(
        unresolved_exit(&leaf, None, Some(&stored), false).unwrap(),
        Unresolved::Exit(_)
    ));
}

#[test]
fn a_finished_leaf_is_checked_always_when_named_and_else_while_not_settled() {
    let stored = by_leaf_id(vec![
        LeafRecovery {
            watchtower_exit_spend: Some(in_block("recovery")),
            ..stored_leaf(LEAF_ID)
        },
        LeafRecovery {
            unilateral_exit_sweep: Some(in_block("sweep")),
            ..stored_leaf(OTHER_LEAF_ID)
        },
    ]);
    let txids = |transactions: &[StoredInBlock]| -> HashSet<(String, bool)> {
        transactions
            .iter()
            .map(|tx| (tx.txid.clone(), tx.check_always))
            .collect()
    };

    assert_eq!(
        txids(&finished_transactions(&stored, None)),
        HashSet::from([
            ("recovery".to_string(), false),
            ("sweep".to_string(), false)
        ])
    );
    let named = HashSet::from([OTHER_LEAF_ID.to_string()]);
    assert_eq!(
        txids(&finished_transactions(&stored, Some(&named))),
        HashSet::from([("sweep".to_string(), true)])
    );
}

#[test]
fn a_named_leaf_with_a_stored_sweep_reaches_the_unilateral_prepare() {
    const THIRD_LEAF_ID: &str = "00000000-0000-0000-0000-00000000000c";
    let stored = by_leaf_id(vec![
        LeafRecovery {
            watchtower_exit_spend: Some(in_block("recovery")),
            ..stored_leaf(LEAF_ID)
        },
        LeafRecovery {
            unilateral_exit_sweep: Some(in_block("sweep")),
            ..stored_leaf(OTHER_LEAF_ID)
        },
    ]);
    let not_unilateral = HashSet::from([LEAF_ID.to_string(), OTHER_LEAF_ID.to_string()]);
    let named = vec![
        LEAF_ID.to_string(),
        OTHER_LEAF_ID.to_string(),
        THIRD_LEAF_ID.to_string(),
    ];

    assert_eq!(
        named_for_unilateral(named, &not_unilateral, &stored),
        vec![OTHER_LEAF_ID.to_string(), THIRD_LEAF_ID.to_string()]
    );
}

#[test]
fn a_leaf_is_not_finished_while_the_chain_shows_its_recovery_in_no_block() {
    let stored = || {
        by_leaf_id(vec![
            LeafRecovery {
                watchtower_exit_spend: Some(in_block("recovery")),
                ..stored_leaf(LEAF_ID)
            },
            LeafRecovery {
                unilateral_exit_sweep: Some(in_block("sweep")),
                ..stored_leaf(OTHER_LEAF_ID)
            },
        ])
    };

    // Without a result the SDK goes by storage.
    let (unchanged, moved) = after_finished_checks(stored(), &HashMap::new());
    assert_eq!(unchanged, stored());
    assert!(moved.is_empty());

    let checks = HashMap::from([
        ("recovery".to_string(), StoredCheck::NotInBlock),
        (
            "sweep".to_string(),
            StoredCheck::InBlock {
                block_height: Some(104),
            },
        ),
    ]);
    let (checked, moved) = after_finished_checks(stored(), &checks);
    assert!(!is_finished(&checked[LEAF_ID]));
    let sweep = ChainTransaction {
        txid: "sweep".to_string(),
        block_height: 104,
    };
    assert_eq!(
        checked[OTHER_LEAF_ID].unilateral_exit_sweep,
        Some(sweep.clone())
    );
    assert_eq!(
        moved,
        vec![UpdateLeafRecovery {
            leaf_id: OTHER_LEAF_ID.to_string(),
            unilateral_exit_sweep: Some(sweep),
            ..Default::default()
        }]
    );
}

#[test]
fn a_quote_looks_up_no_leaf_whose_recovery_or_sweep_is_stored() {
    let id = |n: u8| format!("00000000-0000-0000-0000-0000000000{n:02}");
    let leaves: Vec<TreeNode> = (1u8..=4)
        .map(|n| {
            create_test_node_with_parent(&id(n), None, TreeNodeStatus::WatchtowerExitRecovered)
        })
        .collect();
    let stored = by_leaf_id(vec![
        LeafRecovery {
            watchtower_exit_spend: Some(in_block("recovery")),
            ..stored_leaf(&id(1))
        },
        LeafRecovery {
            unilateral_exit_sweep: Some(in_block("sweep")),
            ..stored_leaf(&id(2))
        },
        LeafRecovery {
            watchtower_exit_output: Some(stored_output()),
            ..stored_leaf(&id(3))
        },
    ]);
    let ids = |leaves: &[TreeNode]| -> Vec<String> {
        leaves.iter().map(|leaf| leaf.id.to_string()).collect()
    };

    let (finished, open) = finished_and_open(leaves, &stored);

    assert_eq!(ids(&finished), vec![id(1), id(2)]);
    assert_eq!(ids(&open), vec![id(3), id(4)]);
}

fn unilateral(
    kind: RecoveryTxKind,
    txid: &str,
    node_id: Option<&str>,
    depends_on: &[&str],
    status: ExitTransactionStatus,
) -> RecoveryTransaction {
    RecoveryTransaction {
        kind,
        node_id: node_id.map(ToString::to_string),
        txid: txid.to_string(),
        tx_hex: String::new(),
        cpfp_tx_hex: None,
        csv_timelock_blocks: None,
        depends_on: depends_on.iter().map(ToString::to_string).collect(),
        status,
    }
}

#[test]
fn a_sweep_in_a_block_swept_the_leaves_of_the_refunds_it_spends() {
    let confirmed = ExitTransactionStatus::Confirmed {
        block_height: Some(100),
    };
    let refunds = [
        unilateral(
            RecoveryTxKind::Refund,
            "refund_a",
            Some(LEAF_ID),
            &[],
            confirmed,
        ),
        unilateral(
            RecoveryTxKind::Refund,
            "refund_b",
            Some(OTHER_LEAF_ID),
            &[],
            confirmed,
        ),
    ];
    let with_sweep = |sweep: RecoveryTransaction| -> Vec<RecoveryTransaction> {
        refunds.iter().cloned().chain([sweep]).collect()
    };
    let sweep = |status| unilateral(RecoveryTxKind::Sweep, "sweep", None, &["refund_a"], status);

    assert_eq!(
        swept_leaves(&with_sweep(sweep(confirmed))),
        vec![(LEAF_ID.to_string(), in_block("sweep"))]
    );
    // Not in a block, or in one the chain service did not name.
    for status in [
        ExitTransactionStatus::Ready,
        ExitTransactionStatus::Confirmed { block_height: None },
    ] {
        assert!(swept_leaves(&with_sweep(sweep(status))).is_empty());
    }
    assert!(swept_leaves(&refunds).is_empty());
}

fn watchtower_output() -> OutPoint {
    OutPoint {
        txid: Txid::from_byte_array([7; 32]),
        vout: 1,
    }
}

#[test]
fn a_cooperative_recovery_spends_the_output_of_its_first_input() {
    let tx = tx_paying(watchtower_output(), 9_500);
    let recovery = |tx_hex: String| RecoveryTransaction {
        kind: RecoveryTxKind::Cooperative,
        node_id: Some(LEAF_ID.to_string()),
        txid: tx.compute_txid().to_string(),
        tx_hex,
        cpfp_tx_hex: None,
        csv_timelock_blocks: None,
        depends_on: Vec::new(),
        status: ExitTransactionStatus::Ready,
    };

    assert_eq!(
        recovered_output(&recovery(serialize_hex(&tx))).unwrap(),
        watchtower_output()
    );
    assert!(recovered_output(&recovery("00".to_string())).is_err());
}

#[test]
fn a_cooperative_recovery_is_confirmed_once_any_recovery_of_its_output_is() {
    let confirmed = ExitTransactionStatus::Confirmed {
        block_height: Some(120),
    };
    let in_block = OutputSpend::InBlock {
        txid: Txid::from_byte_array([8; 32]),
        block_height: Some(120),
    };

    assert_eq!(
        cooperative_recovery_status(&in_block, true, ExitTransactionStatus::Ready),
        confirmed
    );
    // Not in a block, whatever the status was before.
    let not_in_block = [
        OutputSpend::Unspent,
        OutputSpend::InMempool(Txid::from_byte_array([8; 32])),
    ];
    for spend in &not_in_block {
        assert_eq!(
            cooperative_recovery_status(spend, true, confirmed),
            ExitTransactionStatus::Ready
        );
    }
    // Without a result the status stays as it was.
    assert_eq!(
        cooperative_recovery_status(&OutputSpend::Unknown, true, confirmed),
        confirmed
    );
    // An unverified recovery is ready only once its output is in a block.
    let unverified = ExitTransactionStatus::Unverified;
    for spend in &not_in_block {
        assert_eq!(
            cooperative_recovery_status(spend, false, unverified),
            unverified
        );
    }
    assert_eq!(
        cooperative_recovery_status(&in_block, false, unverified),
        confirmed
    );
}

fn confirmed_at(block_height: u32) -> RecoveryTransaction {
    RecoveryTransaction {
        kind: RecoveryTxKind::Sweep,
        node_id: None,
        txid: Txid::from_byte_array([8; 32]).to_string(),
        tx_hex: String::new(),
        cpfp_tx_hex: None,
        csv_timelock_blocks: None,
        depends_on: Vec::new(),
        status: ExitTransactionStatus::Confirmed {
            block_height: Some(block_height),
        },
    }
}

/// The queries of a call in which the chain service failed a request.
async fn queries_after_a_failure(tip: u32) -> ChainQueries {
    let chain = ChainStub {
        tip: Some(tip),
        ..Default::default()
    };
    let mut queries = ChainQueries::new(Arc::new(chain));
    let unknown = ChainQuery::TxConfirmed(Txid::from_byte_array([9; 32]));
    queries
        .resolve(|observed| {
            let pending = if observed.is_empty() {
                vec![unknown.clone()]
            } else {
                Vec::new()
            };
            ((), pending)
        })
        .await;
    assert!(queries.failed());
    queries
}

#[macros::async_test_all]
async fn after_a_failed_request_a_recovery_is_done_once_settled() {
    let mut queries = queries_after_a_failure(110).await;

    assert!(
        recovery_done(&[confirmed_at(100)], &mut queries).await,
        "11 blocks deep"
    );
    assert!(
        !recovery_done(&[confirmed_at(100), confirmed_at(108)], &mut queries).await,
        "the latest is 3 blocks deep"
    );
}

#[cfg(not(target_family = "wasm"))]
mod stored_funds {
    use std::sync::atomic::Ordering;

    use crate::{
        persist::sqlite::SqliteStorage, sdk::watchtower_exit::store_watchtower_exit_lookups,
    };

    use super::*;

    fn temp_storage() -> Arc<dyn Storage> {
        let mut dir = std::env::temp_dir();
        dir.push(format!("breez-recoverable-funds-{}", uuid::Uuid::new_v4()));
        Arc::new(SqliteStorage::new(&dir).expect("create sqlite storage"))
    }

    fn leaf(leaf_id: &str, status: TreeNodeStatus) -> TreeNode {
        create_test_node_with_parent(leaf_id, None, status)
    }

    /// Stores a recovery for each of `leaves` and their value as the funds
    /// to recover, as the SDK does in a sync.
    async fn store_leaves_to_recover(storage: &Arc<dyn Storage>, leaves: &[TreeNode]) {
        for leaf in leaves {
            let stored = UpdateLeafRecovery {
                leaf_id: leaf.id.to_string(),
                ..Default::default()
            };
            storage.update_leaf_recovery(stored).await.unwrap();
        }
        let (funds, _) = recoverable_funds(leaves, &HashMap::new(), &HashSet::new());
        ObjectCacheRepository::new(storage.clone())
            .save_recoverable_funds(funds)
            .await
            .unwrap();
    }

    async fn stored(storage: &Arc<dyn Storage>) -> HashMap<String, LeafRecovery> {
        leaf_recoveries(storage.as_ref()).await.unwrap()
    }

    async fn stored_funds(storage: &Arc<dyn Storage>) -> u64 {
        ObjectCacheRepository::new(storage.clone())
            .fetch_recoverable_funds()
            .await
            .unwrap()
            .unwrap_or_default()
    }

    /// Stores a sweep in a block for `leaf` and takes the leaf out of the
    /// stored funds of a wallet that lists `leaves`.
    async fn sweep_and_take_out(storage: &Arc<dyn Storage>, leaf: &TreeNode, leaves: &[TreeNode]) {
        let before = stored(storage).await;
        let swept = vec![(leaf.id.to_string(), in_block("sweep"))];
        store_finished(storage.as_ref(), &before, Vec::new(), swept).await;
        take_out_finished_leaves(storage, leaves, &before).await;
    }

    fn kept(
        kind: RecoveryTxKind,
        tx: &Transaction,
        node_id: Option<&str>,
        depends_on: &[&Transaction],
    ) -> RecoveryTransaction {
        RecoveryTransaction {
            kind,
            node_id: node_id.map(ToString::to_string),
            txid: tx.compute_txid().to_string(),
            tx_hex: serialize_hex(tx),
            cpfp_tx_hex: None,
            csv_timelock_blocks: None,
            depends_on: depends_on
                .iter()
                .map(|tx| tx.compute_txid().to_string())
                .collect(),
            status: ExitTransactionStatus::Ready,
        }
    }

    /// A chain service that shows each of `spends` in a block: the
    /// outpoint, its spender, and the height of the spender's block.
    fn chain_with(spends: &[(OutPoint, &Transaction, u32)]) -> Arc<ChainStub> {
        let outspends = spends
            .iter()
            .map(|(outpoint, spender, block_height)| {
                let spender = spender.compute_txid().to_string();
                (
                    (outpoint.txid.to_string(), outpoint.vout),
                    ChainStub::spent(&spender, true, Some(*block_height)),
                )
            })
            .collect();
        Arc::new(ChainStub {
            outspends,
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn check_takes_a_recovered_leaf_out_of_the_funds_to_recover() {
        let recovered = leaf(LEAF_ID, TreeNodeStatus::WatchtowerExitRecovered);
        let open = leaf(OTHER_LEAF_ID, TreeNodeStatus::WatchtowerExited);
        let leaves = [recovered, open.clone()];
        let storage = temp_storage();
        store_leaves_to_recover(&storage, &leaves).await;
        let before = stored(&storage).await;
        let recovery = tx_paying(watchtower_output(), 9_500);
        let mut transactions = vec![kept(
            RecoveryTxKind::Cooperative,
            &recovery,
            Some(LEAF_ID),
            &[],
        )];
        let chain = chain_with(&[(watchtower_output(), &recovery, 120)]);
        let mut queries = ChainQueries::new(chain.clone());

        let spends = check_cooperative_recoveries(&mut queries, &mut transactions)
            .await
            .unwrap();
        store_finished(storage.as_ref(), &before, spends, Vec::new()).await;
        take_out_finished_leaves(&storage, &leaves, &before).await;

        assert_eq!(stored_funds(&storage).await, open.value);
        assert_eq!(
            transactions[0].status,
            ExitTransactionStatus::Confirmed {
                block_height: Some(120)
            }
        );
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn check_takes_a_swept_leaf_out_of_the_funds_to_recover() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let open = leaf(OTHER_LEAF_ID, TreeNodeStatus::OnChain);
        let leaves = [exited, open.clone()];
        let storage = temp_storage();
        store_leaves_to_recover(&storage, &leaves).await;
        let before = stored(&storage).await;
        let node_output = OutPoint {
            txid: Txid::from_byte_array([5; 32]),
            vout: 0,
        };
        let refund = tx_paying(node_output, 900);
        let refund_output = OutPoint {
            txid: refund.compute_txid(),
            vout: 0,
        };
        let sweep = tx_paying(refund_output, 800);
        let mut transactions = vec![
            kept(RecoveryTxKind::Refund, &refund, Some(LEAF_ID), &[]),
            kept(RecoveryTxKind::Sweep, &sweep, None, &[&refund]),
        ];
        let chain = chain_with(&[(node_output, &refund, 100), (refund_output, &sweep, 101)]);
        let mut queries = ChainQueries::new(chain.clone());

        let diverged = check_recovery_transactions(&mut queries, &mut transactions)
            .await
            .unwrap();
        let swept = swept_leaves(&transactions);
        store_finished(storage.as_ref(), &before, Vec::new(), swept).await;
        take_out_finished_leaves(&storage, &leaves, &before).await;

        assert!(!diverged);
        assert_eq!(stored_funds(&storage).await, open.value);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn prepare_takes_a_recovered_leaf_out_of_the_funds_to_recover() {
        let recovered = leaf(LEAF_ID, TreeNodeStatus::WatchtowerExitRecovered);
        let open = leaf(OTHER_LEAF_ID, TreeNodeStatus::WatchtowerExited);
        let leaves = [recovered.clone(), open.clone()];
        let storage = temp_storage();
        store_leaves_to_recover(&storage, &leaves).await;
        let output = stored_output();
        let outpoint = OutPoint {
            txid: output.txid.parse().unwrap(),
            vout: output.vout,
        };
        let found_output = UpdateLeafRecovery {
            leaf_id: LEAF_ID.to_string(),
            chain_checked_at: Some(900),
            watchtower_exit_output: Some(output),
            ..Default::default()
        };
        storage.update_leaf_recovery(found_output).await.unwrap();
        let before = stored(&storage).await;
        let recovery = tx_paying(outpoint, 9_000);
        let chain = chain_with(&[(outpoint, &recovery, 101)]);
        let mut queries = ChainQueries::new(chain.clone());

        let found = store_watchtower_exit_lookups(
            std::slice::from_ref(&recovered),
            &HashMap::new(),
            true,
            &before,
            &HashSet::from([LEAF_ID.to_string()]),
            &mut queries,
            storage.as_ref(),
        )
        .await
        .unwrap();
        take_out_finished_leaves(&storage, &leaves, &before).await;

        assert!(found.exits[LEAF_ID].recovered);
        assert_eq!(stored_funds(&storage).await, open.value);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_sdk_adds_no_leaf_to_the_funds_to_recover_outside_a_sync() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let mut new = leaf(OTHER_LEAF_ID, TreeNodeStatus::OnChain);
        new.value = exited.value.saturating_mul(3);
        let storage = temp_storage();
        store_leaves_to_recover(&storage, std::slice::from_ref(&exited)).await;

        sweep_and_take_out(&storage, &exited, &[exited.clone(), new]).await;

        assert_eq!(stored_funds(&storage).await, exited.value);
    }

    #[tokio::test]
    async fn a_leaf_the_wallet_no_longer_lists_stays_in_the_funds_to_recover() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let unlisted = leaf(OTHER_LEAF_ID, TreeNodeStatus::OnChain);
        let storage = temp_storage();
        store_leaves_to_recover(&storage, &[exited.clone(), unlisted.clone()]).await;

        sweep_and_take_out(&storage, &exited, std::slice::from_ref(&exited)).await;

        assert_eq!(stored_funds(&storage).await, unlisted.value);
    }

    #[tokio::test]
    async fn the_funds_to_recover_stay_when_a_swept_leaf_was_not_among_them() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let open = leaf(OTHER_LEAF_ID, TreeNodeStatus::OnChain);
        let storage = temp_storage();
        store_leaves_to_recover(&storage, std::slice::from_ref(&open)).await;

        sweep_and_take_out(&storage, &exited, &[exited.clone(), open.clone()]).await;

        assert_eq!(stored_funds(&storage).await, open.value);
    }

    #[tokio::test]
    async fn the_funds_to_recover_stay_for_a_leaf_swept_before_the_call() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let unlisted = leaf(OTHER_LEAF_ID, TreeNodeStatus::OnChain);
        let storage = temp_storage();
        store_leaves_to_recover(&storage, std::slice::from_ref(&unlisted)).await;
        let swept = vec![(LEAF_ID.to_string(), in_block("sweep"))];
        store_finished(storage.as_ref(), &HashMap::new(), Vec::new(), swept).await;
        let before = stored(&storage).await;

        take_out_finished_leaves(&storage, std::slice::from_ref(&exited), &before).await;

        assert_eq!(stored_funds(&storage).await, unlisted.value);
    }

    #[tokio::test]
    async fn the_funds_to_recover_stay_while_the_wallet_lists_no_leaf() {
        let exited = leaf(LEAF_ID, TreeNodeStatus::Exited);
        let storage = temp_storage();
        store_leaves_to_recover(&storage, std::slice::from_ref(&exited)).await;

        sweep_and_take_out(&storage, &exited, &[]).await;

        assert_eq!(stored_funds(&storage).await, exited.value);
    }
}
