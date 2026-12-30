use std::str::FromStr;

use bitcoin::{Txid, hashes::Hash};
use spark::tree::tests::create_test_node_with_parent;

use crate::unilateral_exit::SpendInfo;

use super::*;

const LEAF: &str = "00000000-0000-0000-0000-00000000000a";
const SPLIT_2: &str = "00000000-0000-0000-0000-00000000000b";
const SPLIT_1: &str = "00000000-0000-0000-0000-00000000000c";
const BRANCH: &str = "00000000-0000-0000-0000-00000000000d";

fn parent_output(tag: u8) -> TxIn {
    TxIn {
        previous_output: OutPoint {
            txid: Txid::from_byte_array([tag; 32]),
            vout: 0,
        },
        sequence: Sequence::from_height(50),
        ..Default::default()
    }
}

fn spending(input: TxIn, outputs: Vec<TxOut>) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![input],
        output: outputs,
    }
}

fn direct_tx(outputs: Vec<TxOut>, tag: u8) -> Transaction {
    spending(parent_output(tag), outputs)
}

fn paying(value: u64, script_pubkey: ScriptBuf) -> TxOut {
    TxOut {
        value: Amount::from_sat(value),
        script_pubkey,
    }
}

fn key_path_script(node: &TreeNode) -> ScriptBuf {
    ScriptBuf::new_p2tr(
        &Secp256k1::verification_only(),
        node.verifying_public_key.x_only_public_key().0,
        None,
    )
}

fn node(
    id: &str,
    parent: Option<&str>,
    status: TreeNodeStatus,
    direct: Option<Transaction>,
) -> TreeNode {
    let mut node = create_test_node_with_parent(id, parent, status);
    node.direct_tx = direct;
    node
}

fn by_id(nodes: Vec<TreeNode>) -> HashMap<TreeNodeId, TreeNode> {
    nodes.into_iter().map(|n| (n.id.clone(), n)).collect()
}

fn parent_output_spent_by(node: &TreeNode, spender: &Transaction) -> Vec<Observation> {
    let outpoint = node.direct_tx.as_ref().unwrap().input[0].previous_output;
    vec![
        Observation {
            query: ChainQuery::Outspend(outpoint),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: spender.compute_txid(),
                confirmed: true,
                block_height: Some(100),
            })),
        },
        Observation {
            query: ChainQuery::Transaction(spender.compute_txid()),
            result: ChainResult::Transaction(spender.clone()),
        },
    ]
}

fn resolve(
    leaf: &TreeNode,
    nodes: &HashMap<TreeNodeId, TreeNode>,
    observed: &[Observation],
) -> WatchtowerExitLookup {
    let mut scan = scan_watchtower_exits(std::slice::from_ref(leaf), nodes, observed);
    assert!(scan.pending.is_empty(), "not executed: {:?}", scan.pending);
    scan.lookups.remove(&leaf.id).unwrap()
}

fn found(output: WatchtowerExitOutput) -> WatchtowerExitLookup {
    WatchtowerExitLookup::Found {
        output,
        block_height: Some(100),
    }
}

fn output_of(value: u64) -> WatchtowerExitOutput {
    WatchtowerExitOutput {
        leaf_id: TreeNodeId::from_str(LEAF).unwrap(),
        outpoint: OutPoint {
            txid: Txid::from_byte_array([9; 32]),
            vout: 0,
        },
        tx_out: paying(value, ScriptBuf::new()),
    }
}

fn regtest_address() -> Address {
    Address::from_str("bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080")
        .unwrap()
        .assume_checked()
}

#[test]
fn the_output_is_the_one_paying_the_leaf_key() {
    let leaf = node(LEAF, Some(SPLIT_2), TreeNodeStatus::WatchtowerExited, None);
    let confirmed = direct_tx(
        vec![
            paying(100, ScriptBuf::from_bytes(vec![1])),
            paying(9_800, key_path_script(&leaf)),
        ],
        1,
    );
    let split_1 = node(
        SPLIT_1,
        Some(BRANCH),
        TreeNodeStatus::OnChain,
        Some(confirmed.clone()),
    );
    let observed = parent_output_spent_by(&split_1, &confirmed);
    let nodes = by_id(vec![
        leaf.clone(),
        node(
            SPLIT_2,
            Some(SPLIT_1),
            TreeNodeStatus::Splitted,
            Some(direct_tx(vec![paying(9_900, key_path_script(&leaf))], 2)),
        ),
        split_1,
        node(BRANCH, None, TreeNodeStatus::OnChain, None),
    ]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: confirmed.compute_txid(),
                vout: 1,
            },
            tx_out: confirmed.output[1].clone(),
        })
    );
}

#[test]
fn the_output_is_in_the_direct_tx_the_chain_shows() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let held = direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1);
    let confirmed = spending(
        parent_output(1),
        vec![paying(9_300, key_path_script(&leaf))],
    );
    let split_1 = node(SPLIT_1, Some(BRANCH), TreeNodeStatus::OnChain, Some(held));
    let observed = parent_output_spent_by(&split_1, &confirmed);
    let nodes = by_id(vec![leaf.clone(), split_1]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: confirmed.compute_txid(),
                vout: 0,
            },
            tx_out: confirmed.output[0].clone(),
        })
    );
}

#[test]
fn a_spend_of_another_sequence_is_not_the_direct_tx() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let mut other_input = parent_output(1);
    other_input.sequence = Sequence::from_height(150);
    let other = spending(other_input, vec![paying(9_300, key_path_script(&leaf))]);
    let split_1 = node(
        SPLIT_1,
        Some(BRANCH),
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1)),
    );
    let observed = parent_output_spent_by(&split_1, &other);
    let nodes = by_id(vec![leaf.clone(), split_1]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        WatchtowerExitLookup::NotFound
    );
}

#[test]
fn the_chain_is_queried_one_step_at_a_time() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let confirmed = spending(
        parent_output(1),
        vec![paying(9_300, key_path_script(&leaf))],
    );
    let split_1 = node(
        SPLIT_1,
        Some(BRANCH),
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1)),
    );
    let observed = parent_output_spent_by(&split_1, &confirmed);
    let nodes = by_id(vec![leaf.clone(), split_1]);
    let leaves = [leaf];

    let lookup = |scan: &WatchtowerExitScan| scan.lookups[&leaves[0].id].clone();

    let first = scan_watchtower_exits(&leaves, &nodes, &[]);
    assert_eq!(first.pending, vec![observed[0].query.clone()]);
    assert_eq!(lookup(&first), WatchtowerExitLookup::Pending);
    let second = scan_watchtower_exits(&leaves, &nodes, &observed[..1]);
    assert_eq!(second.pending, vec![observed[1].query.clone()]);
    assert_eq!(lookup(&second), WatchtowerExitLookup::Pending);
    let done = scan_watchtower_exits(&leaves, &nodes, &observed);
    assert!(done.pending.is_empty());
    assert!(matches!(lookup(&done), WatchtowerExitLookup::Found { .. }));
}

#[test]
fn a_leaf_holding_part_of_the_paid_key_is_unrecoverable() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let mut sibling = leaf.clone();
    sibling.verifying_public_key = bitcoin::secp256k1::SecretKey::from_slice(&[7; 32])
        .unwrap()
        .public_key(&Secp256k1::signing_only());
    let confirmed = direct_tx(vec![paying(9_800, key_path_script(&sibling))], 1);
    let split_1 = node(
        SPLIT_1,
        Some(BRANCH),
        TreeNodeStatus::OnChain,
        Some(confirmed.clone()),
    );
    let observed = parent_output_spent_by(&split_1, &confirmed);
    let nodes = by_id(vec![leaf.clone(), split_1]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        WatchtowerExitLookup::Unrecoverable
    );
}

#[test]
fn an_on_chain_leaf_is_recovered_from_its_direct_tx_at_another_fee() {
    let mut leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::OnChain, None);
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let confirmed = spending(
        parent_output(3),
        vec![paying(9_500, key_path_script(&leaf))],
    );
    let observed = parent_output_spent_by(&leaf, &confirmed);
    let nodes = by_id(vec![
        leaf.clone(),
        node(
            SPLIT_1,
            None,
            TreeNodeStatus::OnChain,
            Some(direct_tx(vec![paying(9_900, key_path_script(&leaf))], 1)),
        ),
    ]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: confirmed.compute_txid(),
                vout: 0,
            },
            tx_out: confirmed.output[0].clone(),
        })
    );
}

#[test]
fn an_on_chain_leaf_its_refunds_recover_is_unilateral() {
    let mut leaf = node(LEAF, None, TreeNodeStatus::OnChain, None);
    let own_direct = direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3);
    leaf.direct_tx = Some(own_direct.clone());
    let mut own_node_tx = own_direct.clone();
    own_node_tx.output.push(paying(0, ScriptBuf::new()));
    leaf.node_tx = own_node_tx.clone();
    leaf.direct_refund_tx = Some(spending(
        TxIn {
            previous_output: OutPoint {
                txid: own_direct.compute_txid(),
                vout: 0,
            },
            ..Default::default()
        },
        vec![paying(9_700, ScriptBuf::new())],
    ));

    for spender in [own_direct, own_node_tx] {
        assert_eq!(
            resolve(
                &leaf,
                &HashMap::new(),
                &parent_output_spent_by(&leaf, &spender)
            ),
            WatchtowerExitLookup::Unilateral
        );
    }
}

#[test]
fn an_on_chain_leaf_without_a_direct_refund_is_recovered_from_the_direct_tx_it_holds() {
    let mut leaf = node(LEAF, None, TreeNodeStatus::OnChain, None);
    let own_direct = direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3);
    leaf.direct_tx = Some(own_direct.clone());
    let mut own_node_tx = own_direct.clone();
    own_node_tx.output.push(paying(0, ScriptBuf::new()));
    leaf.node_tx = own_node_tx.clone();

    assert_eq!(
        resolve(
            &leaf,
            &HashMap::new(),
            &parent_output_spent_by(&leaf, &own_direct)
        ),
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: own_direct.compute_txid(),
                vout: 0,
            },
            tx_out: own_direct.output[0].clone(),
        })
    );
    // The refund spends the output of its node tx.
    assert_eq!(
        resolve(
            &leaf,
            &HashMap::new(),
            &parent_output_spent_by(&leaf, &own_node_tx)
        ),
        WatchtowerExitLookup::Unilateral
    );
}

#[test]
fn a_recovered_leaf_without_a_direct_refund_finds_the_direct_tx_it_holds_again() {
    let mut leaf = node(
        LEAF,
        Some(SPLIT_1),
        TreeNodeStatus::WatchtowerExitRecovered,
        None,
    );
    let own_direct = direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3);
    leaf.direct_tx = Some(own_direct.clone());
    // The split node a zero-timelock renewal adds, on-chain through its node tx.
    let mut split_1 = node(
        SPLIT_1,
        None,
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_900, key_path_script(&leaf))], 1)),
    );
    split_1.node_tx = spending(
        parent_output(1),
        vec![
            paying(10_000, key_path_script(&leaf)),
            paying(0, ScriptBuf::new()),
        ],
    );
    let node_tx = split_1.node_tx.clone();
    let nodes = by_id(vec![leaf.clone(), split_1.clone()]);
    let mut observed = parent_output_spent_by(&split_1, &node_tx);
    observed.extend(parent_output_spent_by(&leaf, &own_direct));

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: own_direct.compute_txid(),
                vout: 0,
            },
            tx_out: own_direct.output[0].clone(),
        })
    );
}

#[test]
fn a_recovered_leaf_finds_its_output_again() {
    let mut leaf = node(LEAF, None, TreeNodeStatus::WatchtowerExitRecovered, None);
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let confirmed = spending(
        parent_output(3),
        vec![paying(9_500, key_path_script(&leaf))],
    );
    let observed = parent_output_spent_by(&leaf, &confirmed);

    assert!(matches!(
        resolve(&leaf, &HashMap::new(), &observed),
        WatchtowerExitLookup::Found { .. }
    ));
}

#[test]
fn a_spend_the_chain_does_not_show_takes_the_held_direct_tx() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let held = direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1);
    let split_1 = node(
        SPLIT_1,
        Some(BRANCH),
        TreeNodeStatus::OnChain,
        Some(held.clone()),
    );
    let outpoint = held.input[0].previous_output;
    let nodes = by_id(vec![
        leaf.clone(),
        split_1,
        node(
            BRANCH,
            None,
            TreeNodeStatus::OnChain,
            Some(direct_tx(vec![paying(9_900, key_path_script(&leaf))], 2)),
        ),
    ]);

    for result in [ChainResult::Spend(None), ChainResult::Unavailable] {
        let observed = [Observation {
            query: ChainQuery::Outspend(outpoint),
            result,
        }];
        assert_eq!(
            resolve(&leaf, &nodes, &observed),
            WatchtowerExitLookup::Unconfirmed(WatchtowerExitOutput {
                leaf_id: leaf.id.clone(),
                outpoint: OutPoint {
                    txid: held.compute_txid(),
                    vout: 0,
                },
                tx_out: held.output[0].clone(),
            })
        );
    }
}

#[test]
fn a_spender_the_chain_does_not_return_leaves_the_lookup_pending() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let split_1 = node(
        SPLIT_1,
        None,
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1)),
    );
    let spender = Txid::from_byte_array([8; 32]);
    let observed = [
        Observation {
            query: ChainQuery::Outspend(
                split_1.direct_tx.as_ref().unwrap().input[0].previous_output,
            ),
            result: ChainResult::Spend(Some(SpendInfo {
                spender_txid: spender,
                confirmed: true,
                block_height: Some(100),
            })),
        },
        Observation {
            query: ChainQuery::Transaction(spender),
            result: ChainResult::Unavailable,
        },
    ];
    let nodes = by_id(vec![leaf.clone(), split_1]);

    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        WatchtowerExitLookup::Pending
    );
}

#[test]
fn an_on_chain_leaf_takes_no_held_direct_tx() {
    let mut leaf = node(LEAF, None, TreeNodeStatus::OnChain, None);
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let observed = [Observation {
        query: ChainQuery::Outspend(leaf.direct_tx.as_ref().unwrap().input[0].previous_output),
        result: ChainResult::Unavailable,
    }];

    assert_eq!(
        resolve(&leaf, &HashMap::new(), &observed),
        WatchtowerExitLookup::Pending
    );
}

#[test]
fn a_recovered_leaf_without_its_own_result_takes_no_held_direct_tx() {
    let mut leaf = node(
        LEAF,
        Some(SPLIT_1),
        TreeNodeStatus::WatchtowerExitRecovered,
        None,
    );
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let split_1 = node(
        SPLIT_1,
        None,
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_900, key_path_script(&leaf))], 1)),
    );
    let outspend = |node: &TreeNode, result| Observation {
        query: ChainQuery::Outspend(node.direct_tx.as_ref().unwrap().input[0].previous_output),
        result,
    };
    let nodes = by_id(vec![leaf.clone(), split_1.clone()]);

    // The leaf's own direct tx may be the one in a block.
    let observed = [
        outspend(&leaf, ChainResult::Unavailable),
        outspend(&split_1, ChainResult::Spend(None)),
    ];
    assert_eq!(
        resolve(&leaf, &nodes, &observed),
        WatchtowerExitLookup::Pending
    );

    let observed = [
        outspend(&leaf, ChainResult::Spend(None)),
        outspend(&split_1, ChainResult::Unavailable),
    ];
    assert!(matches!(
        resolve(&leaf, &nodes, &observed),
        WatchtowerExitLookup::Unconfirmed(_)
    ));
}

fn input_of(node: &TreeNode) -> ChainQuery {
    ChainQuery::Outspend(node.direct_tx.as_ref().unwrap().input[0].previous_output)
}

#[test]
fn a_recovered_leaf_queries_the_input_of_its_on_chain_ancestor_first() {
    let mut leaf = node(
        LEAF,
        Some(SPLIT_1),
        TreeNodeStatus::WatchtowerExitRecovered,
        None,
    );
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let held = direct_tx(vec![paying(9_900, key_path_script(&leaf))], 1);
    let split_1 = node(SPLIT_1, None, TreeNodeStatus::OnChain, Some(held.clone()));
    let nodes = by_id(vec![leaf.clone(), split_1.clone()]);
    let leaves = [leaf.clone()];
    let ancestor_input = |result| Observation {
        query: input_of(&split_1),
        result,
    };

    let first = scan_watchtower_exits(&leaves, &nodes, &[]);
    assert_eq!(first.pending, vec![input_of(&split_1)]);

    // The ancestor's direct tx is in a block, so the leaf's own input is
    // not queried.
    let in_block = [ancestor_input(ChainResult::Spend(Some(SpendInfo {
        spender_txid: held.compute_txid(),
        confirmed: true,
        block_height: Some(100),
    })))];
    let done = scan_watchtower_exits(&leaves, &nodes, &in_block);
    assert!(done.pending.is_empty());
    assert_eq!(
        done.lookups[&leaf.id],
        found(WatchtowerExitOutput {
            leaf_id: leaf.id.clone(),
            outpoint: OutPoint {
                txid: held.compute_txid(),
                vout: 0,
            },
            tx_out: held.output[0].clone(),
        })
    );

    // It is in no block, so the leaf's own input is queried next.
    let unspent = [ancestor_input(ChainResult::Spend(None))];
    let second = scan_watchtower_exits(&leaves, &nodes, &unspent);
    assert_eq!(second.pending, vec![input_of(&leaf)]);
    assert_eq!(second.lookups[&leaf.id], WatchtowerExitLookup::Pending);
}

#[test]
fn a_recovered_leaf_queries_its_own_input_first_below_a_direct_tx_without_its_key() {
    let mut leaf = node(
        LEAF,
        Some(BRANCH),
        TreeNodeStatus::WatchtowerExitRecovered,
        None,
    );
    leaf.direct_tx = Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 3));
    let branch = node(
        BRANCH,
        None,
        TreeNodeStatus::OnChain,
        Some(direct_tx(vec![paying(9_900, ScriptBuf::new())], 1)),
    );
    let nodes = by_id(vec![leaf.clone(), branch.clone()]);
    let leaves = [leaf.clone()];
    let scan = |observed: &[Observation]| scan_watchtower_exits(&leaves, &nodes, observed);

    assert_eq!(scan(&[]).pending, vec![input_of(&leaf)]);

    // The leaf's own direct tx is in a block at another fee, so the
    // ancestor's input is not queried.
    let confirmed = spending(
        parent_output(3),
        vec![paying(9_500, key_path_script(&leaf))],
    );
    let observed = parent_output_spent_by(&leaf, &confirmed);
    assert_eq!(
        scan(&observed[..1]).pending,
        vec![observed[1].query.clone()]
    );
    let done = scan(&observed);
    assert!(done.pending.is_empty());
    assert!(matches!(
        done.lookups[&leaf.id],
        WatchtowerExitLookup::Found { .. }
    ));

    // Nothing in a block has the leaf's own input, so the ancestor's input
    // is queried next.
    let unspent = [Observation {
        query: input_of(&leaf),
        result: ChainResult::Spend(None),
    }];
    assert_eq!(scan(&unspent).pending, vec![input_of(&branch)]);
}

#[test]
fn nodes_without_an_on_chain_ancestor_do_not_find_the_output() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let nodes = by_id(vec![
        leaf.clone(),
        node(
            SPLIT_1,
            None,
            TreeNodeStatus::Splitted,
            Some(direct_tx(vec![paying(9_800, key_path_script(&leaf))], 1)),
        ),
    ]);

    assert_eq!(resolve(&leaf, &nodes, &[]), WatchtowerExitLookup::NotFound);
}

#[test]
fn a_missing_ancestor_does_not_find_the_output() {
    let leaf = node(LEAF, Some(SPLIT_1), TreeNodeStatus::WatchtowerExited, None);
    let nodes = by_id(vec![leaf.clone()]);

    assert_eq!(resolve(&leaf, &nodes, &[]), WatchtowerExitLookup::NotFound);
}

#[test]
fn a_cycle_in_the_parent_ids_does_not_find_the_output() {
    let leaf = node(LEAF, Some(SPLIT_2), TreeNodeStatus::WatchtowerExited, None);
    let nodes = by_id(vec![
        leaf.clone(),
        node(
            SPLIT_2,
            Some(SPLIT_1),
            TreeNodeStatus::WatchtowerExited,
            None,
        ),
        node(
            SPLIT_1,
            Some(SPLIT_2),
            TreeNodeStatus::WatchtowerExited,
            None,
        ),
    ]);

    assert_eq!(resolve(&leaf, &nodes, &[]), WatchtowerExitLookup::NotFound);
}

#[test]
fn the_recovery_pays_the_value_less_the_fee_in_a_replaceable_version_3_tx() {
    let output = output_of(10_000);
    let destination = regtest_address();

    let recovery =
        build_watchtower_exit_recovery(&output, &destination, Fee::Fixed { amount: 500 }).unwrap();

    let tx = &recovery.tx;
    assert_eq!(tx.version, Version::non_standard(3));
    assert_eq!(tx.input.len(), 1);
    assert_eq!(tx.input[0].previous_output, output.outpoint);
    assert_eq!(tx.input[0].sequence, Sequence::ENABLE_RBF_NO_LOCKTIME);
    assert!(tx.input[0].witness.is_empty());
    assert_eq!(tx.output.len(), 1);
    assert_eq!(tx.output[0].value, Amount::from_sat(9_500));
    assert_eq!(tx.output[0].script_pubkey, destination.script_pubkey());
    assert_eq!(recovery.fee_sat, 500);
}

#[test]
fn a_rate_is_charged_on_the_signed_size() {
    let output = output_of(10_000);
    let destination = regtest_address();

    let recovery =
        build_watchtower_exit_recovery(&output, &destination, Fee::Rate { sat_per_vbyte: 2 })
            .unwrap();

    let mut signed = recovery.tx.clone();
    signed.input[0].witness = Witness::from_slice(&[[0u8; 64]]);
    assert_eq!(recovery.vsize, signed.vsize() as u64);
    assert_eq!(recovery.fee_sat, 2 * recovery.vsize);
    assert_eq!(
        recovery.tx.output[0].value.to_sat(),
        10_000 - recovery.fee_sat
    );
}

#[test]
fn a_zero_fee_pays_out_the_whole_output() {
    let recovery = build_watchtower_exit_recovery(
        &output_of(10_000),
        &regtest_address(),
        Fee::Rate { sat_per_vbyte: 0 },
    )
    .unwrap();

    assert_eq!(recovery.fee_sat, 0);
    assert_eq!(recovery.tx.output[0].value, Amount::from_sat(10_000));
}

#[test]
fn a_fee_leaving_dust_is_built_as_asked() {
    let recovery = build_watchtower_exit_recovery(
        &output_of(1_000),
        &regtest_address(),
        Fee::Fixed { amount: 999 },
    )
    .unwrap();

    assert_eq!(recovery.tx.output[0].value, Amount::from_sat(1));
}

#[test]
fn a_recovery_that_leaves_less_than_dust_has_no_payout() {
    let script = regtest_address().script_pubkey();
    let dust = script.minimal_non_dust();
    let fee = Fee::Fixed { amount: 500 };
    let payout = |value: Amount| watchtower_exit_recovery_payout(value, &script, fee);

    assert_eq!(payout(dust + Amount::from_sat(500)), Some(dust));
    assert_eq!(payout(dust + Amount::from_sat(499)), None);
    assert_eq!(payout(Amount::from_sat(500)), None);
}

#[test]
fn a_fee_taking_the_whole_output_builds_nothing() {
    let recovery = build_watchtower_exit_recovery(
        &output_of(1_000),
        &regtest_address(),
        Fee::Fixed { amount: 1_000 },
    );

    assert_eq!(recovery, None);
}

#[test]
fn a_fee_above_the_value_builds_nothing() {
    let recovery = build_watchtower_exit_recovery(
        &output_of(1_000),
        &regtest_address(),
        Fee::Fixed { amount: 2_000 },
    );

    assert_eq!(recovery, None);
}
