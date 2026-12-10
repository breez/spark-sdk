use super::*;
use bitcoin::{
    Amount, CompressedPublicKey, ScriptBuf, Sequence, TxIn, TxOut, absolute::LockTime,
    hashes::Hash, secp256k1::PublicKey, transaction::Version,
};
use spark::{
    Identifier,
    services::UnilateralExitSelectedLeaf,
    tree::{SigningKeyshare, TreeNodeStatus},
};
use std::str::FromStr;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const PK: &str = "02e6642fd69bd211f93f7f1f36ca51a26a5290eb2dd1b0d8279a87bb0d480c8443";

fn pubkey() -> PublicKey {
    PublicKey::from_str(PK).unwrap()
}

fn tx_spending(prev: OutPoint, nonce: u32) -> Transaction {
    Transaction {
        version: Version::TWO,
        lock_time: LockTime::from_height(nonce).unwrap(),
        input: vec![TxIn {
            previous_output: prev,
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(10_000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

fn treenode(id: &str, parent: Option<&str>, node_tx: Transaction, vout: u32) -> TreeNode {
    let pk = pubkey();
    TreeNode {
        id: TreeNodeId::from_str(id).unwrap(),
        tree_id: "t".to_string(),
        value: 100_000,
        parent_node_id: parent.map(|p| TreeNodeId::from_str(p).unwrap()),
        node_tx,
        refund_tx: None,
        direct_tx: None,
        direct_refund_tx: None,
        direct_from_cpfp_refund_tx: None,
        vout,
        verifying_public_key: pk,
        owner_identity_public_key: Some(pk),
        signing_keyshare: SigningKeyshare {
            public_key: pk,
            owner_identifiers: vec![Identifier::try_from(1u16).unwrap()],
            threshold: 2,
        },
        status: TreeNodeStatus::Available,
    }
}

fn leaf_addr() -> Address {
    Address::p2wpkh(&CompressedPublicKey(pubkey()), bitcoin::Network::Regtest)
}

fn id(s: &str) -> TreeNodeId {
    TreeNodeId::from_str(s).unwrap()
}

fn prepared_of(root: TreeNode, leaf: TreeNode) -> UnilateralExitPlan {
    let leaf_id = leaf.id.clone();
    UnilateralExitPlan {
        selected_leaves: vec![UnilateralExitSelectedLeaf {
            id: leaf_id,
            value: 0,
            estimated_cost: 0,
            cpfp_cost: 0,
            refund_fee: 0,
            funding: Vec::new(),
        }],
        fan_out_psbt: None,
        funding: Vec::new(),
        tree_nodes: to_node_map(vec![root, leaf]),
    }
}

fn funding(outpoint: OutPoint, value: u64, script: ScriptBuf) -> CpfpInput {
    CpfpInput {
        outpoint,
        witness_utxo: TxOut {
            value: Amount::from_sat(value),
            script_pubkey: script,
        },
        signed_input_weight: 272,
    }
}

/// A caller can hand back the outpoint it was given, spent or not: what the
/// spend produced at the same script is theirs, and is what funds the rest.
#[test]
fn scan_funding_follows_a_spend_to_what_it_produced() {
    let script = leaf_addr().script_pubkey();
    let original = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let elsewhere = ScriptBuf::from(vec![0x51]);
    let fan_out = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: original,
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(5_000),
                script_pubkey: script.clone(),
            },
            TxOut {
                value: Amount::from_sat(6_000),
                script_pubkey: script.clone(),
            },
            // Paid away: not the caller's to spend.
            TxOut {
                value: Amount::from_sat(7_000),
                script_pubkey: elsewhere,
            },
        ],
    };
    let fan_out_txid = fan_out.compute_txid();
    let branch = |vout| OutPoint {
        txid: fan_out_txid,
        vout,
    };

    let observed = vec![
        spent(original, fan_out_txid),
        Observation {
            query: ChainQuery::Transaction(fan_out_txid),
            result: ChainResult::Transaction(fan_out),
        },
        unspent(branch(0)),
        unspent(branch(1)),
    ];

    let scan = scan_funding(
        std::slice::from_ref(&funding(original, 20_000, script.clone())),
        &observed,
    );

    assert!(scan.pending.is_empty());
    let outpoints: Vec<OutPoint> = scan.inputs.iter().map(|i| i.outpoint).collect();
    assert!(
        !outpoints.contains(&original),
        "the spent outpoint is gone: {outpoints:?}"
    );
    assert_eq!(outpoints.len(), 2, "one per output paying our script");
    assert!(outpoints.contains(&branch(0)) && outpoints.contains(&branch(1)));
    assert!(
        scan.inputs.iter().all(|i| i.signed_input_weight == 272),
        "a descendant signs the way its ancestor did"
    );
}

/// The same UTXO reached twice, once given and once traced, is one input.
#[test]
fn scan_funding_counts_a_utxo_once() {
    let script = leaf_addr().script_pubkey();
    let original = OutPoint {
        txid: Txid::from_byte_array([2u8; 32]),
        vout: 0,
    };
    let child = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: original,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(9_000),
            script_pubkey: script.clone(),
        }],
    };
    let child_txid = child.compute_txid();
    let change = OutPoint {
        txid: child_txid,
        vout: 0,
    };

    let observed = vec![
        spent(original, child_txid),
        Observation {
            query: ChainQuery::Transaction(child_txid),
            result: ChainResult::Transaction(child),
        },
        unspent(change),
    ];

    let scan = scan_funding(
        &[
            funding(original, 20_000, script.clone()),
            funding(change, 9_000, script),
        ],
        &observed,
    );

    assert_eq!(
        scan.inputs.len(),
        1,
        "the traced change and the given one are the same UTXO: {:?}",
        scan.inputs
    );
    assert_eq!(scan.inputs[0].outpoint, change);
}

/// A spend that cannot be read leaves the outpoint out. It is known spent, so
/// building over it would double-spend; the exit is under-funded and says so,
/// rather than producing a package that can never be broadcast.
#[test]
fn scan_funding_drops_a_spend_it_cannot_read() {
    let script = leaf_addr().script_pubkey();
    let original = OutPoint {
        txid: Txid::from_byte_array([4u8; 32]),
        vout: 0,
    };
    let spender = Txid::from_byte_array([5u8; 32]);

    let observed = vec![
        spent(original, spender),
        Observation {
            query: ChainQuery::Transaction(spender),
            result: ChainResult::Unavailable,
        },
    ];

    let scan = scan_funding(
        std::slice::from_ref(&funding(original, 20_000, script)),
        &observed,
    );

    assert!(scan.pending.is_empty());
    assert!(scan.inputs.is_empty(), "{:?}", scan.inputs);
}

/// Blind, it asks rather than guesses, and holds on to what it was given.
#[test]
fn scan_funding_keeps_what_it_cannot_read() {
    let script = leaf_addr().script_pubkey();
    let original = OutPoint {
        txid: Txid::from_byte_array([3u8; 32]),
        vout: 0,
    };

    let scan = scan_funding(
        std::slice::from_ref(&funding(original, 20_000, script)),
        &[],
    );

    assert_eq!(scan.pending, vec![ChainQuery::Outspend(original)]);
    assert_eq!(scan.inputs.len(), 1);
    assert_eq!(scan.inputs[0].outpoint, original);
}

fn spent(outpoint: OutPoint, spender: Txid) -> Observation {
    Observation {
        query: ChainQuery::Outspend(outpoint),
        result: ChainResult::Spend(Some(SpendInfo {
            spender_txid: spender,
            confirmed: true,
            block_height: None,
        })),
    }
}

fn no_refund(leaf_id: &TreeNodeId) -> Observation {
    Observation {
        query: ChainQuery::RefundAddress {
            leaf_id: leaf_id.clone(),
            address: leaf_addr(),
        },
        result: ChainResult::AddressUtxos(vec![]),
    }
}

/// A chain of three, the last one in a block. One lookup settles all three:
/// a transaction in a block puts every one it spends from in a block too.
#[test]
fn check_settles_a_chain_from_its_deepest_confirmed() {
    let mut chain = exit_chain_of_three();
    // The caller last saw the whole chain in a block.
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let deepest = chain[2].tx.compute_txid();

    let observed = vec![Observation {
        query: ChainQuery::TxConfirmed(deepest),
        result: ChainResult::Confirmed {
            confirmed: true,
            block_height: None,
        },
    }];
    let check = check_exit_chain(&chain, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert!(!check.diverged);
    assert_eq!(check.confirmed.len(), 3, "everything above it too");
}

/// A transaction that landed since the caller last looked is found, and the
/// one below it opens in the same pass.
#[test]
fn check_finds_what_landed_since_the_caller_last_looked() {
    let chain = exit_chain_of_three();
    let first = chain[0].tx.compute_txid();
    let second = chain[1].tx.compute_txid();

    let observed = vec![
        Observation {
            query: ChainQuery::TxConfirmed(first),
            result: ChainResult::Confirmed {
                confirmed: true,
                block_height: None,
            },
        },
        // Broadcast and confirmed since; the caller still has it as pending.
        spent(chain[1].tx.input[0].previous_output, second),
        unspent(chain[2].tx.input[0].previous_output),
    ];
    let check = check_exit_chain(&chain, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert!(!check.diverged);
    assert!(
        check.confirmed.contains_key(&second),
        "the one that landed is found"
    );
}

/// The height a transaction confirmed at reaches the caller. A relative
/// timelock counts from it, so without it every caller fetches the
/// transaction again to work out when its child can go out.
#[test]
fn check_reports_the_height_a_transaction_confirmed_at() {
    let chain = exit_chain_of_three();
    let first = chain[0].tx.compute_txid();
    let second = chain[1].tx.compute_txid();

    let observed = vec![
        Observation {
            query: ChainQuery::TxConfirmed(first),
            result: ChainResult::Confirmed {
                confirmed: true,
                block_height: Some(880_000),
            },
        },
        // Landed since the caller last looked, so its height comes from the
        // outspend that found it rather than from a TxConfirmed.
        Observation {
            query: ChainQuery::Outspend(chain[1].tx.input[0].previous_output),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: second,
                confirmed: true,
                block_height: Some(880_002),
            })),
        },
        unspent(chain[2].tx.input[0].previous_output),
    ];
    let check = check_exit_chain(&chain, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert_eq!(check.confirmed.get(&first), Some(&Some(880_000)));
    assert_eq!(check.confirmed.get(&second), Some(&Some(880_002)));
}

/// The branch's CPFP child spends the fan-out output; the branch transaction
/// itself does not. Settling had followed the caller's broadcast order, which
/// lists the fan-out, and ticked it off as confirmed without asking. Told it
/// is in a block, the caller would never broadcast it.
#[test]
fn a_confirmed_branch_does_not_settle_the_fan_out_it_only_waits_for() {
    let mut chain = exit_chain_of_three();
    let fan_out = ExitCheckInput {
        tx: Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                previous_output: OutPoint {
                    txid: Txid::from_byte_array([0x77; 32]),
                    vout: 0,
                },
                ..Default::default()
            }],
            output: vec![],
        },
        cpfp: None,
        confirmed: false,
    };
    let fan_out_txid = fan_out.tx.compute_txid();
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let deepest = chain[2].tx.compute_txid();

    let mut inputs = vec![fan_out];
    inputs.extend(chain);
    let check = check_exit_chain(
        &inputs,
        &[Observation {
            query: ChainQuery::TxConfirmed(deepest),
            result: ChainResult::Confirmed {
                confirmed: true,
                block_height: Some(880_002),
            },
        }],
    );

    assert!(
        !check.confirmed.contains_key(&fan_out_txid),
        "the fan-out is not settled by a transaction that never spends it"
    );
    assert!(
        check.pending.contains(&ChainQuery::Outspend(OutPoint {
            txid: Txid::from_byte_array([0x77; 32]),
            vout: 0,
        })),
        "it is asked about instead"
    );
}

/// A settled ancestor is never queried, so the check reports it with no
/// height. The height the caller already had is the only one there is.
#[test]
fn settling_along_the_spend_chain_reports_an_ancestor_without_a_height() {
    let mut chain = exit_chain_of_three();
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let first = chain[0].tx.compute_txid();
    let deepest = chain[2].tx.compute_txid();

    let check = check_exit_chain(
        &chain,
        &[Observation {
            query: ChainQuery::TxConfirmed(deepest),
            result: ChainResult::Confirmed {
                confirmed: true,
                block_height: Some(880_002),
            },
        }],
    );

    assert_eq!(check.confirmed.get(&first), Some(&None));
}

/// A transaction the chain reports as not in a block is listed in
/// `not_confirmed`, so a caller holding it as confirmed can discard that. A
/// failed lookup is not listed: it says nothing about where the transaction
/// is.
#[test]
fn check_reports_a_contradicted_confirmation_but_not_an_unreadable_one() {
    let mut chain = exit_chain_of_three();
    chain[0].confirmed = true;
    let first = chain[0].tx.compute_txid();

    let contradicted = check_exit_chain(
        &chain[..1],
        &[Observation {
            query: ChainQuery::TxConfirmed(first),
            result: ChainResult::Confirmed {
                confirmed: false,
                block_height: None,
            },
        }],
    );
    assert!(contradicted.not_confirmed.contains(&first));

    let unreadable = check_exit_chain(
        &chain[..1],
        &[Observation {
            query: ChainQuery::TxConfirmed(first),
            result: ChainResult::Unavailable,
        }],
    );
    assert!(
        unreadable.not_confirmed.is_empty(),
        "a failed lookup is not an answer"
    );
}

/// A frontier whose own input was taken by somebody else: the exit no longer
/// matches the chain.
#[test]
fn check_reports_an_outpoint_taken_by_another_transaction() {
    let chain = exit_chain_of_three();
    let first = chain[0].tx.compute_txid();
    let frontier_input = chain[1].tx.input[0].previous_output;
    let stranger = Txid::from_byte_array([0xaa; 32]);

    let observed = vec![
        Observation {
            query: ChainQuery::TxConfirmed(first),
            result: ChainResult::Confirmed {
                confirmed: true,
                block_height: None,
            },
        },
        spent(frontier_input, stranger),
    ];
    let check = check_exit_chain(&chain[..2], &observed);

    assert!(check.diverged, "a stranger holds the outpoint it needs");
}

/// The check finds a transaction in a block whose anchor is spent by
/// another transaction. The next CPFP child has the change of this
/// transaction's own child as an input, so the exit can no longer be
/// finished.
#[test]
fn check_reports_an_anchor_bumped_by_another_child() {
    let chain = exit_chain_with_children();
    let frontier = chain[1].tx.compute_txid();
    let anchor = anchor_of(&chain[1].tx);
    let stranger = Txid::from_byte_array([0xbb; 32]);

    let observed = vec![
        in_block(chain[0].cpfp.as_ref().unwrap().compute_txid(), true),
        in_block(chain[0].tx.compute_txid(), true),
        spent(chain[1].tx.input[0].previous_output, frontier),
        spent(anchor, stranger),
        unspent(chain[2].tx.input[0].previous_output),
    ];
    let check = check_exit_chain(&chain, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert!(check.diverged, "somebody else bumped the anchor");
}

fn in_block(txid: Txid, confirmed: bool) -> Observation {
    Observation {
        query: ChainQuery::TxConfirmed(txid),
        result: ChainResult::Confirmed {
            confirmed,
            block_height: None,
        },
    }
}

fn with_inputs(inputs: &[OutPoint], nonce: u32) -> Transaction {
    let mut tx = tx_spending(inputs[0], nonce);
    tx.input.extend(inputs[1..].iter().map(|outpoint| TxIn {
        previous_output: *outpoint,
        sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
        ..Default::default()
    }));
    tx
}

fn anchor_of(tx: &Transaction) -> OutPoint {
    OutPoint {
        txid: tx.compute_txid(),
        vout: 1,
    }
}

fn change_of(cpfp: &Transaction) -> OutPoint {
    OutPoint {
        txid: cpfp.compute_txid(),
        vout: 0,
    }
}

fn funding_outpoint(vout: u32) -> OutPoint {
    OutPoint {
        txid: Txid::from_byte_array([0x66; 32]),
        vout,
    }
}

/// The chain of [`exit_chain_of_three`], each transaction with a CPFP child.
/// The first child has a funding outpoint as an input, each later one the
/// change of the child before it.
fn exit_chain_with_children() -> Vec<ExitCheckInput> {
    let mut chain = exit_chain_of_three();
    let mut funding = funding_outpoint(0);
    for (nonce, input) in (90..).zip(&mut chain) {
        let cpfp = with_inputs(&[funding, anchor_of(&input.tx)], nonce);
        funding = change_of(&cpfp);
        input.cpfp = Some(cpfp);
    }
    chain
}

/// Runs the check until it returns no query, taking the result of each
/// query from `results` and failing one that has none there. Returns the
/// last check and every query it executed, in order.
fn run_check(txs: &[ExitCheckInput], results: &[Observation]) -> (ExitCheck, Vec<ChainQuery>) {
    let mut observed: Vec<Observation> = Vec::new();
    loop {
        let check = check_exit_chain(txs, &observed);
        if check.pending.is_empty() {
            let executed = observed.into_iter().map(|o| o.query).collect();
            return (check, executed);
        }
        for query in check.pending {
            let result = results
                .iter()
                .find(|o| o.query == query)
                .map_or(ChainResult::Unavailable, |o| o.result.clone());
            observed.push(Observation { query, result });
        }
    }
}

/// When a transaction is in a block, so is every one above it, so the check
/// queries the deepest one the caller recorded and none above it.
#[test]
fn check_queries_only_the_deepest_recorded_transaction() {
    let mut chain = exit_chain_of_three();
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let deepest = chain[2].tx.compute_txid();

    let (check, executed) = run_check(&chain, &[in_block(deepest, true)]);

    assert_eq!(executed, vec![ChainQuery::TxConfirmed(deepest)]);
    assert_eq!(check.confirmed.len(), 3);
}

/// The deepest recorded transaction is in no block, so the check queries
/// the one above it next.
#[test]
fn check_steps_up_from_a_recorded_transaction_that_is_in_no_block() {
    let mut chain = exit_chain_of_three();
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let [first, second, third] = [0, 1, 2].map(|i| chain[i].tx.compute_txid());
    let third_input = chain[2].tx.input[0].previous_output;

    let (check, executed) = run_check(
        &chain,
        &[
            in_block(third, false),
            in_block(second, true),
            unspent(third_input),
        ],
    );

    assert_eq!(
        executed,
        vec![
            ChainQuery::TxConfirmed(third),
            ChainQuery::TxConfirmed(second),
            ChainQuery::Outspend(third_input),
        ]
    );
    assert!(check.not_confirmed.contains(&third));
    assert!(check.confirmed.contains_key(&first));
}

/// The chain service fails the lookup of the deepest recorded transaction.
/// The check then queries nothing above it and reports no transaction in or
/// out of a block.
#[test]
fn check_queries_nothing_above_a_failed_lookup() {
    let mut chain = exit_chain_of_three();
    for tx in &mut chain {
        tx.confirmed = true;
    }
    let deepest = chain[2].tx.compute_txid();

    let (check, executed) = run_check(&chain, &[]);

    assert_eq!(executed, vec![ChainQuery::TxConfirmed(deepest)]);
    assert!(check.confirmed.is_empty());
    assert!(check.not_confirmed.is_empty());
    assert!(check.unverified.is_empty());
}

/// Below two transactions in a block, one still has to confirm. The check
/// queries the deepest transaction in a block and its CPFP child, then the
/// outpoint of the input of the one that still has to confirm and the
/// funding of its CPFP child.
#[test]
fn check_returns_four_queries_for_the_next_transaction() {
    let mut chain = exit_chain_with_children();
    chain[1].confirmed = true;
    let second_child = chain[1].cpfp.as_ref().unwrap();
    let third_input = chain[2].tx.input[0].previous_output;

    let second = chain[1].tx.compute_txid();

    let (check, executed) = run_check(
        &chain,
        &[
            in_block(second_child.compute_txid(), true),
            in_block(second, true),
            unspent(third_input),
            unspent(change_of(second_child)),
        ],
    );

    assert_eq!(executed.len(), 4);
    assert_eq!(
        executed.into_iter().collect::<HashSet<_>>(),
        HashSet::from([
            ChainQuery::TxConfirmed(second_child.compute_txid()),
            ChainQuery::TxConfirmed(second),
            ChainQuery::Outspend(third_input),
            ChainQuery::Outspend(change_of(second_child)),
        ])
    );
    assert!(!check.diverged);
}

/// The caller stores the statuses the check returns, so on the next call the
/// check starts from a transaction the caller recorded in a block. The
/// anchor of that transaction is spent by another CPFP child.
#[test]
fn check_reports_a_bumped_anchor_of_a_transaction_recorded_in_a_block() {
    let mut chain = exit_chain_with_children();
    chain[1].confirmed = true;
    let [first, second, third] = [&chain[0], &chain[1], &chain[2]];
    let first_child = first.cpfp.as_ref().unwrap();
    let stranger = Txid::from_byte_array([0xbb; 32]);

    let (check, _) = run_check(
        &chain,
        &[
            in_block(second.cpfp.as_ref().unwrap().compute_txid(), false),
            in_block(second.tx.compute_txid(), true),
            in_block(first_child.compute_txid(), true),
            unspent(change_of(first_child)),
            spent(anchor_of(&second.tx), stranger),
            unspent(third.tx.input[0].previous_output),
        ],
    );

    assert!(check.diverged);
}

/// The funding of a CPFP child is spent by another transaction while the
/// child's parent is in no block.
#[test]
fn check_reports_funding_of_a_cpfp_child_spent_by_another_transaction() {
    let chain = exit_chain_with_children();
    let first_child = chain[0].cpfp.as_ref().unwrap();
    let funding = change_of(first_child);
    let stranger = Txid::from_byte_array([0xcc; 32]);

    let (check, _) = run_check(
        &chain,
        &[
            in_block(first_child.compute_txid(), true),
            in_block(chain[0].tx.compute_txid(), true),
            unspent(chain[1].tx.input[0].previous_output),
            spent(funding, stranger),
        ],
    );

    assert!(check.diverged);
}

/// The change that is an input of a CPFP child does not exist while the
/// child before it is in no block, so the check does not query its spend.
/// The child before it still has to confirm, so the check queries the spend
/// of that child's own funding.
#[test]
fn check_skips_funding_that_does_not_exist_yet() {
    let chain = exit_chain_with_children();
    let first_child = chain[0].cpfp.as_ref().unwrap();

    let (check, executed) = run_check(
        &chain,
        &[
            in_block(first_child.compute_txid(), false),
            in_block(chain[0].tx.compute_txid(), true),
            unspent(funding_outpoint(0)),
            unspent(anchor_of(&chain[0].tx)),
            unspent(chain[1].tx.input[0].previous_output),
        ],
    );

    assert!(
        !executed.contains(&ChainQuery::Outspend(change_of(first_child))),
        "{executed:?}"
    );
    assert!(executed.contains(&ChainQuery::Outspend(funding_outpoint(0))));
    assert!(!check.diverged);
}

/// A transaction and its CPFP child confirmed after the caller last checked.
/// The check finds both, and reads the funding of the next child.
#[test]
fn check_finds_a_cpfp_child_that_confirmed_with_its_parent() {
    let chain = exit_chain_with_children();
    let second = chain[1].tx.compute_txid();
    let second_child = chain[1].cpfp.as_ref().unwrap();

    let mut observed = vec![
        in_block(chain[0].cpfp.as_ref().unwrap().compute_txid(), true),
        in_block(chain[0].tx.compute_txid(), true),
        spent(chain[1].tx.input[0].previous_output, second),
        spent(anchor_of(&chain[1].tx), second_child.compute_txid()),
        unspent(chain[2].tx.input[0].previous_output),
    ];
    let check = check_exit_chain(&chain, &observed);
    assert_eq!(
        check.pending,
        vec![ChainQuery::Outspend(change_of(second_child))]
    );

    observed.push(unspent(change_of(second_child)));
    let check = check_exit_chain(&chain, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert!(!check.diverged);
    assert!(check.confirmed.contains_key(&second));
    assert!(check.confirmed.contains_key(&second_child.compute_txid()));
}

/// A node transaction with a CPFP child, the refund below it already in a
/// block when the wallet built the exit, and the sweep. No transaction of
/// the exit has the child's change as an input.
fn exit_with_a_cpfp_child_whose_change_is_not_an_input() -> Vec<ExitCheckInput> {
    let node = tx_spending(funding_outpoint(7), 1);
    let child = with_inputs(&[funding_outpoint(0), anchor_of(&node)], 90);
    let refund = tx_spending(
        OutPoint {
            txid: node.compute_txid(),
            vout: 0,
        },
        2,
    );
    let sweep = tx_spending(
        OutPoint {
            txid: refund.compute_txid(),
            vout: 0,
        },
        3,
    );
    vec![
        ExitCheckInput {
            tx: node,
            cpfp: Some(child),
            confirmed: false,
        },
        ExitCheckInput {
            tx: refund,
            cpfp: None,
            confirmed: true,
        },
        ExitCheckInput {
            tx: sweep,
            cpfp: None,
            confirmed: false,
        },
    ]
}

/// No transaction of the exit has the change of the node transaction's
/// CPFP child as an input. Once the node transaction is in a block, the exit
/// can be finished whichever child confirmed it, so the check does not query
/// the anchor.
#[test]
fn check_ignores_a_cpfp_child_whose_change_is_not_an_input() {
    let txs = exit_with_a_cpfp_child_whose_change_is_not_an_input();
    let sweep_input = txs[2].tx.input[0].previous_output;

    let (check, executed) = run_check(
        &txs,
        &[
            in_block(txs[1].tx.compute_txid(), true),
            unspent(sweep_input),
        ],
    );

    assert!(!executed.contains(&ChainQuery::Outspend(anchor_of(&txs[0].tx))));
    assert!(!check.diverged);
}

/// The same once the caller recorded the node transaction in a block.
#[test]
fn check_ignores_such_a_child_of_a_recorded_transaction() {
    let mut txs = exit_with_a_cpfp_child_whose_change_is_not_an_input();
    txs[0].confirmed = true;
    let sweep_input = txs[2].tx.input[0].previous_output;

    let (check, executed) = run_check(
        &txs,
        &[
            in_block(txs[1].tx.compute_txid(), true),
            unspent(sweep_input),
        ],
    );

    assert!(!executed.contains(&ChainQuery::Outspend(anchor_of(&txs[0].tx))));
    assert!(!check.diverged);
}

/// The check queries a recorded transaction along with its CPFP child, and
/// reports the block height of the transaction's own result.
#[test]
fn check_reports_the_height_of_a_transaction_whose_child_is_in_a_block() {
    let mut chain = exit_chain_with_children();
    chain[1].confirmed = true;
    let second = chain[1].tx.compute_txid();
    let second_child = chain[1].cpfp.as_ref().unwrap();

    let (check, _) = run_check(
        &chain,
        &[
            in_block(second_child.compute_txid(), true),
            Observation {
                query: ChainQuery::TxConfirmed(second),
                result: ChainResult::Confirmed {
                    confirmed: true,
                    block_height: Some(880_000),
                },
            },
        ],
    );

    assert_eq!(check.confirmed.get(&second), Some(&Some(880_000)));
}

/// Two branches below one transaction. The chain service fails the lookup
/// for the first branch. The check still finds the transaction of the
/// second branch that confirmed after the caller last checked, and with it
/// the transaction above both branches.
#[test]
fn check_reads_a_branch_next_to_one_whose_lookup_failed() {
    let shared = tx_spending(funding_outpoint(7), 1);
    let shared_txid = shared.compute_txid();
    let [first_branch, second_branch] = [0, 1].map(|vout| {
        tx_spending(
            OutPoint {
                txid: shared_txid,
                vout,
            },
            2 + vout,
        )
    });
    let second_branch_input = second_branch.input[0].previous_output;
    let second_branch_txid = second_branch.compute_txid();
    let txs = vec![
        ExitCheckInput {
            tx: shared,
            cpfp: None,
            confirmed: true,
        },
        ExitCheckInput {
            tx: first_branch.clone(),
            cpfp: None,
            confirmed: true,
        },
        ExitCheckInput {
            tx: second_branch,
            cpfp: None,
            confirmed: false,
        },
    ];

    let (check, executed) = run_check(&txs, &[spent(second_branch_input, second_branch_txid)]);

    assert_eq!(
        executed,
        vec![
            ChainQuery::TxConfirmed(first_branch.compute_txid()),
            ChainQuery::Outspend(second_branch_input),
        ]
    );
    assert!(check.confirmed.contains_key(&second_branch_txid));
    assert!(check.confirmed.contains_key(&shared_txid));
}

/// The inputs of the sweep are the refund output and the change of the
/// refund's CPFP child. That change is spent by another transaction.
#[test]
fn check_reads_the_change_among_the_sweep_inputs() {
    let refund = tx_spending(funding_outpoint(7), 1);
    let child = with_inputs(&[funding_outpoint(0), anchor_of(&refund)], 90);
    let refund_output = OutPoint {
        txid: refund.compute_txid(),
        vout: 0,
    };
    let sweep = with_inputs(&[refund_output, change_of(&child)], 3);
    let stranger = Txid::from_byte_array([0xee; 32]);
    let txs = vec![
        ExitCheckInput {
            tx: refund.clone(),
            cpfp: Some(child.clone()),
            confirmed: true,
        },
        ExitCheckInput {
            tx: sweep.clone(),
            cpfp: None,
            confirmed: false,
        },
    ];

    let (check, _) = run_check(
        &txs,
        &[
            in_block(child.compute_txid(), true),
            in_block(refund.compute_txid(), true),
            unspent(refund_output),
            spent(change_of(&child), stranger),
        ],
    );

    assert!(check.diverged);
}

/// The inputs of the sweep are the refund outputs of two leaves. The second
/// one is spent by another transaction.
#[test]
fn check_reads_every_input_of_a_transaction() {
    let refunds = [
        tx_spending(funding_outpoint(0), 1),
        tx_spending(funding_outpoint(1), 2),
    ];
    let refund_outputs = refunds.clone().map(|refund| OutPoint {
        txid: refund.compute_txid(),
        vout: 0,
    });
    let sweep = with_inputs(&refund_outputs, 3);
    let stranger = Txid::from_byte_array([0xdd; 32]);
    let mut txs: Vec<ExitCheckInput> = refunds
        .iter()
        .map(|refund| ExitCheckInput {
            tx: refund.clone(),
            cpfp: None,
            confirmed: true,
        })
        .collect();
    txs.push(ExitCheckInput {
        tx: sweep.clone(),
        cpfp: None,
        confirmed: false,
    });

    let observed = vec![
        in_block(refunds[0].compute_txid(), true),
        in_block(refunds[1].compute_txid(), true),
        unspent(refund_outputs[0]),
        spent(refund_outputs[1], stranger),
    ];
    let check = check_exit_chain(&txs, &observed);

    assert!(check.pending.is_empty(), "{:?}", check.pending);
    assert!(check.diverged);
}

/// The inputs of the sweep are the refund outputs of two leaves. One refund
/// is in a block, and its output is spent by another transaction, while the
/// other refund is in no block yet.
#[test]
fn check_reads_an_input_while_another_input_does_not_exist() {
    let refunds = [
        tx_spending(funding_outpoint(0), 1),
        tx_spending(funding_outpoint(1), 2),
    ];
    let refund_outputs = refunds.clone().map(|refund| OutPoint {
        txid: refund.compute_txid(),
        vout: 0,
    });
    let sweep = with_inputs(&refund_outputs, 3);
    let stranger = Txid::from_byte_array([0xdd; 32]);
    let txs = vec![
        ExitCheckInput {
            tx: refunds[0].clone(),
            cpfp: None,
            confirmed: true,
        },
        ExitCheckInput {
            tx: refunds[1].clone(),
            cpfp: None,
            confirmed: false,
        },
        ExitCheckInput {
            tx: sweep,
            cpfp: None,
            confirmed: false,
        },
    ];

    let (check, _) = run_check(
        &txs,
        &[
            in_block(refunds[0].compute_txid(), true),
            unspent(funding_outpoint(1)),
            spent(refund_outputs[0], stranger),
        ],
    );

    assert!(check.diverged);
}

/// The first CPFP child of each branch has an output of the fan-out as an
/// input. The fan-out output for the CPFP child of the second branch's leaf
/// node is spent by another transaction, while the node above both branches
/// is in no block.
#[test]
fn check_reads_the_funding_of_a_child_below_a_shared_ancestor() {
    let fan_out = tx_spending(funding_outpoint(0), 1);
    let shared = tx_spending(funding_outpoint(7), 2);
    let first_leaf = tx_spending(
        OutPoint {
            txid: shared.compute_txid(),
            vout: 0,
        },
        3,
    );
    let second_leaf = tx_spending(
        OutPoint {
            txid: shared.compute_txid(),
            vout: 2,
        },
        4,
    );
    let fan_out_output = |vout| OutPoint {
        txid: fan_out.compute_txid(),
        vout,
    };
    let shared_child = with_inputs(&[fan_out_output(0), anchor_of(&shared)], 90);
    let first_leaf_child = with_inputs(&[change_of(&shared_child), anchor_of(&first_leaf)], 91);
    let second_leaf_child = with_inputs(&[fan_out_output(1), anchor_of(&second_leaf)], 92);
    let stranger = Txid::from_byte_array([0xcc; 32]);
    let txs = vec![
        ExitCheckInput {
            tx: fan_out.clone(),
            cpfp: None,
            confirmed: true,
        },
        ExitCheckInput {
            tx: shared,
            cpfp: Some(shared_child),
            confirmed: false,
        },
        ExitCheckInput {
            tx: first_leaf,
            cpfp: Some(first_leaf_child),
            confirmed: false,
        },
        ExitCheckInput {
            tx: second_leaf,
            cpfp: Some(second_leaf_child),
            confirmed: false,
        },
    ];

    let (check, _) = run_check(
        &txs,
        &[
            in_block(fan_out.compute_txid(), true),
            unspent(funding_outpoint(7)),
            unspent(fan_out_output(0)),
            spent(fan_out_output(1), stranger),
        ],
    );

    assert!(check.diverged);
}

/// The caller recorded the first transaction in a block, and another CPFP
/// child of that transaction is in the same block. The chain service fails
/// the confirmation query of the exit's own CPFP child, so the check reads
/// that child's inputs.
#[test]
fn check_reads_the_inputs_of_a_cpfp_child_whose_lookup_failed() {
    let chain = exit_chain_with_children();
    let stranger = Txid::from_byte_array([0xbb; 32]);

    let (check, _) = run_check(
        &chain,
        &[
            in_block(chain[0].tx.compute_txid(), true),
            spent(anchor_of(&chain[0].tx), stranger),
            unspent(funding_outpoint(0)),
            unspent(chain[1].tx.input[0].previous_output),
        ],
    );

    assert!(check.diverged);
}

/// The caller recorded a node transaction in a block, but not the fan-out
/// that funds its CPFP child. The chain service fails the confirmation
/// query of that child, and the input of the fan-out is spent by another
/// transaction.
#[test]
fn check_reads_a_fan_out_the_caller_did_not_record() {
    let caller_utxo = funding_outpoint(5);
    let fan_out = tx_spending(caller_utxo, 50);
    let node = tx_spending(funding_outpoint(7), 1);
    let node_output = OutPoint {
        txid: node.compute_txid(),
        vout: 0,
    };
    let child = with_inputs(
        &[
            OutPoint {
                txid: fan_out.compute_txid(),
                vout: 0,
            },
            anchor_of(&node),
        ],
        90,
    );
    let next = tx_spending(node_output, 2);
    let next_child = with_inputs(&[change_of(&child), anchor_of(&next)], 91);
    let stranger = Txid::from_byte_array([0xab; 32]);
    let txs = vec![
        ExitCheckInput {
            tx: fan_out,
            cpfp: None,
            confirmed: false,
        },
        ExitCheckInput {
            tx: node.clone(),
            cpfp: Some(child),
            confirmed: true,
        },
        ExitCheckInput {
            tx: next,
            cpfp: Some(next_child),
            confirmed: false,
        },
    ];

    let (check, _) = run_check(
        &txs,
        &[
            in_block(node.compute_txid(), true),
            unspent(node_output),
            spent(caller_utxo, stranger),
        ],
    );

    assert!(check.diverged);
}

/// The chain service fails the query for the funding of the next CPFP
/// child, so the check reports that child's parent as unverified.
#[test]
fn check_reports_a_transaction_it_could_not_read_as_unverified() {
    let chain = exit_chain_with_children();

    let (check, _) = run_check(
        &chain,
        &[
            in_block(chain[0].cpfp.as_ref().unwrap().compute_txid(), true),
            in_block(chain[0].tx.compute_txid(), true),
            unspent(chain[1].tx.input[0].previous_output),
        ],
    );

    assert!(!check.diverged);
    assert_eq!(
        check.unverified,
        HashSet::from([chain[1].tx.compute_txid()])
    );
}

/// The caller recorded the first transaction in a block, and the change of
/// its CPFP child funds the next CPFP child. The chain service fails every
/// query, also those for that CPFP child.
#[test]
fn check_exit_chain_does_not_mark_a_recorded_transaction_unverified() {
    let mut chain = exit_chain_with_children();
    chain[0].confirmed = true;

    let (check, _) = run_check(&chain, &[]);

    assert_eq!(
        check.unverified,
        HashSet::from([chain[1].tx.compute_txid()])
    );
}

/// The child of a refund without an anchor has the refund output as its
/// input, and the sweep has the child's output. The caller recorded the
/// refund in a block, where its output is spent by another transaction.
#[test]
fn check_reports_another_spend_of_the_output_of_an_anchorless_refund() {
    let refund = tx_spending(funding_outpoint(7), 1);
    let refund_output = OutPoint {
        txid: refund.compute_txid(),
        vout: 0,
    };
    let child = tx_spending(refund_output, 90);
    let sweep = tx_spending(change_of(&child), 3);
    let stranger = Txid::from_byte_array([0xee; 32]);
    let txs = vec![
        ExitCheckInput {
            tx: refund.clone(),
            cpfp: Some(child.clone()),
            confirmed: true,
        },
        ExitCheckInput {
            tx: sweep,
            cpfp: None,
            confirmed: false,
        },
    ];

    let (check, _) = run_check(
        &txs,
        &[
            in_block(child.compute_txid(), false),
            in_block(refund.compute_txid(), true),
            spent(refund_output, stranger),
        ],
    );

    assert!(check.diverged);
}

/// Below an unconfirmed transaction there is no outpoint yet for anything to
/// take, so nothing there is asked about.
#[test]
fn check_asks_nothing_below_the_frontier() {
    let chain = exit_chain_of_three();
    let first = chain[0].tx.compute_txid();

    let observed = vec![Observation {
        query: ChainQuery::TxConfirmed(first),
        result: ChainResult::Confirmed {
            confirmed: true,
            block_height: None,
        },
    }];
    let check = check_exit_chain(&chain, &observed);

    let asked: Vec<OutPoint> = check
        .pending
        .iter()
        .filter_map(|q| match q {
            ChainQuery::Outspend(outpoint) => Some(*outpoint),
            _ => None,
        })
        .collect();
    let deepest_input = chain[2].tx.input[0].previous_output;
    assert!(
        !asked.contains(&deepest_input),
        "the one below the frontier was asked about: {asked:?}"
    );
}

/// Three transactions, each spending the one before, the first recorded in a
/// block and the rest not.
fn exit_chain_of_three() -> Vec<ExitCheckInput> {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([5u8; 32]),
        vout: 0,
    };
    let first = tx_spending(deposit, 1);
    let second = tx_spending(
        OutPoint {
            txid: first.compute_txid(),
            vout: 0,
        },
        2,
    );
    let third = tx_spending(
        OutPoint {
            txid: second.compute_txid(),
            vout: 0,
        },
        3,
    );
    vec![
        ExitCheckInput {
            cpfp: None,
            confirmed: true,
            tx: first.clone(),
        },
        ExitCheckInput {
            cpfp: None,
            confirmed: false,
            tx: second.clone(),
        },
        ExitCheckInput {
            cpfp: None,
            confirmed: false,
            tx: third,
        },
    ]
}

/// The deepest node the operators label on-chain is where the walk picks up,
/// once it has checked that node itself. Everything above it is in a block by
/// the same spend chain, so it costs no lookups at all.
#[test]
fn scan_resumes_below_the_deepest_confirmed_node() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([7u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let root_out = OutPoint {
        txid: root.node_tx.compute_txid(),
        vout: 0,
    };
    let mut mid = treenode("mid", Some("root"), tx_spending(root_out, 2), 0);
    mid.status = TreeNodeStatus::OnChain;
    let mid_txid = mid.node_tx.compute_txid();
    let mid_out = OutPoint {
        txid: mid_txid,
        vout: 0,
    };
    let leaf = treenode("leaf", Some("mid"), tx_spending(mid_out, 3), 0);
    let leaf_id = leaf.id.clone();
    let tree = to_node_map(vec![root, mid, leaf]);
    let addresses = HashMap::new();

    let confirmed = |txid, yes| Observation {
        query: ChainQuery::TxConfirmed(txid),
        result: ChainResult::Confirmed {
            confirmed: yes,
            block_height: None,
        },
    };

    let observed = vec![confirmed(mid_txid, true), unspent(mid_out)];
    let scan = scan_exit_chain(&tree, std::slice::from_ref(&leaf_id), &addresses, &observed);

    assert!(scan.pending.is_empty(), "{:?}", scan.pending);
    let confirmed_ids: Vec<String> = scan
        .state
        .nodes
        .iter()
        .map(|n| n.node_id.to_string())
        .collect();
    assert_eq!(
        confirmed_ids,
        vec!["mid".to_string(), "root".to_string()],
        "the node checked and everything above it"
    );
    // The deposit was never probed: one node in a block puts every one above
    // it in a block too.
    assert!(!observed_contains(
        &observed,
        &ChainQuery::Outspend(deposit)
    ));
}

/// A label a reorg undid sends the walk up to the parent, and on up for as
/// long as the answer is no.
#[test]
fn scan_steps_up_when_the_deepest_confirmed_node_is_gone() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([8u8; 32]),
        vout: 0,
    };
    let mut root = treenode("root", None, tx_spending(deposit, 1), 0);
    root.status = TreeNodeStatus::OnChain;
    let root_txid = root.node_tx.compute_txid();
    let root_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let mut mid = treenode("mid", Some("root"), tx_spending(root_out, 2), 0);
    mid.status = TreeNodeStatus::OnChain;
    let mid_txid = mid.node_tx.compute_txid();
    let leaf = treenode(
        "leaf",
        Some("mid"),
        tx_spending(
            OutPoint {
                txid: mid_txid,
                vout: 0,
            },
            3,
        ),
        0,
    );
    let leaf_id = leaf.id.clone();
    let tree = to_node_map(vec![root, mid, leaf]);
    let addresses = HashMap::new();

    let confirmed = |txid, yes| Observation {
        query: ChainQuery::TxConfirmed(txid),
        result: ChainResult::Confirmed {
            confirmed: yes,
            block_height: None,
        },
    };

    // mid is labelled on-chain but is not in a block; root still is.
    let observed = vec![
        confirmed(mid_txid, false),
        confirmed(root_txid, true),
        unspent(root_out),
    ];
    let scan = scan_exit_chain(&tree, std::slice::from_ref(&leaf_id), &addresses, &observed);

    assert!(scan.pending.is_empty(), "{:?}", scan.pending);
    let confirmed_ids: Vec<String> = scan
        .state
        .nodes
        .iter()
        .map(|n| n.node_id.to_string())
        .collect();
    assert_eq!(
        confirmed_ids,
        vec!["root".to_string()],
        "only what is still in a block"
    );
}

fn observed_contains(observed: &[Observation], query: &ChainQuery) -> bool {
    observed.iter().any(|o| &o.query == query)
}

/// The scan answers what the chain has already done from the tree alone: no
/// plan, no funding, and the refund address read off the leaf's own
/// `refund_tx` rather than derived from the signer.
#[test]
fn scan_reads_a_landed_refund_without_any_funding() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([7u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let root_out = OutPoint {
        txid: root.node_tx.compute_txid(),
        vout: 0,
    };
    let mut leaf = treenode("leaf", Some("root"), tx_spending(root_out, 2), 0);
    let leaf_out = OutPoint {
        txid: leaf.node_tx.compute_txid(),
        vout: 0,
    };
    let mut refund_tx = tx_spending(leaf_out, 3);
    refund_tx.output[0].script_pubkey = leaf_addr().script_pubkey();
    leaf.refund_tx = Some(refund_tx.clone());
    let leaf_id = leaf.id.clone();
    let refund_txid = refund_tx.compute_txid();
    let tree = to_node_map(vec![root, leaf]);

    // A refund on-chain and unspent: the three lookups it takes to adopt it.
    let observed = vec![
        refund_scan(&leaf_id, refund_txid, 55_000),
        unspent(OutPoint {
            txid: refund_txid,
            vout: 0,
        }),
        Observation {
            query: ChainQuery::Transaction(refund_txid),
            result: ChainResult::Transaction(refund_tx),
        },
    ];

    let addresses = leaf_refund_addresses(
        &tree,
        std::slice::from_ref(&leaf_id),
        bitcoin::Network::Regtest,
    );
    let scan = scan_exit_chain(&tree, std::slice::from_ref(&leaf_id), &addresses, &observed);
    match scan.state.refunds.as_slice() {
        [refund] => {
            assert_eq!(refund.leaf_id, leaf_id);
            assert!(matches!(refund.state, ExitRefundState::OnChain { .. }));
        }
        other => panic!("expected one landed refund, got {other:?}"),
    }

    // Blind, it reports nothing and asks the chain instead, so an unreadable
    // chain understates what is done rather than overstating it.
    let blind = scan_exit_chain(&tree, std::slice::from_ref(&leaf_id), &addresses, &[]);
    assert!(blind.state.refunds.is_empty());
    assert!(blind.state.nodes.is_empty());
    assert!(!blind.pending.is_empty());
}

/// Production scans the tree first and hands the result to the build, so the
/// tests interpret the same way: one pass over the observations they set up.
fn scan_of(plan: &UnilateralExitPlan, observed: &[Observation]) -> ExitChainScan {
    let leaf_ids: Vec<TreeNodeId> = plan
        .selected_leaves
        .iter()
        .map(|leaf| leaf.id.clone())
        .collect();
    scan_exit_chain(
        &plan.tree_nodes,
        &leaf_ids,
        &leaf_ids
            .iter()
            .map(|id| (id.clone(), leaf_addr()))
            .collect(),
        observed,
    )
}

fn interpret_chain(plan: &UnilateralExitPlan, observed: &[Observation]) -> ChainInterpretation {
    super::interpret_chain(plan, &scan_of(plan, observed).state)
}

/// Every lookup reading the tree still needs. The build asks for none: its
/// funding was resolved before the plan was made.
fn next_chain_queries(plan: &UnilateralExitPlan, observed: &[Observation]) -> Vec<ChainQuery> {
    scan_of(plan, observed).pending
}

fn refund_scan(leaf_id: &TreeNodeId, refund_txid: Txid, value: u64) -> Observation {
    Observation {
        query: ChainQuery::RefundAddress {
            leaf_id: leaf_id.clone(),
            address: leaf_addr(),
        },
        result: ChainResult::AddressUtxos(vec![AddressUtxo {
            txid: refund_txid,
            vout: 0,
            value,
            confirmed: true,
            block_height: None,
        }]),
    }
}

fn unspent(outpoint: OutPoint) -> Observation {
    Observation {
        query: ChainQuery::Outspend(outpoint),
        result: ChainResult::Spend(None),
    }
}

fn spent_unconfirmed(outpoint: OutPoint, spender: Txid) -> Observation {
    Observation {
        query: ChainQuery::Outspend(outpoint),
        result: ChainResult::Spend(Some(SpendInfo {
            spender_txid: spender,
            confirmed: false,
            block_height: None,
        })),
    }
}

#[test]
fn next_query_probes_deposit_and_refund_address() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let leaf = treenode(
        "leaf",
        Some("root"),
        tx_spending(
            OutPoint {
                txid: root.node_tx.compute_txid(),
                vout: 0,
            },
            2,
        ),
        0,
    );
    let prepared = prepared_of(root, leaf);

    let queries = next_chain_queries(&prepared, &[]);
    assert!(queries.contains(&ChainQuery::Outspend(deposit)));
    assert!(
        queries
            .iter()
            .any(|q| matches!(q, ChainQuery::RefundAddress { .. }))
    );
}

#[test]
fn walk_takes_the_parent_index_from_the_node_tx_not_the_reported_vout() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);

    // An operator that renewed a timelock without rewriting the index still
    // reports the one the leaf held under its previous parent, while its
    // transaction spends the new parent's output 1.
    let spent_index = OutPoint {
        txid: root_txid,
        vout: 1,
    };
    let leaf = treenode("leaf", Some("root"), tx_spending(spent_index, 2), 0);
    let prepared = prepared_of(root, leaf);

    let scan = scan_of(&prepared, &[spent(deposit, root_txid)]);

    assert!(
        scan.pending.contains(&ChainQuery::Outspend(spent_index)),
        "the walk follows the index the transaction spends"
    );
    assert!(
        !scan.pending.contains(&ChainQuery::Outspend(OutPoint {
            txid: root_txid,
            vout: 0,
        })),
        "the reported index is not followed"
    );
}

#[test]
fn interpret_detects_leaf_direct() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);

    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_direct = tx_spending(leaf_parent_out, 3);
    let leaf_direct_txid = leaf_direct.compute_txid();
    let mut leaf = treenode("leaf", Some("root"), tx_spending(leaf_parent_out, 2), 0);
    leaf.direct_tx = Some(leaf_direct);
    leaf.direct_refund_tx = Some(tx_spending(
        OutPoint {
            txid: leaf_direct_txid,
            vout: 0,
        },
        4,
    ));
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_direct_txid),
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert_eq!(
        interp.resolved.nodes.get(&id("root")),
        Some(&NodeState::ConfirmedCpfp { block_height: None }),
        "the leaf went direct, so the root's cpfp change is never resolved"
    );
    assert_eq!(
        interp.resolved.nodes.get(&leaf_id),
        Some(&NodeState::ConfirmedDirect { block_height: None })
    );
    assert!(matches!(
        interp.resolved.refunds.get(&leaf_id),
        Some(RefundState::DriveDirect)
    ));
}

#[test]
fn interpret_stops_branch_on_foreign_spend() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let leaf = treenode(
        "leaf",
        Some("root"),
        tx_spending(
            OutPoint {
                txid: root.node_tx.compute_txid(),
                vout: 0,
            },
            2,
        ),
        0,
    );
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        spent(deposit, Txid::from_byte_array([9u8; 32])),
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert!(
        interp.resolved.stopped.contains(&leaf_id),
        "a foreign spender stops the branch"
    );
    assert!(
        !interp.resolved.nodes.contains_key(&id("root")),
        "a stopped branch records no node state"
    );
    assert!(
        !interp.resolved.refunds.contains_key(&leaf_id),
        "a stopped branch drives no refund"
    );
}

#[test]
fn interpret_ignores_a_spender_that_is_only_in_the_mempool() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);

    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_tx = tx_spending(leaf_parent_out, 2);
    let leaf_txid = leaf_tx.compute_txid();
    let leaf_direct = tx_spending(leaf_parent_out, 3);
    let leaf_direct_txid = leaf_direct.compute_txid();
    let mut leaf = treenode("leaf", Some("root"), leaf_tx, 0);
    leaf.direct_tx = Some(leaf_direct);
    leaf.direct_refund_tx = Some(tx_spending(
        OutPoint {
            txid: leaf_direct_txid,
            vout: 0,
        },
        4,
    ));
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    // The leaf's node tx, its direct tx, then a transaction that is not the
    // leaf's.
    let foreign_txid = Txid::from_byte_array([9u8; 32]);
    for spender in [leaf_txid, leaf_direct_txid, foreign_txid] {
        let observed = vec![
            spent(deposit, root_txid),
            spent_unconfirmed(leaf_parent_out, spender),
            no_refund(&leaf_id),
        ];
        let interp = interpret_chain(&prepared, &observed);

        assert!(!interp.resolved.nodes.contains_key(&leaf_id));
        assert!(!interp.resolved.refunds.contains_key(&leaf_id));
        assert!(!interp.resolved.stopped.contains(&leaf_id));
    }
}

#[test]
fn interpret_adopts_onchain_refund() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);
    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let refund_tx = tx_spending(
        OutPoint {
            txid: leaf_cpfp_txid,
            vout: 0,
        },
        5,
    );
    let refund_txid = refund_tx.compute_txid();

    let refund_outpoint = OutPoint {
        txid: refund_txid,
        vout: 0,
    };
    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_cpfp_txid),
        refund_scan(&leaf_id, refund_txid, 42_000),
        unspent(refund_outpoint),
        Observation {
            query: ChainQuery::Transaction(refund_txid),
            result: ChainResult::Transaction(refund_tx),
        },
    ];
    let interp = interpret_chain(&prepared, &observed);

    match interp.resolved.refunds.get(&leaf_id) {
        Some(RefundState::Adopted(adopted)) => {
            assert_eq!(adopted.outpoint.txid, refund_txid);
            assert_eq!(adopted.value, 42_000);
        }
        other => panic!("expected an adopted refund, got {other:?}"),
    }
}

#[test]
fn interpret_readopts_pending_swept_refund() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);
    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let refund_tx = tx_spending(
        OutPoint {
            txid: leaf_cpfp_txid,
            vout: 0,
        },
        5,
    );
    let refund_txid = refund_tx.compute_txid();
    let refund_outpoint = OutPoint {
        txid: refund_txid,
        vout: 0,
    };
    // The refund is confirmed but spent by an unconfirmed sweep (a sweep sitting
    // in the mempool), so it must be re-adopted, not treated as done.
    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_cpfp_txid),
        refund_scan(&leaf_id, refund_txid, 42_000),
        spent_unconfirmed(refund_outpoint, Txid::from_byte_array([7u8; 32])),
        Observation {
            query: ChainQuery::Transaction(refund_txid),
            result: ChainResult::Transaction(refund_tx),
        },
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert!(
        matches!(
            interp.resolved.refunds.get(&leaf_id),
            Some(RefundState::Adopted(_))
        ),
        "a refund spent only by an unconfirmed sweep is re-adopted, not swept"
    );
}

#[test]
fn interpret_marks_swept_refund() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);
    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let refund_txid = Txid::from_byte_array([5u8; 32]);
    let refund_outpoint = OutPoint {
        txid: refund_txid,
        vout: 0,
    };
    // The refund is confirmed and spent by a confirmed sweep: fully done, even
    // with a later payment to the address listed ahead of it.
    let mut scan = refund_scan(&leaf_id, refund_txid, 42_000);
    if let ChainResult::AddressUtxos(txos) = &mut scan.result {
        txos.insert(
            0,
            AddressUtxo {
                txid: Txid::from_byte_array([9u8; 32]),
                vout: 0,
                value: 330,
                confirmed: true,
                block_height: None,
            },
        );
    }
    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_cpfp_txid),
        scan,
        spent(refund_outpoint, Txid::from_byte_array([7u8; 32])),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert!(
        matches!(
            interp.resolved.refunds.get(&leaf_id),
            Some(RefundState::Swept)
        ),
        "a refund spent by a confirmed sweep is swept"
    );
}

/// The leaf, its refund and a child of that refund paying the leaf's address
/// again, with the address listing that holds both outputs.
fn refund_with_child() -> (
    UnilateralExitPlan,
    TreeNodeId,
    Vec<Observation>,
    OutPoint,
    Transaction,
) {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);
    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let refund_outpoint = OutPoint {
        txid: Txid::from_byte_array([5u8; 32]),
        vout: 0,
    };
    let child_tx = tx_spending(refund_outpoint, 6);
    let child_outpoint = OutPoint {
        txid: child_tx.compute_txid(),
        vout: 0,
    };
    let mut scan = refund_scan(&leaf_id, refund_outpoint.txid, 42_000);
    if let ChainResult::AddressUtxos(txos) = &mut scan.result {
        txos.push(AddressUtxo {
            txid: child_outpoint.txid,
            vout: 0,
            value: 41_000,
            confirmed: true,
            block_height: None,
        });
    }
    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_cpfp_txid),
        scan,
        spent(refund_outpoint, child_outpoint.txid),
    ];
    (prepared, leaf_id, observed, child_outpoint, child_tx)
}

#[test]
fn interpret_adopts_the_output_of_a_child_paying_the_address_again() {
    let (prepared, leaf_id, mut observed, child_outpoint, child_tx) = refund_with_child();
    observed.push(unspent(child_outpoint));
    observed.push(Observation {
        query: ChainQuery::Transaction(child_outpoint.txid),
        result: ChainResult::Transaction(child_tx),
    });
    let interp = interpret_chain(&prepared, &observed);

    match interp.resolved.refunds.get(&leaf_id) {
        Some(RefundState::Adopted(adopted)) => {
            assert_eq!(adopted.outpoint, child_outpoint);
            assert_eq!(adopted.value, 41_000);
        }
        other => panic!("expected the child's output adopted, got {other:?}"),
    }
}

#[test]
fn interpret_marks_swept_once_the_child_output_is_spent() {
    let (prepared, leaf_id, mut observed, child_outpoint, _) = refund_with_child();
    observed.push(spent(child_outpoint, Txid::from_byte_array([7u8; 32])));
    let interp = interpret_chain(&prepared, &observed);

    assert!(matches!(
        interp.resolved.refunds.get(&leaf_id),
        Some(RefundState::Swept)
    ));
}

#[test]
fn a_scan_names_the_sweep_of_a_swept_refund() {
    let (prepared, leaf_id, mut observed, child_outpoint, _) = refund_with_child();
    let sweep = Txid::from_byte_array([7u8; 32]);
    observed.push(Observation {
        query: ChainQuery::Outspend(child_outpoint),
        result: ChainResult::Spend(Some(SpendInfo {
            spender_txid: sweep,
            confirmed: true,
            block_height: Some(120),
        })),
    });

    let scan = scan_of(&prepared, &observed);

    assert_eq!(
        scan.sweeps,
        vec![RefundSweep {
            leaf_id,
            txid: sweep,
            block_height: Some(120),
        }]
    );
}

fn sweep_lookup(
    leaf_id: &TreeNodeId,
    observed: &[Observation],
) -> (RefundSweepLookup, Vec<ChainQuery>) {
    let addresses = HashMap::from([(leaf_id.clone(), leaf_addr())]);
    let mut scan = scan_refund_sweeps(&addresses, observed);
    (scan.lookups.remove(leaf_id).unwrap(), scan.pending)
}

fn spent_in_block(outpoint: OutPoint, spender: Txid, block_height: u32) -> Observation {
    Observation {
        query: ChainQuery::Outspend(outpoint),
        result: ChainResult::Spend(Some(SpendInfo {
            spender_txid: spender,
            confirmed: true,
            block_height: Some(block_height),
        })),
    }
}

#[test]
fn a_refund_sweep_takes_the_address_and_one_outspend() {
    let leaf_id = TreeNodeId::from_str("leaf").unwrap();
    let refund = OutPoint {
        txid: Txid::from_byte_array([5u8; 32]),
        vout: 0,
    };
    let sweep = Txid::from_byte_array([7u8; 32]);
    let address = refund_scan(&leaf_id, refund.txid, 42_000);

    let (lookup, pending) = sweep_lookup(&leaf_id, &[]);
    assert_eq!(lookup, RefundSweepLookup::Pending);
    assert_eq!(pending, vec![address.query.clone()]);

    let (lookup, pending) = sweep_lookup(&leaf_id, std::slice::from_ref(&address));
    assert_eq!(lookup, RefundSweepLookup::Pending);
    assert_eq!(pending, vec![ChainQuery::Outspend(refund)]);

    let swept = [address.clone(), spent_in_block(refund, sweep, 120)];
    let (lookup, pending) = sweep_lookup(&leaf_id, &swept);
    assert!(pending.is_empty());
    assert_eq!(
        lookup,
        RefundSweepLookup::Swept(RefundSweep {
            leaf_id: leaf_id.clone(),
            txid: sweep,
            block_height: Some(120),
        })
    );
}

#[test]
fn a_refund_without_a_sweep_in_a_block_is_not_swept() {
    let leaf_id = TreeNodeId::from_str("leaf").unwrap();
    let refund = OutPoint {
        txid: Txid::from_byte_array([5u8; 32]),
        vout: 0,
    };
    let sweep = Txid::from_byte_array([7u8; 32]);
    let address = refund_scan(&leaf_id, refund.txid, 42_000);

    // The refund itself is not fetched: its spend settles the lookup.
    for outspend in [unspent(refund), spent_unconfirmed(refund, sweep)] {
        let (lookup, pending) = sweep_lookup(&leaf_id, &[address.clone(), outspend]);
        assert!(pending.is_empty());
        assert_eq!(lookup, RefundSweepLookup::NotSwept);
    }
    let (lookup, pending) = sweep_lookup(&leaf_id, &[no_refund(&leaf_id)]);
    assert!(pending.is_empty());
    assert_eq!(lookup, RefundSweepLookup::NotSwept);
}

#[test]
fn a_refund_sweep_is_followed_through_the_child_paying_the_refunds_fee() {
    let (_, leaf_id, observed, child_outpoint, _) = refund_with_child();
    let sweep = Txid::from_byte_array([7u8; 32]);
    // The address listing and the spend of the refund by its child.
    let followed = &observed[2..];

    let (lookup, pending) = sweep_lookup(&leaf_id, followed);
    assert_eq!(lookup, RefundSweepLookup::Pending);
    assert_eq!(pending, vec![ChainQuery::Outspend(child_outpoint)]);

    let swept = [followed, &[spent_in_block(child_outpoint, sweep, 120)]].concat();
    let (lookup, pending) = sweep_lookup(&leaf_id, &swept);
    assert!(pending.is_empty());
    assert_eq!(
        lookup,
        RefundSweepLookup::Swept(RefundSweep {
            leaf_id,
            txid: sweep,
            block_height: Some(120),
        })
    );
}

#[test]
fn a_refund_query_without_a_result_leaves_the_sweep_lookup_pending() {
    let leaf_id = TreeNodeId::from_str("leaf").unwrap();
    let unavailable = Observation {
        query: ChainQuery::RefundAddress {
            leaf_id: leaf_id.clone(),
            address: leaf_addr(),
        },
        result: ChainResult::Unavailable,
    };

    let (lookup, pending) = sweep_lookup(&leaf_id, &[unavailable]);

    assert_eq!(lookup, RefundSweepLookup::Pending);
    assert!(pending.is_empty());
}

#[test]
fn interpret_empty_scan_leaves_refund_unresolved() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let root = treenode("root", None, root_tx, 0);
    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        spent(deposit, root_txid),
        spent(leaf_parent_out, leaf_cpfp_txid),
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert!(
        !interp.resolved.refunds.contains_key(&leaf_id),
        "a never-funded refund is driven fresh, not marked swept"
    );
}

#[test]
fn next_query_probes_outspend_after_refund_found() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let leaf = treenode(
        "leaf",
        Some("root"),
        tx_spending(
            OutPoint {
                txid: root.node_tx.compute_txid(),
                vout: 0,
            },
            2,
        ),
        0,
    );
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    // Once a confirmed refund output is found, its spend is probed to tell an
    // adoptable refund from an already-swept one.
    let refund_txid = Txid::from_byte_array([5u8; 32]);
    let queries = next_chain_queries(&prepared, &[refund_scan(&leaf_id, refund_txid, 42_000)]);
    assert!(queries.contains(&ChainQuery::Outspend(OutPoint {
        txid: refund_txid,
        vout: 0,
    })));
}

#[test]
fn interpret_marks_unavailable_unverified() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let leaf = treenode(
        "leaf",
        Some("root"),
        tx_spending(
            OutPoint {
                txid: root.node_tx.compute_txid(),
                vout: 0,
            },
            2,
        ),
        0,
    );
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        Observation {
            query: ChainQuery::Outspend(deposit),
            result: ChainResult::Unavailable,
        },
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert!(interp.unverified.contains(&id("root")));
    assert!(!interp.resolved.nodes.contains_key(&id("root")));
}

#[test]
fn interpret_falls_back_to_onchain_status() {
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root_tx = tx_spending(deposit, 1);
    let root_txid = root_tx.compute_txid();
    let mut root = treenode("root", None, root_tx, 0);
    root.status = TreeNodeStatus::OnChain;

    let leaf_parent_out = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf_cpfp = tx_spending(leaf_parent_out, 2);
    let leaf_cpfp_txid = leaf_cpfp.compute_txid();
    let leaf = treenode("leaf", Some("root"), leaf_cpfp, 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        // The chain cannot be read at all, the resume probe included, so the
        // walk starts at the deposit and its own fallback applies.
        Observation {
            query: ChainQuery::TxConfirmed(root_txid),
            result: ChainResult::Unavailable,
        },
        Observation {
            query: ChainQuery::Outspend(deposit),
            result: ChainResult::Unavailable,
        },
        spent(leaf_parent_out, leaf_cpfp_txid),
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert_eq!(
        interp.resolved.nodes.get(&id("root")),
        Some(&NodeState::ConfirmedCpfp { block_height: None })
    );
    assert_eq!(
        interp.resolved.nodes.get(&leaf_id),
        Some(&NodeState::ConfirmedCpfp { block_height: None })
    );
}

#[test]
fn interpret_flags_driven_child_below_operator_confirmed_node() {
    // The root's chain lookup is unavailable, so its confirmation rests on the
    // operators' OnChain flag: scan_funding can't see the spend, so the leaf
    // driven below it is flagged unverified rather than broadcast.
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let mut root = treenode("root", None, tx_spending(deposit, 1), 0);
    root.status = TreeNodeStatus::OnChain;
    let root_txid = root.node_tx.compute_txid();
    let leaf_parent = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf = treenode("leaf", Some("root"), tx_spending(leaf_parent, 2), 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        // The chain cannot be read at all, the resume probe included, so the
        // walk starts at the deposit and its own fallback applies.
        Observation {
            query: ChainQuery::TxConfirmed(root_txid),
            result: ChainResult::Unavailable,
        },
        Observation {
            query: ChainQuery::Outspend(deposit),
            result: ChainResult::Unavailable,
        },
        Observation {
            query: ChainQuery::Outspend(leaf_parent),
            result: ChainResult::Spend(None),
        },
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert_eq!(
        interp.resolved.nodes.get(&id("root")),
        Some(&NodeState::ConfirmedCpfp { block_height: None }),
        "root confirmed via the operator fallback"
    );
    assert!(
        !interp.resolved.nodes.contains_key(&leaf_id),
        "the leaf is the driven frontier"
    );
    assert!(
        interp.unverified.contains(&leaf_id),
        "a driven child below an operator-confirmed node is flagged unverified"
    );
}

#[test]
fn interpret_does_not_flag_chain_verified_unresolved_change() {
    // The root is confirmed on-chain (spend visible) but carries no anchor, so
    // its CPFP change can't be resolved. scan_funding still protects any reused
    // input, so the leaf driven below stays unconfirmed rather than flagged.
    let deposit = OutPoint {
        txid: Txid::from_byte_array([1u8; 32]),
        vout: 0,
    };
    let root = treenode("root", None, tx_spending(deposit, 1), 0);
    let root_txid = root.node_tx.compute_txid();
    let leaf_parent = OutPoint {
        txid: root_txid,
        vout: 0,
    };
    let leaf = treenode("leaf", Some("root"), tx_spending(leaf_parent, 2), 0);
    let leaf_id = leaf.id.clone();
    let prepared = prepared_of(root, leaf);

    let observed = vec![
        spent(deposit, root_txid),
        Observation {
            query: ChainQuery::Outspend(leaf_parent),
            result: ChainResult::Spend(None),
        },
        no_refund(&leaf_id),
    ];
    let interp = interpret_chain(&prepared, &observed);

    assert_eq!(
        interp.resolved.nodes.get(&id("root")),
        Some(&NodeState::ConfirmedCpfp { block_height: None }),
        "root is chain-confirmed but its change is unresolved"
    );
    assert!(
        !interp.unverified.contains(&leaf_id),
        "a chain-verified confirmation does not flag the driven child"
    );
}
