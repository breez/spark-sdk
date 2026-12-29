use spark_wallet::{SpendInfo, tree_store_tests::create_test_node_with_parent};

use crate::chain::stub::tx_paying;

use super::*;

const LEAF_ID: &str = "00000000-0000-0000-0000-00000000000a";

fn output_at(txid: &str, value_sats: u64) -> WatchtowerExitOutput {
    WatchtowerExitOutput {
        leaf_id: LEAF_ID.parse().unwrap(),
        outpoint: OutPoint {
            txid: Txid::from_str(&txid.repeat(32)).unwrap(),
            vout: 0,
        },
        tx_out: TxOut {
            value: Amount::from_sat(value_sats),
            script_pubkey: ScriptBuf::from_bytes(vec![0x51, 0x20]),
        },
    }
}

fn output() -> WatchtowerExitOutput {
    output_at("00", 10_000)
}

fn paying(value: u64) -> Transaction {
    tx_paying(output().outpoint, value)
}

fn stored_recovery(tx: &Transaction) -> WatchtowerExitRecovery {
    WatchtowerExitRecovery {
        txid: tx.compute_txid().to_string(),
        transaction_hex: serialize_hex(tx),
        output_amount_sats: paid_out(tx),
    }
}

fn stored_leaf(recoveries: &[Transaction]) -> LeafRecovery {
    LeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        chain_checked_at: None,
        watchtower_exit_output: Some(stored_output_of(&output(), 100)),
        watchtower_exit_recoveries: recoveries.iter().map(stored_recovery).collect(),
        watchtower_exit_spend: None,
        unilateral_exit_sweep: None,
    }
}

fn exit_of(output: WatchtowerExitOutput, stored: Option<&LeafRecovery>) -> WatchtowerExit {
    WatchtowerExit::new(
        LEAF_ID.to_string(),
        10_955,
        output,
        stored,
        &OutputSpend::Unspent,
        true,
    )
}

fn exit_with(recoveries: &[Transaction]) -> WatchtowerExit {
    exit_of(output(), Some(&stored_leaf(recoveries)))
}

fn spender() -> Txid {
    Txid::from_str(&"07".repeat(32)).unwrap()
}

fn in_block(block_height: Option<u32>) -> OutputSpend {
    OutputSpend::InBlock {
        txid: spender(),
        block_height,
    }
}

fn spent(output: &WatchtowerExitOutput, confirmed: bool, block_height: Option<u32>) -> Observation {
    Observation {
        query: ChainQuery::Outspend(output.outpoint),
        result: ChainResult::Spend(Some(SpendInfo {
            spender_txid: spender(),
            confirmed,
            block_height,
        })),
    }
}

fn unspent(output: &WatchtowerExitOutput) -> Observation {
    Observation {
        query: ChainQuery::Outspend(output.outpoint),
        result: ChainResult::Spend(None),
    }
}

#[test]
fn a_stored_output_reads_back_as_it_was_found() {
    let stored = stored_output_of(&output(), 100);

    assert_eq!(exited_output(LEAF_ID, &stored).unwrap(), output());
    assert_eq!(exit_with(&[]).exit_fee_sats(), 955);
}

#[test]
fn a_stored_recovery_is_the_same_transaction_signed() {
    let unsigned = paying(9_500);
    let mut signed = unsigned.clone();
    signed.input[0].witness = bitcoin::Witness::from_slice(&[[1u8; 64]]);
    let exit = exit_with(&[paying(9_000), signed.clone()]);

    assert_eq!(exit.signed_recovery(&unsigned), Some(signed));
    assert_eq!(exit.signed_recovery(&paying(9_400)), None);
}

#[test]
fn the_recovery_paying_out_the_least_pays_the_highest_fee() {
    let exit = exit_with(&[paying(9_800), paying(9_000), paying(9_500)]);

    assert_eq!(exit.highest_fee_recovery(), Some(&paying(9_000)));
    assert!(exit_with(&[]).highest_fee_recovery().is_none());
}

#[test]
fn a_recovery_or_spend_of_another_output_is_not_this_exits() {
    let other = output_at("02", 9_000);
    let mut stored = stored_leaf(&[paying(9_500), tx_paying(other.outpoint, 8_000)]);
    stored.watchtower_exit_spend = Some(ChainTransaction {
        txid: "spender".to_string(),
        block_height: 101,
    });

    let same = exit_of(output(), Some(&stored));
    assert_eq!(same.recoveries, vec![paying(9_500)]);
    assert!(same.recovered);

    let replaced = exit_of(other.clone(), Some(&stored));
    assert_eq!(replaced.recoveries, vec![tx_paying(other.outpoint, 8_000)]);
    assert!(!replaced.recovered);

    // A spend stored without an output is the spend of the recovery's input.
    stored.watchtower_exit_output = None;
    assert!(exit_of(output(), Some(&stored)).recovered);
    assert!(!exit_of(output(), None).recovered);
}

#[test]
fn a_spend_the_chain_service_shows_in_a_block_recovered_the_exit() {
    let recovered = |spend: &OutputSpend| {
        WatchtowerExit::new(LEAF_ID.to_string(), 10_955, output(), None, spend, true).recovered
    };

    assert!(recovered(&in_block(Some(101))));
    assert!(recovered(&in_block(None)));
    for spend in [
        OutputSpend::Unspent,
        OutputSpend::InMempool(spender()),
        OutputSpend::Unknown,
    ] {
        assert!(!recovered(&spend));
    }
}

#[test]
fn the_spend_of_an_output_is_read_from_its_outspend_result() {
    let output = output();
    let spend = |observed: &[Observation]| output_spend(observed, output.outpoint);

    assert_eq!(spend(&[]), OutputSpend::Unknown);
    assert_eq!(
        spend(&[Observation {
            query: ChainQuery::Outspend(output.outpoint),
            result: ChainResult::Unavailable,
        }]),
        OutputSpend::Unknown
    );
    assert_eq!(spend(&[unspent(&output)]), OutputSpend::Unspent);
    assert_eq!(
        spend(&[spent(&output, false, None)]),
        OutputSpend::InMempool(spender())
    );
    assert_eq!(
        spend(&[spent(&output, true, Some(101))]),
        in_block(Some(101))
    );
    assert_eq!(
        in_block(Some(101)).in_block(),
        Some(ChainTransaction {
            txid: spender().to_string(),
            block_height: 101,
        })
    );
    // The SDK stores a transaction only with the height of its block.
    assert_eq!(in_block(None).in_block(), None);
}

#[test]
fn an_unspent_output_needs_no_outbidding() {
    let found = recovery_to_outbid(&exit_with(&[paying(9_700)]), &OutputSpend::Unspent, None);

    assert_eq!(found, Ok(None));
}

#[test]
fn a_stored_recovery_in_the_mempool_is_outbid_on_what_it_pays() {
    let ours = paying(9_700);
    let exit = exit_with(std::slice::from_ref(&ours));

    let found = recovery_to_outbid(&exit, &OutputSpend::InMempool(ours.compute_txid()), None);

    assert_eq!(
        found,
        Ok(Some((
            ours.compute_txid(),
            Replaced {
                fee_sats: 300,
                vsize: ours.vsize() as u64,
            }
        )))
    );
}

#[test]
fn a_recovery_from_elsewhere_is_read_from_the_chain() {
    let theirs = paying(9_000);
    let spend = OutputSpend::InMempool(theirs.compute_txid());

    assert_eq!(
        recovery_to_outbid(&exit_with(&[]), &spend, Some(&theirs)),
        Ok(Some((
            theirs.compute_txid(),
            Replaced {
                fee_sats: 1_000,
                vsize: theirs.vsize() as u64,
            }
        )))
    );
    // The chain service did not return it, or returned another transaction.
    for returned in [None, Some(&paying(9_100))] {
        assert!(matches!(
            recovery_to_outbid(&exit_with(&[]), &spend, returned),
            Err(CooperativeRecoveryError::Generic { .. })
        ));
    }
}

#[test]
fn an_unknown_spend_assumes_the_highest_fee_stored_recovery() {
    let exit = exit_with(&[paying(9_800), paying(9_400)]);

    assert_eq!(
        recovery_to_outbid(&exit, &OutputSpend::Unknown, None),
        Ok(Some((
            paying(9_400).compute_txid(),
            Replaced {
                fee_sats: 600,
                vsize: paying(9_400).vsize() as u64,
            }
        )))
    );
    assert_eq!(
        recovery_to_outbid(&exit_with(&[]), &OutputSpend::Unknown, None),
        Ok(None)
    );
}

fn unsigned_with_fee(fee_sat: u64) -> UnsignedWatchtowerExitRecovery {
    let tx = paying(10_000u64.saturating_sub(fee_sat));
    UnsignedWatchtowerExitRecovery {
        fee_sat,
        vsize: tx.vsize() as u64,
        tx,
    }
}

#[test]
fn the_recovery_on_the_network_goes_out_again() {
    let ours = unsigned_with_fee(300);
    let replaced = Replaced::spending(&ours.tx, 10_000).unwrap();

    assert_eq!(outbid(&ours, ours.tx.compute_txid(), &replaced), Ok(()));
}

#[test]
fn another_recovery_has_to_outbid_the_one_on_the_network() {
    let theirs = paying(9_700);
    let replaced = Replaced::spending(&theirs, 10_000).unwrap();
    let required_fee_sats = replaced.min_replacement_fee_sats(theirs.vsize() as u64);

    let too_low = unsigned_with_fee(required_fee_sats.saturating_sub(1));
    assert_eq!(
        outbid(&too_low, theirs.compute_txid(), &replaced),
        Err(CooperativeRecoveryError::ReplacementFeeTooLow {
            required_fee_sats,
            required_fee_rate_sat_per_vbyte: required_fee_sats.div_ceil(too_low.vsize),
        })
    );
    let enough = unsigned_with_fee(required_fee_sats);
    assert_eq!(outbid(&enough, theirs.compute_txid(), &replaced), Ok(()));
}

/// A leaf whose direct tx is in a block at another fee than the one it
/// holds, with the two queries that show it.
struct ExitedLeaf {
    leaf: TreeNode,
    found: WatchtowerExitOutput,
    parent_spent: Observation,
    direct_tx: Observation,
}

fn exited_leaf(status: TreeNodeStatus) -> ExitedLeaf {
    exited_leaf_at(LEAF_ID, "03", status)
}

/// The leaf `leaf_id`, with the output of `parent_txid` as its input.
fn exited_leaf_at(leaf_id: &str, parent_txid: &str, status: TreeNodeStatus) -> ExitedLeaf {
    let mut leaf = create_test_node_with_parent(leaf_id, None, status);
    let leaf_script = ScriptBuf::new_p2tr(
        &bitcoin::secp256k1::Secp256k1::verification_only(),
        leaf.verifying_public_key.x_only_public_key().0,
        None,
    );
    let parent_output = OutPoint {
        txid: Txid::from_str(&parent_txid.repeat(32)).unwrap(),
        vout: 0,
    };
    let mut held = tx_paying(parent_output, 9_800);
    held.output[0].script_pubkey = leaf_script.clone();
    let mut confirmed = tx_paying(parent_output, 9_500);
    confirmed.output[0].script_pubkey = leaf_script;
    let found = WatchtowerExitOutput {
        leaf_id: leaf.id.clone(),
        outpoint: OutPoint {
            txid: confirmed.compute_txid(),
            vout: 0,
        },
        tx_out: confirmed.output[0].clone(),
    };
    leaf.direct_tx = Some(held);
    ExitedLeaf {
        leaf,
        found,
        parent_spent: Observation {
            query: ChainQuery::Outspend(parent_output),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: confirmed.compute_txid(),
                confirmed: true,
                block_height: Some(100),
            })),
        },
        direct_tx: Observation {
            query: ChainQuery::Transaction(confirmed.compute_txid()),
            result: ChainResult::Transaction(confirmed),
        },
    }
}

#[test]
fn a_found_output_of_a_recovered_leaf_is_checked_for_a_spend() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let leaves = [exited.leaf.clone()];
    let mut observed = vec![exited.parent_spent.clone(), exited.direct_tx.clone()];

    let (lookups, pending) = scan_outputs(&leaves, &HashMap::new(), &observed);
    assert_eq!(
        lookups[&exited.leaf.id],
        WatchtowerExitLookup::Found {
            output: exited.found.clone(),
            block_height: Some(100),
        }
    );
    assert_eq!(pending, vec![ChainQuery::Outspend(exited.found.outpoint)]);

    observed.push(unspent(&exited.found));
    assert!(
        scan_outputs(&leaves, &HashMap::new(), &observed)
            .1
            .is_empty()
    );
}

#[test]
fn a_found_output_of_a_leaf_that_is_not_recovered_is_not_checked_for_a_spend() {
    let exited = exited_leaf(TreeNodeStatus::OnChain);
    let leaves = [exited.leaf.clone()];
    let observed = vec![exited.parent_spent.clone(), exited.direct_tx.clone()];

    let (lookups, pending) = scan_outputs(&leaves, &HashMap::new(), &observed);
    assert_eq!(lookups[&exited.leaf.id], found(&exited, Some(100)));
    assert!(pending.is_empty());

    // The operators report the leaf as recovered since the wallet last
    // listed it.
    let mut recovered = exited.leaf.clone();
    recovered.status = TreeNodeStatus::WatchtowerExitRecovered;
    let nodes = HashMap::from([(recovered.id.clone(), recovered)]);
    assert_eq!(
        scan_outputs(&leaves, &nodes, &observed).1,
        vec![ChainQuery::Outspend(exited.found.outpoint)]
    );
}

fn found(exited: &ExitedLeaf, block_height: Option<u32>) -> WatchtowerExitLookup {
    WatchtowerExitLookup::Found {
        output: exited.found.clone(),
        block_height,
    }
}

fn stored_with(output: Option<StoredWatchtowerExitOutput>) -> LeafRecovery {
    LeafRecovery {
        watchtower_exit_output: output,
        ..stored_leaf(&[])
    }
}

#[test]
fn an_output_found_in_a_block_is_stored_with_the_recovery_in_a_block() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let in_block_output = stored_output_of(&exited.found, 100);
    let looked_up = |stored: Option<&LeafRecovery>, observed: &[Observation]| {
        looked_up_exit(
            &exited.leaf,
            true,
            found(&exited, Some(100)),
            stored,
            observed,
            1_000,
        )
        .unwrap()
    };
    let update = |spend| UpdateLeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        chain_checked_at: Some(1_000),
        watchtower_exit_output: Some(in_block_output.clone()),
        watchtower_exit_spend: spend,
        ..Default::default()
    };
    let recovery = ChainTransaction {
        txid: spender().to_string(),
        block_height: 101,
    };

    let new = looked_up(None, &[unspent(&exited.found)]);
    assert_eq!(new.update, Some(update(None)));
    let exit = new.exit.unwrap();
    assert_eq!(exit.output, exited.found);
    assert!(!exit.recovered);

    let recovered = looked_up(None, &[spent(&exited.found, true, Some(101))]);
    assert_eq!(recovered.update, Some(update(Some(recovery.clone()))));
    assert!(recovered.exit.unwrap().recovered);

    // The SDK does not store again what storage already holds.
    let stored = LeafRecovery {
        chain_checked_at: Some(900),
        watchtower_exit_spend: Some(recovery),
        ..stored_with(Some(in_block_output.clone()))
    };
    let same = looked_up(Some(&stored), &[spent(&exited.found, true, Some(101))]);
    assert_eq!(same.update, None);
    assert!(same.exit.unwrap().recovered);

    // An output stored without a check time gets its check time.
    let unchecked = stored_with(Some(in_block_output.clone()));
    let checked = looked_up(Some(&unchecked), &[unspent(&exited.found)]);
    assert_eq!(checked.update, Some(update(None)));

    // The SDK replaces the stored output with another one it finds.
    let other = stored_with(Some(stored_output_of(&output(), 90)));
    let replaced = looked_up(Some(&other), &[unspent(&exited.found)]);
    assert_eq!(replaced.update, Some(update(None)));
    assert_eq!(replaced.exit.unwrap().output, exited.found);
}

#[test]
fn a_lookup_stores_a_found_output_before_its_spend_is_known() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let in_block_output = stored_output_of(&exited.found, 100);
    // No query for the spend of the output has a result.
    let looked_up = |stored: Option<&LeafRecovery>| {
        looked_up_exit(
            &exited.leaf,
            true,
            found(&exited, Some(100)),
            stored,
            &[],
            1_000,
        )
        .unwrap()
    };
    let output_alone = Some(UpdateLeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        watchtower_exit_output: Some(in_block_output.clone()),
        ..Default::default()
    });

    let new = looked_up(None);
    assert_eq!(new.update, output_alone);
    assert!(!new.exit.unwrap().recovered);
    assert_eq!(looked_up(Some(&stored_with(None))).update, output_alone);
    let other = stored_with(Some(stored_output_of(&output(), 90)));
    assert_eq!(looked_up(Some(&other)).update, output_alone);

    // Storage holds the output already, with or without a check time.
    let unchecked = stored_with(Some(in_block_output.clone()));
    assert_eq!(looked_up(Some(&unchecked)).update, None);
    let checked = LeafRecovery {
        chain_checked_at: Some(900),
        ..unchecked
    };
    assert_eq!(looked_up(Some(&checked)).update, None);
}

#[test]
fn the_check_of_a_leaf_that_is_not_recovered_is_complete_once_its_output_is_found() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);

    let looked_up = looked_up_exit(
        &exited.leaf,
        false,
        found(&exited, Some(100)),
        None,
        &[],
        1_000,
    )
    .unwrap();

    assert_eq!(
        looked_up.update,
        Some(UpdateLeafRecovery {
            leaf_id: LEAF_ID.to_string(),
            chain_checked_at: Some(1_000),
            watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
            ..Default::default()
        })
    );
    assert!(!looked_up.exit.unwrap().recovered);
}

#[test]
fn a_spend_is_only_stored_with_the_output_it_spends() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let spend_in_block = [spent(&exited.found, true, Some(101))];
    // The chain service did not name the block of the output's transaction.
    let looked_up = |stored: Option<&LeafRecovery>| {
        looked_up_exit(
            &exited.leaf,
            true,
            found(&exited, None),
            stored,
            &spend_in_block,
            1_000,
        )
        .unwrap()
    };
    let spend = Some(ChainTransaction {
        txid: spender().to_string(),
        block_height: 101,
    });

    let update = looked_up(None).update.unwrap();
    assert_eq!(
        (update.watchtower_exit_output, update.watchtower_exit_spend),
        (None, spend)
    );

    let other = stored_with(Some(stored_output_of(&output(), 90)));
    let on_other = looked_up(Some(&other));
    assert_eq!(on_other.update, None);
    assert!(on_other.exit.unwrap().recovered);
}

#[test]
fn a_stored_output_takes_precedence_over_the_direct_tx_the_node_holds() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);
    let held = output_at("05", 9_800);
    let stored = stored_with(Some(stored_output_of(&exited.found, 100)));
    let looked_up = |lookup: WatchtowerExitLookup, stored: Option<&LeafRecovery>| {
        looked_up_exit(&exited.leaf, false, lookup, stored, &[], 1_000).unwrap()
    };

    for lookup in [
        WatchtowerExitLookup::Unconfirmed(held.clone()),
        WatchtowerExitLookup::NotFound,
        WatchtowerExitLookup::Pending,
    ] {
        let found = looked_up(lookup, Some(&stored));
        assert_eq!(found.update, None);
        assert_eq!(found.exit.unwrap().output, exited.found);
    }

    let unconfirmed = looked_up(WatchtowerExitLookup::Unconfirmed(held.clone()), None);
    assert_eq!(unconfirmed.update, None);
    let unconfirmed = unconfirmed.exit.unwrap();
    assert_eq!(unconfirmed.output, held);
    // The SDK saw only the stored output in a block.
    assert!(!unconfirmed.output_in_block);
    let stored_exit = looked_up(WatchtowerExitLookup::Pending, Some(&stored));
    assert!(stored_exit.exit.unwrap().output_in_block);
}

#[test]
fn a_lookup_without_an_output_is_what_the_leaf_is_left_with() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);

    for lookup in [
        WatchtowerExitLookup::Unrecoverable,
        WatchtowerExitLookup::Unilateral,
        WatchtowerExitLookup::NotFound,
        WatchtowerExitLookup::Pending,
    ] {
        for stored in [None, Some(stored_with(None))] {
            let found = looked_up_exit(
                &exited.leaf,
                false,
                lookup.clone(),
                stored.as_ref(),
                &[],
                1_000,
            )
            .unwrap();
            assert_eq!(found.update, None);
            assert_eq!(found.exit, Err(lookup.clone()));
        }
    }
}

#[test]
fn a_leaf_without_its_ancestors_is_not_looked_for() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);
    let on_chain = exited_leaf(TreeNodeStatus::OnChain);
    let not_found = Some(WatchtowerExitLookup::NotFound);

    assert_eq!(
        lookup_with(not_found.clone(), &exited.leaf, false),
        WatchtowerExitLookup::Pending
    );
    assert_eq!(
        lookup_with(not_found.clone(), &exited.leaf, true),
        WatchtowerExitLookup::NotFound
    );
    assert_eq!(
        lookup_with(not_found, &on_chain.leaf, false),
        WatchtowerExitLookup::NotFound
    );
    assert_eq!(
        lookup_with(Some(found(&exited, Some(100))), &exited.leaf, false),
        found(&exited, Some(100))
    );
    assert_eq!(
        lookup_with(None, &exited.leaf, true),
        WatchtowerExitLookup::Pending
    );
}

fn check_of(exited: &ExitedLeaf, fetched: &[Observation]) -> Vec<UpdateLeafRecovery> {
    recovered_leaf_checks(
        std::slice::from_ref(&exited.leaf),
        &HashMap::new(),
        &HashMap::new(),
        fetched,
        1_000,
    )
}

#[test]
fn a_recovered_leaf_is_stored_with_its_output_and_the_recovery_in_a_block() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let found = vec![exited.parent_spent.clone(), exited.direct_tx.clone()];
    let stored = |spend| UpdateLeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        chain_checked_at: Some(1_000),
        watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
        watchtower_exit_spend: spend,
        ..Default::default()
    };
    let checked = |outspend: Observation| {
        let mut fetched = found.clone();
        fetched.push(outspend);
        check_of(&exited, &fetched)
    };

    assert_eq!(
        checked(spent(&exited.found, true, Some(101))),
        vec![stored(Some(ChainTransaction {
            txid: spender().to_string(),
            block_height: 101,
        }))]
    );
    // With a recovery in the mempool, or none, the funds stay in the total.
    assert_eq!(
        checked(spent(&exited.found, false, None)),
        vec![stored(None)]
    );
    assert_eq!(checked(unspent(&exited.found)), vec![stored(None)]);
}

#[test]
fn a_recovered_leaf_without_a_found_output_is_left_for_the_next_sync() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);

    for fetched in [Vec::new(), vec![exited.parent_spent.clone()]] {
        assert!(check_of(&exited, &fetched).is_empty());
    }
}

#[test]
fn a_found_output_is_stored_before_its_spend_is_known() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let found = vec![exited.parent_spent.clone(), exited.direct_tx.clone()];
    let output_alone = vec![UpdateLeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
        ..Default::default()
    }];

    assert_eq!(check_of(&exited, &found), output_alone);
    // The SDK stores a transaction only with the height of its block.
    let unnamed_block = [found, vec![spent(&exited.found, true, None)]].concat();
    assert_eq!(check_of(&exited, &unnamed_block), output_alone);
}

#[test]
fn a_leaf_with_a_stored_output_needs_only_the_spend_of_that_output() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let leaves = [exited.leaf.clone()];
    let nodes = HashMap::new();
    let stored = HashMap::from([(
        LEAF_ID.to_string(),
        LeafRecovery {
            watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
            ..stored_leaf(&[])
        },
    )]);
    let checked = |spend| UpdateLeafRecovery {
        leaf_id: LEAF_ID.to_string(),
        chain_checked_at: Some(1_000),
        watchtower_exit_spend: spend,
        ..Default::default()
    };
    let check =
        |fetched: &[Observation]| recovered_leaf_checks(&leaves, &nodes, &stored, fetched, 1_000);

    assert_eq!(
        recovered_leaf_queries(&leaves, &nodes, &stored, &[]),
        vec![ChainQuery::Outspend(exited.found.outpoint)]
    );
    assert!(check(&[]).is_empty());
    assert_eq!(check(&[unspent(&exited.found)]), vec![checked(None)]);
    assert_eq!(
        check(&[spent(&exited.found, true, Some(101))]),
        vec![checked(Some(ChainTransaction {
            txid: spender().to_string(),
            block_height: 101,
        }))]
    );
}

#[cfg(not(target_family = "wasm"))]
mod stored_checks {
    use std::sync::{Arc, atomic::Ordering};

    use crate::{
        chain::{Outspend, stub::ChainStub},
        persist::sqlite::SqliteStorage,
    };

    use super::*;

    fn temp_storage() -> SqliteStorage {
        let mut dir = std::env::temp_dir();
        dir.push(format!("breez-recovered-leaves-{}", uuid::Uuid::new_v4()));
        SqliteStorage::new(&dir).expect("create sqlite storage")
    }

    /// A chain service that returns `known` and fails every other request.
    fn chain_knowing(known: &[Observation]) -> Arc<ChainStub> {
        let mut chain = ChainStub::default();
        for observation in known {
            match (&observation.query, &observation.result) {
                (ChainQuery::Outspend(outpoint), ChainResult::Spend(spend)) => {
                    let outspend = spend.as_ref().map_or(Outspend::Unspent, |spend| {
                        ChainStub::spent(
                            &spend.spender_txid.to_string(),
                            spend.confirmed,
                            spend.block_height,
                        )
                    });
                    chain
                        .outspends
                        .insert((outpoint.txid.to_string(), outpoint.vout), outspend);
                }
                (ChainQuery::Transaction(txid), ChainResult::Transaction(tx)) => {
                    chain
                        .transactions
                        .insert(txid.to_string(), serialize_hex(tx));
                }
                other => panic!("the stub cannot return {other:?}"),
            }
        }
        Arc::new(chain)
    }

    /// The observations that complete the check of `leaf`, with its output
    /// unspent.
    fn all_of(leaf: &ExitedLeaf) -> Vec<Observation> {
        vec![
            leaf.parent_spent.clone(),
            leaf.direct_tx.clone(),
            unspent(&leaf.found),
        ]
    }

    async fn stored_in(storage: &SqliteStorage) -> HashMap<String, LeafRecovery> {
        storage
            .list_leaf_recoveries()
            .await
            .unwrap()
            .into_iter()
            .map(|leaf| (leaf.leaf_id.clone(), leaf))
            .collect()
    }

    fn leaf_number(number: u8) -> ExitedLeaf {
        exited_leaf_at(
            &format!("00000000-0000-0000-0000-0000000000{number:02}"),
            &format!("{:02x}", number.saturating_add(0x10)),
            TreeNodeStatus::WatchtowerExitRecovered,
        )
    }

    #[tokio::test]
    async fn a_failed_request_keeps_the_found_output_and_the_next_sync_continues_from_it() {
        let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
        let leaves = [exited.leaf.clone()];
        let storage = temp_storage();

        // The chain service fails the request for the spend of the output.
        let chain = chain_knowing(&[exited.parent_spent.clone(), exited.direct_tx.clone()]);
        let mut queries = ChainQueries::for_sync(chain.clone());
        let complete = store_recovered_leaf_checks(
            &leaves,
            &HashMap::new(),
            &HashMap::new(),
            &mut queries,
            &storage,
        )
        .await;

        let stored = stored_in(&storage).await;
        assert!(complete.is_empty());
        assert_eq!(chain.requests.load(Ordering::SeqCst), 3);
        assert_eq!(
            stored[LEAF_ID].watchtower_exit_output,
            Some(stored_output_of(&exited.found, 100))
        );
        assert_eq!(stored[LEAF_ID].chain_checked_at, None);

        let chain = chain_knowing(&[spent(&exited.found, true, Some(101))]);
        let mut queries = ChainQueries::for_sync(chain.clone());
        let complete =
            store_recovered_leaf_checks(&leaves, &HashMap::new(), &stored, &mut queries, &storage)
                .await;

        let stored = stored_in(&storage).await;
        assert_eq!(complete, vec![LEAF_ID.to_string()]);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
        assert!(stored[LEAF_ID].chain_checked_at.is_some());
        assert_eq!(
            stored[LEAF_ID].watchtower_exit_spend,
            Some(ChainTransaction {
                txid: spender().to_string(),
                block_height: 101,
            })
        );
    }

    #[tokio::test]
    async fn a_lookup_keeps_the_found_output_and_a_later_one_falls_back_on_it() {
        let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
        let leaves = [exited.leaf.clone()];
        let storage = temp_storage();

        // The chain service fails the request for the spend of the output.
        let chain = chain_knowing(&[exited.parent_spent.clone(), exited.direct_tx.clone()]);
        let mut queries = ChainQueries::new(chain.clone());
        let found = store_watchtower_exit_lookups(
            &leaves,
            &HashMap::new(),
            true,
            &HashMap::new(),
            &HashSet::new(),
            &mut queries,
            &storage,
        )
        .await
        .unwrap();

        let stored = stored_in(&storage).await;
        assert_eq!(chain.requests.load(Ordering::SeqCst), 3);
        assert_eq!(found.exits[LEAF_ID].output, exited.found);
        assert_eq!(
            stored[LEAF_ID].watchtower_exit_output,
            Some(stored_output_of(&exited.found, 100))
        );
        assert_eq!(stored[LEAF_ID].chain_checked_at, None);

        // The chain service fails every request.
        let chain = chain_knowing(&[]);
        let mut queries = ChainQueries::new(chain.clone());
        let found = store_watchtower_exit_lookups(
            &leaves,
            &HashMap::new(),
            true,
            &stored,
            &HashSet::new(),
            &mut queries,
            &storage,
        )
        .await
        .unwrap();

        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
        assert_eq!(found.exits[LEAF_ID].output, exited.found);
        assert!(found.missing.is_empty());
    }

    #[tokio::test]
    async fn a_lookup_takes_a_stored_output_and_only_checks_its_spend() {
        let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
        let mut not_recovered = exited.leaf.clone();
        not_recovered.status = TreeNodeStatus::WatchtowerExited;
        let storage = temp_storage();
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                leaf_id: LEAF_ID.to_string(),
                chain_checked_at: Some(900),
                watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
                ..Default::default()
            })
            .await
            .unwrap();
        let stored = stored_in(&storage).await;
        let from_storage = HashSet::from([LEAF_ID.to_string()]);
        let lookup = |leaf: TreeNode, chain: Arc<ChainStub>| {
            let (stored, from_storage, storage) = (&stored, &from_storage, &storage);
            async move {
                let mut queries = ChainQueries::new(chain);
                store_watchtower_exit_lookups(
                    &[leaf],
                    &HashMap::new(),
                    true,
                    stored,
                    from_storage,
                    &mut queries,
                    storage,
                )
                .await
                .unwrap()
            }
        };

        // No transaction has the output of a leaf that is not recovered as
        // an input.
        let chain = chain_knowing(&[]);
        let found = lookup(not_recovered, chain.clone()).await;
        assert_eq!(chain.requests.load(Ordering::SeqCst), 0);
        assert_eq!(found.exits[LEAF_ID].output, exited.found);

        let chain = chain_knowing(&[spent(&exited.found, true, Some(101))]);
        let found = lookup(exited.leaf.clone(), chain.clone()).await;
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
        assert!(found.exits[LEAF_ID].recovered);
        assert_eq!(
            stored_in(&storage).await[LEAF_ID].watchtower_exit_spend,
            Some(ChainTransaction {
                txid: spender().to_string(),
                block_height: 101,
            })
        );
    }

    #[tokio::test]
    async fn prepare_takes_a_stored_output_the_chain_still_shows_in_a_block() {
        let settled = leaf_number(1);
        let moved = leaf_number(2);
        let dropped = leaf_number(3);
        let leaves = [
            settled.leaf.clone(),
            moved.leaf.clone(),
            dropped.leaf.clone(),
        ];
        let storage = temp_storage();
        for (exited, block_height) in [(&settled, 100), (&moved, 103), (&dropped, 103)] {
            storage
                .update_leaf_recovery(UpdateLeafRecovery {
                    leaf_id: exited.leaf.id.to_string(),
                    chain_checked_at: Some(900),
                    watchtower_exit_output: Some(stored_output_of(&exited.found, block_height)),
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let stored = stored_in(&storage).await;
        let ids = |exited: &[&ExitedLeaf]| -> HashSet<String> {
            exited.iter().map(|e| e.leaf.id.to_string()).collect()
        };

        // The tip is at 105, so an output at 100 is six blocks deep.
        let chain = Arc::new(ChainStub {
            tip: Some(105),
            heights: HashMap::from([(moved.found.outpoint.txid.to_string(), 104)]),
            not_in_block: HashSet::from([dropped.found.outpoint.txid.to_string()]),
            ..Default::default()
        });
        let mut queries = ChainQueries::new(chain.clone());
        let from_storage = outputs_from_storage(&leaves, &stored, &mut queries, &storage).await;

        assert_eq!(from_storage, ids(&[&settled, &moved]));
        // The tip, and the two transactions that are not settled.
        assert_eq!(chain.requests.load(Ordering::SeqCst), 3);
        let moved_id = moved.leaf.id.to_string();
        assert_eq!(
            stored_in(&storage).await[&moved_id].watchtower_exit_output,
            Some(stored_output_of(&moved.found, 104))
        );

        // Without the tip the SDK takes every stored output as it is.
        let chain = Arc::new(ChainStub::default());
        let mut queries = ChainQueries::new(chain.clone());
        let from_storage = outputs_from_storage(&leaves, &stored, &mut queries, &storage).await;
        assert_eq!(from_storage, ids(&[&settled, &moved, &dropped]));
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_spend_of_an_output_is_requested_only_once_a_recovery_is_cosigned() {
        let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);
        let exit = |recovery_cosigned| {
            WatchtowerExit::new(
                LEAF_ID.to_string(),
                exited.leaf.value,
                exited.found.clone(),
                None,
                &OutputSpend::Unknown,
                recovery_cosigned,
            )
        };
        let chain = chain_knowing(&[spent(&exited.found, true, Some(101))]);
        let mut queries = ChainQueries::new(chain.clone());

        let spend = exit_output_spend(&exit(false), &mut queries).await;
        assert_eq!(spend, OutputSpend::Unspent);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 0);

        let spend = exit_output_spend(&exit(true), &mut queries).await;
        assert!(matches!(spend, OutputSpend::InBlock { .. }));
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_stored_recovery_shows_a_cosign_before_the_leaf_status_does() {
        let exited = exited_leaf(TreeNodeStatus::WatchtowerExited);
        let first = tx_paying(exited.found.outpoint, 9_000);
        let storage = temp_storage();
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                leaf_id: LEAF_ID.to_string(),
                chain_checked_at: Some(900),
                watchtower_exit_output: Some(stored_output_of(&exited.found, 100)),
                watchtower_exit_recovery: Some(stored_recovery(&first)),
                ..Default::default()
            })
            .await
            .unwrap();
        let stored = stored_in(&storage).await;
        let from_storage = HashSet::from([LEAF_ID.to_string()]);
        let chain = chain_knowing(&[Observation {
            query: ChainQuery::Outspend(exited.found.outpoint),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: first.compute_txid(),
                confirmed: false,
                block_height: None,
            })),
        }]);
        let mut queries = ChainQueries::new(chain.clone());
        let found = store_watchtower_exit_lookups(
            std::slice::from_ref(&exited.leaf),
            &HashMap::new(),
            true,
            &stored,
            &from_storage,
            &mut queries,
            &storage,
        )
        .await
        .unwrap();
        assert_eq!(chain.requests.load(Ordering::SeqCst), 0);

        let spend = exit_output_spend(&found.exits[LEAF_ID], &mut queries).await;

        assert_eq!(spend, OutputSpend::InMempool(first.compute_txid()));
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);

        // A recovery of another output is no co-sign of this one.
        let other = WatchtowerExit::new(
            LEAF_ID.to_string(),
            exited.leaf.value,
            exited.found.clone(),
            Some(&stored_leaf(&[paying(9_000)])),
            &OutputSpend::Unknown,
            false,
        );
        let chain = chain_knowing(&[]);
        let mut queries = ChainQueries::new(chain.clone());
        let spend = exit_output_spend(&other, &mut queries).await;
        assert_eq!(spend, OutputSpend::Unspent);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 0);
    }

    /// A leaf below an on-chain split node whose direct tx has an output for
    /// the leaf's key.
    struct BelowSplitNode {
        leaf: TreeNode,
        split: TreeNode,
        /// The output for the leaf in the direct tx the split node holds.
        held: WatchtowerExitOutput,
        /// The spend of the split node's input by that direct tx, in a block.
        split_spent: Observation,
    }

    impl BelowSplitNode {
        fn nodes(&self) -> HashMap<TreeNodeId, TreeNode> {
            HashMap::from([
                (self.leaf.id.clone(), self.leaf.clone()),
                (self.split.id.clone(), self.split.clone()),
            ])
        }
    }

    fn below_split_node(leaf_status: TreeNodeStatus) -> BelowSplitNode {
        let split_id = "00000000-0000-0000-0000-00000000000c";
        let outpoint = |byte: &str| OutPoint {
            txid: Txid::from_str(&byte.repeat(32)).unwrap(),
            vout: 0,
        };
        let mut leaf = create_test_node_with_parent(LEAF_ID, Some(split_id), leaf_status);
        let leaf_script = ScriptBuf::new_p2tr(
            &bitcoin::secp256k1::Secp256k1::verification_only(),
            leaf.verifying_public_key.x_only_public_key().0,
            None,
        );
        let mut own = tx_paying(outpoint("05"), 9_800);
        own.output[0].script_pubkey = leaf_script.clone();
        leaf.direct_tx = Some(own);
        let mut direct_tx = tx_paying(outpoint("06"), 9_900);
        direct_tx.output[0].script_pubkey = leaf_script;
        let mut split = create_test_node_with_parent(split_id, None, TreeNodeStatus::OnChain);
        split.direct_tx = Some(direct_tx.clone());
        let held = WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: direct_tx.compute_txid(),
                vout: 0,
            },
            tx_out: direct_tx.output[0].clone(),
        };
        let split_spent = Observation {
            query: ChainQuery::Outspend(outpoint("06")),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: direct_tx.compute_txid(),
                confirmed: true,
                block_height: Some(100),
            })),
        };
        BelowSplitNode {
            leaf,
            split,
            held,
            split_spent,
        }
    }

    #[tokio::test]
    async fn a_recovered_leaf_below_an_on_chain_split_node_takes_two_requests() {
        let exited = below_split_node(TreeNodeStatus::WatchtowerExitRecovered);
        // The split node's direct tx is in a block, and nothing spent its
        // output.
        let chain = chain_knowing(&[exited.split_spent.clone(), unspent(&exited.held)]);
        let storage = temp_storage();
        let mut queries = ChainQueries::for_sync(chain.clone());

        let complete = store_recovered_leaf_checks(
            std::slice::from_ref(&exited.leaf),
            &exited.nodes(),
            &HashMap::new(),
            &mut queries,
            &storage,
        )
        .await;

        assert_eq!(complete, vec![LEAF_ID.to_string()]);
        // The input of the split node, and the spend of the output found.
        assert_eq!(chain.requests.load(Ordering::SeqCst), 2);
        assert_eq!(
            stored_in(&storage).await[LEAF_ID].watchtower_exit_output,
            Some(stored_output_of(&exited.held, 100))
        );
    }

    #[tokio::test]
    async fn a_lookup_over_stored_ancestors_assumes_an_output_and_rules_none_out() {
        let exited = below_split_node(TreeNodeStatus::WatchtowerExited);
        let leaves = std::slice::from_ref(&exited.leaf);
        let storage = temp_storage();
        // The chain service fails every request.
        let lookup = |nodes: HashMap<TreeNodeId, TreeNode>, ancestors_current: bool| {
            let storage = &storage;
            async move {
                let mut queries = ChainQueries::new(chain_knowing(&[]));
                store_watchtower_exit_lookups(
                    leaves,
                    &nodes,
                    ancestors_current,
                    &HashMap::new(),
                    &HashSet::new(),
                    &mut queries,
                    storage,
                )
                .await
                .unwrap()
            }
        };

        let found = lookup(exited.nodes(), false).await;
        assert_eq!(found.exits[LEAF_ID].output, exited.held);
        assert!(stored_in(&storage).await.is_empty());

        // The stored split node has the status of before the exit.
        let mut stale = exited.nodes();
        if let Some(split) = stale.get_mut(&exited.split.id) {
            split.status = TreeNodeStatus::SplitLocked;
        }
        let found = lookup(stale.clone(), false).await;
        assert_eq!(found.missing[LEAF_ID].lookup, WatchtowerExitLookup::Pending);
        assert_eq!(found.missing[LEAF_ID].assumed, None);
        let found = lookup(stale, true).await;
        assert_eq!(
            found.missing[LEAF_ID].lookup,
            WatchtowerExitLookup::NotFound
        );
    }

    #[tokio::test]
    async fn a_sync_stores_the_batches_it_finished_and_the_next_one_checks_the_rest() {
        let exited: Vec<ExitedLeaf> = (0..12).map(leaf_number).collect();
        let leaves: Vec<TreeNode> = exited.iter().map(|exited| exited.leaf.clone()).collect();
        let storage = temp_storage();

        // The chain service fails every request for the last two leaves, which
        // are in the second batch.
        let known: Vec<Observation> = exited.iter().take(10).flat_map(all_of).collect();
        let chain = chain_knowing(&known);
        let mut queries = ChainQueries::for_sync(chain.clone());
        let complete = store_recovered_leaf_checks(
            &leaves,
            &HashMap::new(),
            &HashMap::new(),
            &mut queries,
            &storage,
        )
        .await;

        let stored = stored_in(&storage).await;
        assert_eq!(complete.len(), 10);
        assert_eq!(stored.len(), 10);
        assert!(stored.values().all(|leaf| leaf.chain_checked_at.is_some()));
        // Three requests for each leaf of the first batch, and the one that
        // failed.
        assert_eq!(chain.requests.load(Ordering::SeqCst), 31);

        let known: Vec<Observation> = exited.iter().skip(10).flat_map(all_of).collect();
        let chain = chain_knowing(&known);
        let mut queries = ChainQueries::for_sync(chain.clone());
        let complete = store_recovered_leaf_checks(
            &leaves[10..],
            &HashMap::new(),
            &stored,
            &mut queries,
            &storage,
        )
        .await;

        assert_eq!(complete.len(), 2);
        assert_eq!(stored_in(&storage).await.len(), 12);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 6);
    }
}

#[test]
fn a_recovered_leaf_the_chain_shows_no_output_for_stays_to_recover() {
    let exited = exited_leaf(TreeNodeStatus::WatchtowerExitRecovered);
    let fetched = [Observation {
        query: exited.parent_spent.query.clone(),
        result: ChainResult::Spend(None),
    }];

    assert_eq!(
        check_of(&exited, &fetched),
        vec![UpdateLeafRecovery {
            leaf_id: LEAF_ID.to_string(),
            chain_checked_at: Some(1_000),
            ..Default::default()
        }]
    );
}
