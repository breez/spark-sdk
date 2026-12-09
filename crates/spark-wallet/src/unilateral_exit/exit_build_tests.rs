use super::*;
use bitcoin::{
    Amount, CompressedPublicKey, ScriptBuf, TxOut, Weight,
    absolute::LockTime,
    hashes::Hash,
    key::Secp256k1,
    secp256k1::{PublicKey, SecretKey},
    transaction::Version,
};
use spark::{
    Identifier,
    services::{
        CpfpChain, CpfpFundingStrategy, CpfpParent, FundingEntry, ServiceError,
        UnilateralExitLeafFilter, UnilateralExitSelectedLeaf, compute_cpfp_package_fee,
        compute_sweep_fee, plan_unilateral_exit, quote_unilateral_exit,
    },
    tree::{SigningKeyshare, TreeNodeStatus},
};
use std::str::FromStr;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const FEE_RATE: u64 = 250;
const TEST_PUBKEY: &str = "02e6642fd69bd211f93f7f1f36ca51a26a5290eb2dd1b0d8279a87bb0d480c8443";

fn anchor_tx(nonce: u32) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::from_height(nonce).unwrap(),
        input: vec![],
        output: vec![TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
        }],
    }
}

/// The refund of a leaf that `node` makes: an output that holds the leaf's
/// value, then the anchor.
fn refund_tx(nonce: u32) -> Transaction {
    let mut tx = anchor_tx(nonce);
    tx.output.insert(
        0,
        TxOut {
            value: Amount::from_sat(100_000),
            script_pubkey: ScriptBuf::new(),
        },
    );
    tx
}

fn tx_paying(value: u64, nonce: u32) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::from_height(nonce).unwrap(),
        input: vec![],
        output: vec![TxOut {
            value: Amount::from_sat(value),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

fn node(
    id: &str,
    parent: Option<&str>,
    node_tx: Transaction,
    refund_tx: Option<Transaction>,
) -> TreeNode {
    let pk = PublicKey::from_str(TEST_PUBKEY).unwrap();
    TreeNode {
        id: TreeNodeId::from_str(id).unwrap(),
        tree_id: "test".to_string(),
        value: 100_000,
        parent_node_id: parent.map(|p| TreeNodeId::from_str(p).unwrap()),
        node_tx,
        refund_tx,
        direct_tx: None,
        direct_refund_tx: None,
        direct_from_cpfp_refund_tx: None,
        vout: 0,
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

fn funding(value: u64) -> CpfpInput {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let pk = PublicKey::from_secret_key(&secp, &sk);
    let script_pubkey =
        Address::p2wpkh(&CompressedPublicKey(pk), bitcoin::Network::Testnet).script_pubkey();
    CpfpInput {
        outpoint: OutPoint {
            txid: Txid::from_byte_array([7u8; 32]),
            vout: 0,
        },
        witness_utxo: TxOut {
            value: Amount::from_sat(value),
            script_pubkey,
        },
        signed_input_weight: 272,
    }
}

fn single_leaf_plan() -> UnilateralExitPlan {
    let root = node("root", None, anchor_tx(1), None);
    let leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    plan_of(root, leaf)
}

fn direct_leaf_plan() -> UnilateralExitPlan {
    let root = node("root", None, anchor_tx(1), None);
    let mut leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    leaf.direct_tx = Some(anchor_tx(4));
    leaf.direct_refund_tx = Some(anchor_tx(5));
    plan_of(root, leaf)
}

fn plan_of(root: TreeNode, leaf: TreeNode) -> UnilateralExitPlan {
    let leaf_id = leaf.id.clone();
    branch_plan(
        to_node_map(vec![root, leaf]),
        vec![(leaf_id, vec![funding(100_000)])],
        None,
    )
}

/// A per-branch plan over `tree_nodes`: each leaf in order, its CPFP parents
/// in one chain as the planner groups them, funded by its inputs.
fn branch_plan(
    tree_nodes: HashMap<TreeNodeId, TreeNode>,
    leaves: Vec<(TreeNodeId, Vec<CpfpInput>)>,
    fan_out_psbt: Option<bitcoin::Psbt>,
) -> UnilateralExitPlan {
    let mut covered = HashSet::new();
    let mut selected_leaves = Vec::new();
    let mut chain_funding = Vec::new();
    for (leaf_id, inputs) in leaves {
        let leaf = &tree_nodes[&leaf_id];
        let mut parents: Vec<CpfpParent> = walk_unilateral_exit_chain(&tree_nodes, leaf)
            .unwrap()
            .into_iter()
            .map(|node| CpfpParent {
                txid: node.node_tx.compute_txid(),
                weight: node.node_tx.weight(),
            })
            .filter(|parent| covered.insert(parent.txid))
            .collect();
        if let Some(refund) = leaf.refund_tx.as_ref().filter(|tx| has_anchor(tx)) {
            parents.push(CpfpParent {
                txid: refund.compute_txid(),
                weight: refund.weight(),
            });
        }
        let chain = CpfpChain {
            parents,
            sweep_change: true,
        };
        chain_funding.push(CpfpFunding {
            chain: chain.clone(),
            inputs,
        });
        selected_leaves.push(UnilateralExitSelectedLeaf {
            id: leaf_id.clone(),
            value: 100_000,
            estimated_cost: 2_000,
            cpfp_cost: 2_000,
            refund_fee: 0,
            funding: vec![FundingEntry {
                leaf_id,
                chain,
                amount_sat: 2_000,
                weight: Weight::from_wu(2_000),
            }],
        });
    }
    UnilateralExitPlan {
        selected_leaves,
        fan_out_psbt,
        funding: chain_funding,
        tree_nodes,
    }
}

fn id(s: &str) -> TreeNodeId {
    TreeNodeId::from_str(s).unwrap()
}

#[test]
fn build_fresh_drives_node_and_refund() {
    let build = build_exit(&single_leaf_plan(), &ResolvedExitState::default(), FEE_RATE).unwrap();

    assert!(
        build.fan_out.is_none(),
        "single-input plan needs no fan-out"
    );
    assert_eq!(build.branches.len(), 1);
    let txs = &build.branches[0].txs;
    assert_eq!(txs.len(), 3);
    assert!(
        txs.iter().all(|t| t.to_sign.is_some()),
        "every driven tx carries a CPFP child to sign"
    );
    let refund = txs.last().unwrap();
    assert_eq!(refund.kind, ExitTxKind::Refund);
    assert_eq!(build.refund_outputs.len(), 1);
    assert_eq!(build.refund_outputs[0].signing_key.derived_from, id("leaf"));
    assert_eq!(build.refund_outputs[0].outpoint.txid, refund.txid);
    assert_eq!(build.refund_outputs[0].outpoint.vout, 0);
    assert_eq!(build.cpfp_change_inputs.len(), 1);
}

fn anchorless_refund(value: u64) -> Transaction {
    let mut script = vec![0x51, 0x20];
    script.extend_from_slice(&[7u8; 32]);
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![bitcoin::TxIn::default()],
        output: vec![TxOut {
            value: Amount::from_sat(value),
            script_pubkey: ScriptBuf::from_bytes(script),
        }],
    }
}

#[test]
fn build_pays_an_anchorless_refund_from_the_leaf() {
    let root = node("root", None, anchor_tx(1), None);
    let refund_tx = anchorless_refund(100_000);
    let leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx.clone()));
    let plan = plan_of(root, leaf);

    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE).unwrap();

    let txs = &build.branches[0].txs;
    assert_eq!(txs.len(), 3);
    let refund = txs.last().unwrap();
    assert_eq!(refund.kind, ExitTxKind::Refund);
    assert_eq!(refund.txid, refund_tx.compute_txid());
    assert!(refund.to_sign.is_none(), "the funding pays nothing for it");
    let child = refund.cpfp_tx.as_ref().expect("a child pays its fee");
    assert_eq!(
        child.input[0].previous_output,
        OutPoint {
            txid: refund.txid,
            vout: 0
        }
    );
    assert_eq!(
        child.output[0].script_pubkey,
        refund_tx.output[0].script_pubkey
    );

    let fee = spark::services::anchorless_refund_package_fee(&refund_tx, FEE_RATE);
    assert_eq!(build.refund_fee_sat, fee);
    assert_eq!(child.output[0].value.to_sat(), 100_000 - fee);

    // The sweep takes the child's output, not the refund's.
    assert_eq!(build.refund_outputs.len(), 1);
    assert_eq!(
        build.refund_outputs[0].outpoint,
        OutPoint {
            txid: child.compute_txid(),
            vout: 0
        }
    );
    assert_eq!(build.refund_outputs[0].value, 100_000 - fee);
    // What the node's cpfp children left of the funding goes to the sweep too.
    assert_eq!(build.cpfp_change_inputs.len(), 1);
    let anchored =
        build_exit(&single_leaf_plan(), &ResolvedExitState::default(), FEE_RATE).unwrap();
    assert!(build.cpfp_fee_sat < anchored.cpfp_fee_sat);
}

#[test]
fn build_adopts_confirmed_refund() {
    let adopted_outpoint = OutPoint {
        txid: Txid::from_byte_array([0x42; 32]),
        vout: 0,
    };
    let resolved = ResolvedExitState {
        refunds: [(
            id("leaf"),
            RefundState::Adopted(ConfirmedRefund {
                block_height: None,
                tx: anchor_tx(9),
                outpoint: adopted_outpoint,
                value: 55_000,
            }),
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };

    let build = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    let refund = build.branches[0].txs.last().unwrap();
    assert_eq!(refund.kind, ExitTxKind::Refund);
    assert!(
        refund.to_sign.is_none(),
        "an adopted refund needs no CPFP child"
    );
    assert_eq!(build.refund_outputs.len(), 1);
    assert_eq!(build.refund_outputs[0].signing_key.derived_from, id("leaf"));
    assert_eq!(build.refund_outputs[0].outpoint, adopted_outpoint);
    assert_eq!(build.refund_outputs[0].value, 55_000);
    assert!(
        build.cpfp_change_inputs.is_empty(),
        "no refund child was built, so no terminal change feeds the sweep"
    );
}

#[test]
fn build_skips_confirmed_node() {
    let resolved = ResolvedExitState {
        nodes: [(id("root"), NodeState::ConfirmedCpfp { block_height: None })]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let build = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    let txs = &build.branches[0].txs;
    let root = &txs[0];
    assert_eq!(root.node_id.as_ref(), Some(&id("root")));
    assert!(root.to_sign.is_none(), "a confirmed node carries no child");
    assert_eq!(root.status, ExitTxStatus::Confirmed { block_height: None });
    assert!(
        txs.iter().skip(1).all(|t| t.to_sign.is_some()),
        "nodes below the confirmed one are still driven"
    );
}

#[test]
fn build_drives_direct_refund() {
    let resolved = ResolvedExitState {
        nodes: [
            (id("root"), NodeState::ConfirmedCpfp { block_height: None }),
            (
                id("leaf"),
                NodeState::ConfirmedDirect { block_height: None },
            ),
        ]
        .into_iter()
        .collect(),
        refunds: [(id("leaf"), RefundState::DriveDirect)]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let build = build_exit(&direct_leaf_plan(), &resolved, FEE_RATE).unwrap();
    let txs = &build.branches[0].txs;
    assert_eq!(txs.len(), 3, "root, leaf (direct), refund (direct)");
    let leaf_tx = &txs[1];
    assert_eq!(leaf_tx.node_id.as_ref(), Some(&id("leaf")));
    assert_eq!(leaf_tx.txid, anchor_tx(4).compute_txid());
    assert!(leaf_tx.to_sign.is_none(), "a direct node pays its own fee");
    let refund = &txs[2];
    assert_eq!(refund.kind, ExitTxKind::Refund);
    assert_eq!(refund.txid, anchor_tx(5).compute_txid());
    assert!(refund.to_sign.is_none(), "a direct refund pays its own fee");
    assert_eq!(build.refund_outputs.len(), 1);
    assert_eq!(build.refund_outputs[0].signing_key.derived_from, id("leaf"));
    assert_eq!(build.refund_outputs[0].outpoint.txid, refund.txid);
    assert!(
        build.cpfp_change_inputs.is_empty(),
        "no cpfp child was built, so no terminal change feeds the sweep"
    );
}

#[test]
fn build_emits_nothing_for_stopped_branch() {
    let resolved = ResolvedExitState {
        stopped: [id("leaf")].into_iter().collect(),
        ..Default::default()
    };
    let build = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    assert!(
        build.branches[0].txs.is_empty(),
        "a stopped branch emits no transactions"
    );
    assert!(
        build.refund_outputs.is_empty(),
        "a stopped branch yields no refund to sweep"
    );
    assert!(build.cpfp_change_inputs.is_empty());
}

#[test]
fn build_stopped_branch_still_adopts_surfaced_refund() {
    let adopted_outpoint = OutPoint {
        txid: Txid::from_byte_array([0x43; 32]),
        vout: 0,
    };
    let resolved = ResolvedExitState {
        stopped: [id("leaf")].into_iter().collect(),
        refunds: [(
            id("leaf"),
            RefundState::Adopted(ConfirmedRefund {
                block_height: None,
                tx: anchor_tx(9),
                outpoint: adopted_outpoint,
                value: 40_000,
            }),
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let build = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    assert_eq!(build.refund_outputs.len(), 1);
    assert_eq!(build.refund_outputs[0].signing_key.derived_from, id("leaf"));
    assert_eq!(build.refund_outputs[0].outpoint, adopted_outpoint);
}

#[test]
fn build_omits_swept_leaf_refund() {
    let resolved = ResolvedExitState {
        nodes: [
            (id("root"), NodeState::ConfirmedCpfp { block_height: None }),
            (id("leaf"), NodeState::ConfirmedCpfp { block_height: None }),
        ]
        .into_iter()
        .collect(),
        refunds: [(id("leaf"), RefundState::Swept)].into_iter().collect(),
        ..Default::default()
    };
    let build = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    assert!(
        build.refund_outputs.is_empty(),
        "a swept leaf yields no refund output to sweep"
    );
    assert!(
        !build.branches[0]
            .txs
            .iter()
            .any(|t| t.kind == ExitTxKind::Refund),
        "a swept leaf emits no refund tx"
    );
    assert!(build.cpfp_change_inputs.is_empty());
}

fn shared_ancestor_plan() -> UnilateralExitPlan {
    let root = node("root", None, anchor_tx(1), None);
    let mid = node("mid", Some("root"), anchor_tx(2), None);
    let leaf_a = node("leafA", Some("mid"), anchor_tx(3), Some(refund_tx(4)));
    let leaf_b = node("leafB", Some("mid"), anchor_tx(5), Some(refund_tx(6)));
    let (id_a, id_b) = (leaf_a.id.clone(), leaf_b.id.clone());
    branch_plan(
        to_node_map(vec![root, mid, leaf_a, leaf_b]),
        vec![
            (id_a, vec![funding(100_000)]),
            (id_b, vec![funding(100_000)]),
        ],
        None,
    )
}

#[test]
fn build_dedups_shared_ancestors_and_threads_dependencies() {
    let plan = shared_ancestor_plan();
    let mid_txid = anchor_tx(2).compute_txid();
    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE).unwrap();

    assert_eq!(build.branches.len(), 2);
    let all_txs: Vec<&ExitTx> = build.branches.iter().flat_map(|b| b.txs.iter()).collect();

    for shared in ["root", "mid"] {
        let count = all_txs
            .iter()
            .filter(|t| t.node_id.as_ref() == Some(&id(shared)))
            .count();
        assert_eq!(
            count, 1,
            "shared ancestor {shared} must appear exactly once"
        );
    }

    let second = &build.branches[1];
    let leaf_node = second
        .txs
        .iter()
        .find(|t| t.kind == ExitTxKind::Node)
        .expect("the second branch emits its own leaf node");
    assert!(
        leaf_node.depends_on.contains(&mid_txid),
        "the second branch's leaf must depend on the shared ancestor mid"
    );

    assert_eq!(build.refund_outputs.len(), 2);
}

/// Two branches sharing root and mid, funded by a single fan-out that pays
/// each branch one output.
fn shared_ancestor_plan_with_fan_out() -> UnilateralExitPlan {
    let root = node("root", None, anchor_tx(1), None);
    let mid = node("mid", Some("root"), anchor_tx(2), None);
    let leaf_a = node("leafA", Some("mid"), anchor_tx(3), Some(refund_tx(4)));
    let leaf_b = node("leafB", Some("mid"), anchor_tx(5), Some(refund_tx(6)));

    let mut fund_a = funding(100_000);
    fund_a.outpoint.vout = 0;
    let mut fund_b = funding(100_000);
    fund_b.outpoint.vout = 1;

    let fan_out_tx = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: OutPoint {
                txid: Txid::from_byte_array([0x99; 32]),
                vout: 0,
            },
            ..Default::default()
        }],
        output: vec![fund_a.witness_utxo.clone(), fund_b.witness_utxo.clone()],
    };
    let fan_out_txid = fan_out_tx.compute_txid();
    let fan_out_psbt = bitcoin::Psbt::from_unsigned_tx(fan_out_tx).unwrap();
    fund_a.outpoint.txid = fan_out_txid;
    fund_b.outpoint.txid = fan_out_txid;

    let (id_a, id_b) = (leaf_a.id.clone(), leaf_b.id.clone());
    branch_plan(
        to_node_map(vec![root, mid, leaf_a, leaf_b]),
        vec![(id_a, vec![fund_a]), (id_b, vec![fund_b])],
        Some(fan_out_psbt),
    )
}

#[test]
fn build_fanout_shared_ancestor_threads_fanout_dependency() {
    let plan = shared_ancestor_plan_with_fan_out();
    let fan_out_txid = plan
        .fan_out_psbt
        .as_ref()
        .unwrap()
        .unsigned_tx
        .compute_txid();
    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE).unwrap();

    // The first branch drives root first, so its root depends on the fan-out.
    let first_root = build.branches[0]
        .txs
        .iter()
        .find(|t| t.node_id.as_ref() == Some(&id("root")))
        .expect("the first branch emits root");
    assert!(
        first_root.depends_on.contains(&fan_out_txid),
        "the first branch's first driven node depends on the fan-out"
    );

    // The second branch shares root and mid (already emitted), so its own leaf
    // is its first driven node. Its CPFP child spends the fan-out's per-branch
    // output, so it must depend on the fan-out too.
    let second_first = build.branches[1]
        .txs
        .iter()
        .find(|t| t.kind == ExitTxKind::Node)
        .expect("the second branch emits its own leaf node");
    assert!(
        second_first.depends_on.contains(&fan_out_txid),
        "the second branch's first driven node must depend on the fan-out"
    );
}

#[test]
fn resumed_branch_hangs_the_fanout_dependency_on_the_first_built_tx() {
    // Resume with the shared ancestors already in a block. They are emitted
    // first but build no child, so the leaf's child is what spends the
    // fan-out output. A confirmed transaction never waits on anything, so a
    // dependency parked on one is silently lost.
    let plan = shared_ancestor_plan_with_fan_out();
    let fan_out_txid = plan
        .fan_out_psbt
        .as_ref()
        .unwrap()
        .unsigned_tx
        .compute_txid();
    let resolved = ResolvedExitState {
        nodes: [
            (
                id("root"),
                NodeState::ConfirmedCpfp {
                    block_height: Some(1),
                },
            ),
            (
                id("mid"),
                NodeState::ConfirmedCpfp {
                    block_height: Some(2),
                },
            ),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let build = build_exit(&plan, &resolved, FEE_RATE).unwrap();

    for branch in &build.branches {
        let carrying: Vec<&ExitTx> = branch
            .txs
            .iter()
            .filter(|t| t.depends_on.contains(&fan_out_txid))
            .collect();
        assert_eq!(
            carrying.len(),
            1,
            "exactly one tx per branch waits on the fan-out"
        );
        assert!(
            carrying[0].to_sign.is_some(),
            "the tx waiting on the fan-out is the one whose child spends it"
        );
    }
}

#[test]
fn flag_unverified_preserves_confirmed_downstream_tx() {
    // Both txs are in the unverified set, but only the unconfirmed one is
    // upgraded: a confirmed child on the same branch keeps its status.
    let node_tx = |nonce| ExitTx {
        kind: ExitTxKind::Node,
        node_id: Some(id(if nonce == 1 { "mid" } else { "leaf" })),
        txid: anchor_tx(nonce).compute_txid(),
        base_tx: anchor_tx(nonce),
        to_sign: None,
        cpfp_tx: None,
        csv_timelock_blocks: None,
        depends_on: vec![],
        status: if nonce == 1 {
            ExitTxStatus::Confirmed { block_height: None }
        } else {
            ExitTxStatus::Unconfirmed
        },
    };
    let mut build = UnilateralExitBuild {
        fan_out: None,
        branches: vec![ExitBranch {
            leaf_id: id("leaf"),
            txs: vec![node_tx(1), node_tx(2)],
        }],
        refund_outputs: vec![],
        cpfp_change_inputs: vec![],
        recoverable_value_sat: 0,
        cpfp_fee_sat: 0,
        fanout_fee_sat: 0,
        refund_fee_sat: 0,
    };
    let interpretation = ChainInterpretation {
        resolved: ResolvedExitState::default(),
        unverified: [id("mid"), id("leaf")].into_iter().collect(),
    };
    flag_unverified_txs(&mut build, &interpretation);

    let txs = &build.branches[0].txs;
    assert_eq!(
        txs[0].status,
        ExitTxStatus::Confirmed { block_height: None },
        "a confirmed downstream tx is not downgraded"
    );
    assert_eq!(
        txs[1].status,
        ExitTxStatus::Unverified,
        "the unconfirmed driven tx is upgraded to unverified"
    );
}

fn psbt_fee(psbt: &bitcoin::Psbt) -> u64 {
    let ins: u64 = psbt
        .inputs
        .iter()
        .filter_map(|i| i.witness_utxo.as_ref())
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    let outs: u64 = psbt
        .unsigned_tx
        .output
        .iter()
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    ins.saturating_sub(outs)
}

#[test]
fn build_cpfp_fee_sums_built_cpfp_children() {
    let build = build_exit(&single_leaf_plan(), &ResolvedExitState::default(), FEE_RATE).unwrap();
    assert!(
        build.fan_out.is_none(),
        "single-input plan needs no fan-out"
    );
    let children_fee: u64 = build
        .branches
        .iter()
        .flat_map(|b| b.txs.iter())
        .filter_map(|t| t.to_sign.as_ref())
        .map(psbt_fee)
        .fold(0u64, u64::saturating_add);
    assert!(children_fee > 0);
    assert_eq!(build.cpfp_fee_sat, children_fee);
    assert_eq!(build.fanout_fee_sat, 0);
}

#[test]
fn resume_confirmed_node_lowers_total_fee() {
    let all_driven =
        build_exit(&single_leaf_plan(), &ResolvedExitState::default(), FEE_RATE).unwrap();
    let resolved = ResolvedExitState {
        nodes: [(id("root"), NodeState::ConfirmedCpfp { block_height: None })]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let resumed = build_exit(&single_leaf_plan(), &resolved, FEE_RATE).unwrap();
    assert!(
        resumed.cpfp_fee_sat < all_driven.cpfp_fee_sat,
        "a confirmed node is not rebuilt, so the resume pays less \
             ({} vs {})",
        resumed.cpfp_fee_sat,
        all_driven.cpfp_fee_sat
    );
}

#[test]
fn plan_single_leaf_two_utxo_funding_boundary_is_exact() {
    // A single leaf funded with TWO UTXOs: build funds the first CPFP child with
    // both, so its fee is sized on their combined weight. The plan gate must
    // charge that, not the one-input estimate the selection pass uses; otherwise
    // funding in the gap passes the plan then fails build_cpfp_child.
    let root = node("root", None, anchor_tx(1), None);
    let leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    let leaf_id = leaf.id.clone();
    let nodes: HashMap<TreeNodeId, TreeNode> = [(id("root"), root), (leaf_id.clone(), leaf)]
        .into_iter()
        .collect();

    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dest_len = change_len;

    // The first child's extra fee for the second input (272 wu more), which the
    // old one-input gate omitted. The first bumped tx is the root's node_tx.
    let two_input = compute_cpfp_package_fee(
        anchor_tx(1).weight(),
        Weight::from_wu(544),
        change_len,
        FEE_RATE,
    );
    let one_input = compute_cpfp_package_fee(
        anchor_tx(1).weight(),
        Weight::from_wu(272),
        change_len,
        FEE_RATE,
    );
    let extra_second_input_fee = two_input - one_input;
    assert!(extra_second_input_fee > 0);

    let two = |total: u64| {
        let mut a = funding(total / 2);
        a.outpoint.vout = 0;
        let mut b = funding(total - total / 2);
        b.outpoint.vout = 1;
        plan_unilateral_exit(
            nodes.clone(),
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::ProfitableOnly,
            vec![a, b],
            CpfpFundingStrategy::PerBranch,
            FEE_RATE,
            dest_len,
            &ExitChainState::default(),
        )
    };
    let one = |total: u64| {
        let mut only = funding(total);
        only.outpoint.vout = 0;
        plan_unilateral_exit(
            nodes.clone(),
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::ProfitableOnly,
            vec![only],
            CpfpFundingStrategy::PerBranch,
            FEE_RATE,
            dest_len,
            &ExitChainState::default(),
        )
    };

    // The gate reports its exact floor when funding is zero.
    let floor_two = match two(0) {
        Err(ServiceError::InsufficientCpfpBudget { required_sat }) => required_sat,
        other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
    };
    let floor_one = match one(0) {
        Err(ServiceError::InsufficientCpfpBudget { required_sat }) => required_sat,
        other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
    };
    // The two-UTXO floor is exactly the one-UTXO floor plus the first child's
    // second-input fee: the window the old one-input gate under-charged.
    assert_eq!(floor_two, floor_one + extra_second_input_fee);

    // Exactly the two-UTXO floor both plans AND builds: no plan/build mismatch.
    let plan = two(floor_two).expect("funding at the two-UTXO floor plans");
    assert!(plan.fan_out_psbt.is_none());
    assert_eq!(plan.funding.len(), 1);
    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE)
        .expect("funding at the plan floor also builds");
    assert_eq!(build.cpfp_change_inputs.len(), 1);

    // One sat under rejects up front with that exact floor.
    match two(floor_two - 1) {
        Err(ServiceError::InsufficientCpfpBudget { required_sat }) => {
            assert_eq!(required_sat, floor_two);
        }
        other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
    }
    // Funding the old one-input gate would have accepted is now rejected.
    assert!(two(floor_one).is_err());
}

#[test]
fn plan_two_branch_multi_input_builds() {
    // Two independent leaves, each funded with two UTXOs: the assignment lands
    // two inputs per branch and the build funds each branch's first CPFP child
    // with both. Proves the multi-branch arm handles >1 input per branch.
    let leaf_a = node("leafA", None, anchor_tx(1), Some(refund_tx(2)));
    let leaf_b = node("leafB", None, anchor_tx(3), Some(refund_tx(4)));
    let a_id = leaf_a.id.clone();
    let b_id = leaf_b.id.clone();
    let nodes: HashMap<TreeNodeId, TreeNode> = [(a_id.clone(), leaf_a), (b_id.clone(), leaf_b)]
        .into_iter()
        .collect();

    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    // Each identical branch's one-UTXO requirement, split across two inputs so
    // the assignment lands two per branch.
    let quote = quote_unilateral_exit(
        &nodes,
        &[a_id.clone(), b_id.clone()],
        UnilateralExitLeafFilter::ProfitableOnly,
        272,
        change_len,
        dust,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &ExitChainState::default(),
    )
    .unwrap();
    let half = quote.per_branch_funding[0].1 / 2 + 1;

    let inputs: Vec<CpfpInput> = (0..4u32)
        .map(|vout| {
            let mut f = funding(half);
            f.outpoint.vout = vout;
            f
        })
        .collect();
    let plan = plan_unilateral_exit(
        nodes,
        &[a_id, b_id],
        UnilateralExitLeafFilter::ProfitableOnly,
        inputs,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &ExitChainState::default(),
    )
    .unwrap();
    assert!(
        plan.fan_out_psbt.is_none(),
        "four inputs partition two-per-branch without a fan-out"
    );
    assert_eq!(plan.funding.len(), 2);
    assert!(
        plan.funding.iter().all(|f| f.inputs.len() == 2),
        "each branch is funded with two inputs"
    );
    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE).unwrap();
    assert_eq!(build.branches.len(), 2);
}

#[test]
fn plan_three_leaves_two_utxos_fans_out_and_builds() {
    // Case e: more leaves than funding UTXOs. The plan fans out (2 inputs, 3
    // outputs) and build_exit threads all three branches off that fan-out.
    let leaf_a = node("leafA", None, anchor_tx(1), Some(refund_tx(2)));
    let leaf_b = node("leafB", None, anchor_tx(3), Some(refund_tx(4)));
    let leaf_c = node("leafC", None, anchor_tx(5), Some(refund_tx(6)));
    let (a_id, b_id, c_id) = (leaf_a.id.clone(), leaf_b.id.clone(), leaf_c.id.clone());
    let nodes: HashMap<TreeNodeId, TreeNode> = [
        (a_id.clone(), leaf_a),
        (b_id.clone(), leaf_b),
        (c_id.clone(), leaf_c),
    ]
    .into_iter()
    .collect();

    // Two UTXOs cannot be matched one-per-branch across three leaves. Funded
    // generously so the fan-out itself is affordable.
    let two = |v: u64| {
        let mut a = funding(v);
        a.outpoint.vout = 0;
        let mut b = funding(v);
        b.outpoint.vout = 1;
        vec![a, b]
    };
    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let plan = plan_unilateral_exit(
        nodes,
        &[a_id, b_id, c_id],
        UnilateralExitLeafFilter::ProfitableOnly,
        two(50_000),
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &ExitChainState::default(),
    )
    .unwrap();
    assert!(
        plan.fan_out_psbt.is_some(),
        "two UTXOs for three leaves must fan out"
    );
    assert_eq!(plan.funding.len(), 3);

    let build = build_exit(&plan, &ResolvedExitState::default(), FEE_RATE).unwrap();
    assert!(build.fan_out.is_some());
    assert_eq!(build.branches.len(), 3);
}

#[test]
fn leaves_under_one_root_build_from_the_quote_amounts_per_branch() {
    let root = node("root", None, anchor_tx(1), None);
    let leaf_a = node("leafA", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    let mut leaf_b = node("leafB", Some("root"), anchor_tx(4), Some(refund_tx(5)));
    leaf_b.vout = 1;
    let leaf_ids = [leaf_a.id.clone(), leaf_b.id.clone()];
    let nodes = to_node_map(vec![root, leaf_a, leaf_b]);
    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    let quote = quote_unilateral_exit(
        &nodes,
        &leaf_ids,
        UnilateralExitLeafFilter::All,
        272,
        change_len,
        dust,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &ExitChainState::default(),
    )
    .unwrap();
    let inputs: Vec<CpfpInput> = quote
        .per_branch_funding
        .iter()
        .zip(0u32..)
        .map(|((_, sats), vout)| {
            let mut input = funding(*sats);
            input.outpoint.vout = vout;
            input
        })
        .collect();
    let plan = plan_unilateral_exit(
        nodes,
        &leaf_ids,
        UnilateralExitLeafFilter::All,
        inputs,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &ExitChainState::default(),
    )
    .unwrap();
    let build = build_unilateral_exit(&plan, &ExitChainState::default(), FEE_RATE).unwrap();

    assert!(build.fan_out.is_none());
    // The builder builds the root's child in the first branch only.
    let children: Vec<usize> = build
        .branches
        .iter()
        .map(|branch| branch.txs.iter().filter(|tx| tx.to_sign.is_some()).count())
        .collect();
    assert_eq!(children, [3, 2]);
    assert_eq!(quote.cpfp_fee_sat, build.cpfp_fee_sat);
}

#[test]
fn quote_matches_the_build_for_a_node_only_the_operators_report_on_chain() {
    let mut root = node("root", None, anchor_tx(1), None);
    root.status = TreeNodeStatus::OnChain;
    let leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    let leaf_id = leaf.id.clone();
    let nodes = to_node_map(vec![root, leaf]);
    // The scan did not find the root in a block.
    let on_chain = ExitChainState::default();
    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    let quote = quote_unilateral_exit(
        &nodes,
        std::slice::from_ref(&leaf_id),
        UnilateralExitLeafFilter::All,
        272,
        change_len,
        dust,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let plan = plan_unilateral_exit(
        nodes,
        std::slice::from_ref(&leaf_id),
        UnilateralExitLeafFilter::All,
        vec![funding(quote.single_utxo_funding_sat)],
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let build = build_unilateral_exit(&plan, &on_chain, FEE_RATE).unwrap();

    assert!(build.branches[0].txs.iter().all(|tx| tx.to_sign.is_some()));
    assert_eq!(quote.cpfp_fee_sat, build.cpfp_fee_sat);
}

/// The fee of a sweep of the refund outputs and change inputs in `build`, as
/// `create_refund_sweep_transaction` computes it.
fn sweep_fee(build: &UnilateralExitBuild, destination_script_len: usize) -> u64 {
    let refunds = p2tr_key_path_input_weight() * build.refund_outputs.len() as u64;
    let change: u64 = build
        .cpfp_change_inputs
        .iter()
        .map(|input| input.signed_input_weight)
        .sum();
    compute_sweep_fee(
        refunds + Weight::from_wu(change),
        destination_script_len,
        FEE_RATE,
    )
}

#[test]
fn quote_and_plan_match_the_build_of_a_direct_refund() {
    let root = node("root", None, anchor_tx(1), None);
    let mut leaf = node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    // The output of each direct transaction holds its input less 955 sats.
    let direct_refund = tx_paying(98_090, 5);
    leaf.direct_tx = Some(tx_paying(99_045, 4));
    leaf.direct_refund_tx = Some(direct_refund.clone());
    let nodes = to_node_map(vec![root, leaf]);
    let leaf_id = id("leaf");
    let on_chain = ExitChainState {
        nodes: vec![
            ConfirmedExitNode {
                node_id: leaf_id.clone(),
                confirmed_by: ExitNodeConfirmation::Direct,
                block_height: None,
            },
            ConfirmedExitNode {
                node_id: id("root"),
                confirmed_by: ExitNodeConfirmation::Cpfp,
                block_height: None,
            },
        ],
        ..Default::default()
    };
    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    let quote = quote_unilateral_exit(
        &nodes,
        std::slice::from_ref(&leaf_id),
        UnilateralExitLeafFilter::All,
        272,
        change_len,
        dust,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let plan = plan_unilateral_exit(
        nodes,
        std::slice::from_ref(&leaf_id),
        UnilateralExitLeafFilter::All,
        Vec::new(),
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let build = build_unilateral_exit(&plan, &on_chain, FEE_RATE).unwrap();

    let txs = &build.branches[0].txs;
    assert_eq!(txs.last().unwrap().txid, direct_refund.compute_txid());
    assert!(txs.iter().all(|tx| tx.to_sign.is_none()));
    assert_eq!(quote.cpfp_fee_sat, build.cpfp_fee_sat);
    assert_eq!(quote.sweep_fee_sat, sweep_fee(&build, change_len));
    assert!(quote.per_branch_funding.is_empty());
    assert!(plan.funding.is_empty());
}

#[test]
fn quote_and_plan_match_the_build_of_a_stopped_branch() {
    let root = node("root", None, anchor_tx(1), None);
    let mut stopped = node("stopped", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    // Worth more than its sibling, so it comes first.
    stopped.value = 100_001;
    let mut sibling = node("sibling", Some("root"), anchor_tx(4), Some(refund_tx(5)));
    sibling.vout = 1;
    let stopped_id = stopped.id.clone();
    let leaf_ids = [stopped_id.clone(), sibling.id.clone()];
    let nodes = to_node_map(vec![root, stopped, sibling]);
    let refund = tx_paying(100_001, 9);
    let on_chain = ExitChainState {
        nodes: vec![ConfirmedExitNode {
            node_id: id("root"),
            confirmed_by: ExitNodeConfirmation::Cpfp,
            block_height: None,
        }],
        refunds: vec![ExitRefund {
            leaf_id: stopped_id.clone(),
            state: ExitRefundState::OnChain {
                tx: refund.clone(),
                vout: 0,
                value: 100_001,
                block_height: None,
            },
        }],
        stopped_leaves: vec![stopped_id],
        ..Default::default()
    };
    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();

    let quote = quote_unilateral_exit(
        &nodes,
        &leaf_ids,
        UnilateralExitLeafFilter::All,
        272,
        change_len,
        dust,
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let plan = plan_unilateral_exit(
        nodes,
        &leaf_ids,
        UnilateralExitLeafFilter::All,
        vec![funding(quote.single_utxo_funding_sat)],
        CpfpFundingStrategy::PerBranch,
        FEE_RATE,
        change_len,
        &on_chain,
    )
    .unwrap();
    let build = build_unilateral_exit(&plan, &on_chain, FEE_RATE).unwrap();

    let stopped_txs = &build.branches[0].txs;
    assert_eq!(stopped_txs.len(), 1);
    assert_eq!(stopped_txs[0].txid, refund.compute_txid());
    assert!(stopped_txs[0].to_sign.is_none());
    assert!(plan.selected_leaves[0].funding.is_empty());

    let sibling_txs = &build.branches[1].txs;
    assert_eq!(sibling_txs.len(), 3, "root, node, refund");
    assert!(sibling_txs[0].to_sign.is_none());
    assert!(sibling_txs[1..].iter().all(|tx| tx.to_sign.is_some()));
    assert_eq!(quote.cpfp_fee_sat, build.cpfp_fee_sat);
    assert_eq!(quote.sweep_fee_sat, sweep_fee(&build, change_len));
    let funded: Vec<&TreeNodeId> = quote.per_branch_funding.iter().map(|(id, _)| id).collect();
    assert_eq!(funded, [&leaf_ids[1]]);
}

#[test]
fn quote_and_build_report_the_fees_of_direct_transactions() {
    let leaf = || node("leaf", Some("root"), anchor_tx(2), Some(refund_tx(3)));
    let confirmed = |node_id: &str, confirmed_by: ExitNodeConfirmation| ConfirmedExitNode {
        node_id: id(node_id),
        confirmed_by,
        block_height: None,
    };

    let nothing_on_chain = (leaf(), ExitChainState::default());

    let direct_refund_on_chain = (
        leaf(),
        ExitChainState {
            nodes: vec![
                confirmed("leaf", ExitNodeConfirmation::Cpfp),
                confirmed("root", ExitNodeConfirmation::Cpfp),
            ],
            refunds: vec![ExitRefund {
                leaf_id: id("leaf"),
                state: ExitRefundState::OnChain {
                    tx: tx_paying(99_045, 4),
                    vout: 0,
                    value: 99_045,
                    block_height: None,
                },
            }],
            ..Default::default()
        },
    );

    let mut went_direct = leaf();
    went_direct.direct_tx = Some(tx_paying(99_045, 4));
    went_direct.direct_refund_tx = Some(tx_paying(98_090, 5));
    let direct_tx_on_chain = (
        went_direct,
        ExitChainState {
            nodes: vec![
                confirmed("leaf", ExitNodeConfirmation::Direct),
                confirmed("root", ExitNodeConfirmation::Cpfp),
            ],
            ..Default::default()
        },
    );

    let change_len = funding(0).witness_utxo.script_pubkey.len();
    let dust = funding(0)
        .witness_utxo
        .script_pubkey
        .minimal_non_dust()
        .to_sat();
    for ((leaf, on_chain), refund_fee) in [
        (nothing_on_chain, 0),
        (direct_refund_on_chain, 955),
        (direct_tx_on_chain, 1_910),
    ] {
        let nodes = to_node_map(vec![node("root", None, anchor_tx(1), None), leaf]);
        let leaf_id = id("leaf");
        let quote = quote_unilateral_exit(
            &nodes,
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::All,
            272,
            change_len,
            dust,
            CpfpFundingStrategy::PerBranch,
            FEE_RATE,
            change_len,
            &on_chain,
        )
        .unwrap();
        let funding_inputs = if quote.per_branch_funding.is_empty() {
            Vec::new()
        } else {
            vec![funding(quote.single_utxo_funding_sat)]
        };
        let plan = plan_unilateral_exit(
            nodes,
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::All,
            funding_inputs,
            CpfpFundingStrategy::PerBranch,
            FEE_RATE,
            change_len,
            &on_chain,
        )
        .unwrap();
        let build = build_unilateral_exit(&plan, &on_chain, FEE_RATE).unwrap();

        assert_eq!(quote.refund_fee_sat, refund_fee);
        assert_eq!(build.refund_fee_sat, refund_fee);
        let swept: u64 = build.refund_outputs.iter().map(|output| output.value).sum();
        assert_eq!(build.recoverable_value_sat - build.refund_fee_sat, swept);
    }
}
