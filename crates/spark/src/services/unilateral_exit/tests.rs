use super::*;
use bitcoin::{
    Address, CompressedPublicKey, ScriptBuf, Txid,
    hashes::Hash,
    key::Secp256k1,
    secp256k1::{PublicKey, SecretKey},
};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn create_test_transaction_with_anchor() -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: Vec::new(),
        output: vec![TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
        }],
    }
}

#[test_all]
fn test_is_ephemeral_anchor_output() {
    let valid_anchor = TxOut {
        value: Amount::from_sat(0),
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
    };
    assert!(is_ephemeral_anchor_output(&valid_anchor));

    let non_zero_value = TxOut {
        value: Amount::from_sat(1),
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
    };
    assert!(!is_ephemeral_anchor_output(&non_zero_value));

    let different_script = TxOut {
        value: Amount::from_sat(0),
        script_pubkey: ScriptBuf::from(vec![0x51]),
    };
    assert!(!is_ephemeral_anchor_output(&different_script));
}

mod exit_chain {
    use super::*;
    use crate::tree::tests::create_test_tree_node;
    use std::str::FromStr;

    const ROOT: &str = "root";
    const MID: &str = "mid";
    const LEAF: &str = "leaf";

    fn node(id: &str, parent: Option<&str>, status: TreeNodeStatus) -> TreeNode {
        let mut n = create_test_tree_node(id, 1_000);
        n.parent_node_id = parent.map(|p| TreeNodeId::from_str(p).unwrap());
        n.status = status;
        n
    }

    fn node_map(nodes: &[&TreeNode]) -> HashMap<TreeNodeId, TreeNode> {
        nodes.iter().map(|n| (n.id.clone(), (*n).clone())).collect()
    }

    fn chain_ids(chain: &[&TreeNode]) -> Vec<String> {
        chain.iter().map(|n| n.id.to_string()).collect()
    }

    #[test_all]
    fn walks_leaf_to_root() {
        let root = node(ROOT, None, TreeNodeStatus::Available);
        let mid = node(MID, Some(ROOT), TreeNodeStatus::Splitted);
        let leaf = node(LEAF, Some(MID), TreeNodeStatus::Available);
        let map = node_map(&[&root, &mid, &leaf]);

        let chain = walk_unilateral_exit_chain(&map, &leaf).unwrap();

        assert_eq!(chain_ids(&chain), vec![ROOT, MID, LEAF]);
    }

    /// The walk is structural, so an ancestor is crossed whatever its status:
    /// every node below it spends its `node_tx`, so dropping one would build a
    /// silently unbroadcastable package. `SplitLocked` is the load-bearing case
    /// (a timelock renewal leaves one permanently above the renewed leaf) and
    /// `Splitted` is the ordinary intermediate node.
    #[test_all]
    fn walks_through_any_ancestor_status() {
        for status in [
            TreeNodeStatus::SplitLocked,
            TreeNodeStatus::Splitted,
            TreeNodeStatus::TransferLocked,
            TreeNodeStatus::RenewLocked,
            TreeNodeStatus::Investigation,
            TreeNodeStatus::Lost,
            TreeNodeStatus::ParentExited,
            TreeNodeStatus::Exited,
            TreeNodeStatus::Unknown,
        ] {
            let root = node(ROOT, None, TreeNodeStatus::Available);
            let mid = node(MID, Some(ROOT), status);
            let leaf = node(LEAF, Some(MID), TreeNodeStatus::Available);
            let map = node_map(&[&root, &mid, &leaf]);

            let chain = walk_unilateral_exit_chain(&map, &leaf).unwrap();

            assert_eq!(
                chain_ids(&chain),
                vec![ROOT, MID, LEAF],
                "a {status} ancestor must not truncate the chain"
            );
        }
    }

    #[test_all]
    fn missing_parent_names_the_gap() {
        let mid = node(MID, Some(ROOT), TreeNodeStatus::Splitted);
        let leaf = node(LEAF, Some(MID), TreeNodeStatus::Available);
        let map = node_map(&[&mid, &leaf]);

        let missing = walk_unilateral_exit_chain(&map, &leaf).unwrap_err();

        assert_eq!(missing.to_string(), ROOT);
    }

    #[test_all]
    fn cycle_returns_a_node_the_map_holds() {
        let root = node(ROOT, Some(MID), TreeNodeStatus::Available);
        let mid = node(MID, Some(ROOT), TreeNodeStatus::Available);
        let leaf = node(LEAF, Some(MID), TreeNodeStatus::Available);
        let map = node_map(&[&root, &mid, &leaf]);

        let revisited = walk_unilateral_exit_chain(&map, &leaf).unwrap_err();

        // A caller tells a cycle from a gap by the returned id being stored.
        assert!(map.contains_key(&revisited));
    }
}

mod v2_planner {
    use super::*;
    use std::str::FromStr;

    fn test_script() -> bitcoin::ScriptBuf {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
        let pk = PublicKey::from_secret_key(&secp, &sk);
        Address::p2wpkh(&CompressedPublicKey(pk), bitcoin::Network::Testnet).script_pubkey()
    }

    fn cpfp_input(value: u64, vout: u32) -> CpfpInput {
        CpfpInput {
            outpoint: OutPoint {
                txid: Txid::from_byte_array([7u8; 32]),
                vout,
            },
            witness_utxo: TxOut {
                value: Amount::from_sat(value),
                script_pubkey: test_script(),
            },
            signed_input_weight: 272,
        }
    }

    /// A chain of the leaf `id` with one 400 WU parent, to be funded with
    /// `amount`.
    fn chain_of(id: &str, amount_sat: u64) -> FundingEntry {
        let parent = CpfpParent {
            txid: Txid::from_byte_array([id.as_bytes()[0]; 32]),
            weight: Weight::from_wu(400),
        };
        FundingEntry {
            leaf_id: TreeNodeId::from_str(id).unwrap(),
            chain: CpfpChain {
                parents: vec![parent],
                sweep_change: true,
            },
            amount_sat,
            weight: Weight::from_wu(400),
        }
    }

    fn values(funding: &CpfpFunding) -> Vec<u64> {
        funding
            .inputs
            .iter()
            .map(|i| i.witness_utxo.value.to_sat())
            .collect()
    }

    #[test_all]
    fn cpfp_package_fee_is_exact() {
        let (parent, input) = (Weight::from_wu(400), Weight::from_wu(272));
        assert_eq!(compute_cpfp_package_fee(parent, input, 22, 500), 502);
        assert_eq!(compute_cpfp_package_fee(parent, input, 22, 1000), 1003);
    }

    #[test_all]
    fn sweep_fee_is_exact() {
        assert_eq!(compute_sweep_fee(Weight::from_wu(230), 22, 500), 198);
    }

    // Guards the rust-bitcoin-derived weights against upstream drift.
    #[test_all]
    fn structural_weights_are_exact() {
        assert_eq!(p2tr_key_path_input_weight().to_wu(), 230);
        assert_eq!(p2wpkh_input_weight().to_wu(), 272);
        assert_eq!(anchor_input_weight().to_wu(), 165);
        assert_eq!(tx_overhead_weight().to_wu(), 42);
    }

    #[test_all]
    fn assign_inputs_matches_greedy_descending() {
        let inputs = vec![cpfp_input(10_000, 0), cpfp_input(5_000, 1)];
        let chains = vec![chain_of("a", 3_330), chain_of("b", 1_330)];
        let got = assign_inputs(&inputs, &chains, 250).expect("should fit");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].chain, chains[0].chain);
        assert_eq!(values(&got[0]), vec![10_000]);
        assert_eq!(got[1].chain, chains[1].chain);
        assert_eq!(values(&got[1]), vec![5_000]);
    }

    #[test_all]
    fn assign_inputs_returns_chain_order_when_the_first_needs_less() {
        // Chain "a" comes first but needs less; "b" needs more. The greedy pass
        // runs largest amount first (b, a).
        let inputs = vec![cpfp_input(10_000, 0), cpfp_input(5_000, 1)];
        let chains = vec![chain_of("a", 1_330), chain_of("b", 3_330)];
        let got = assign_inputs(&inputs, &chains, 250).expect("should fit");
        // Returned in chain order, which is the order the build reaches them in.
        assert_eq!(got[0].chain, chains[0].chain);
        assert_eq!(got[1].chain, chains[1].chain);
        // The costlier chain still greedily took the larger input.
        assert_eq!(values(&got[1]), vec![10_000]);
        assert_eq!(values(&got[0]), vec![5_000]);
    }

    #[test_all]
    fn assign_inputs_combines_multiple_inputs_per_chain() {
        let inputs = vec![
            cpfp_input(10_000, 0),
            cpfp_input(1_000, 1),
            cpfp_input(1_000, 2),
        ];
        let chains = vec![chain_of("a", 3_330), chain_of("b", 1_830)];
        let got = assign_inputs(&inputs, &chains, 250).expect("should fit");
        assert_eq!(got.len(), 2);
        // b (1_830) needs both small inputs; a takes the 10_000.
        assert_eq!(values(&got[0]), vec![10_000]);
        assert_eq!(values(&got[1]), vec![1_000, 1_000]);
    }

    #[test_all]
    fn assign_inputs_rejects_fewer_inputs_than_chains() {
        let chains = vec![chain_of("a", 3_330), chain_of("b", 1_330)];
        assert!(assign_inputs(&[cpfp_input(10_000, 0)], &chains, 250).is_none());
    }

    #[test_all]
    fn assign_inputs_funding_boundary_is_exact() {
        let chains = vec![chain_of("a", 3_330), chain_of("b", 1_330)];
        let exact = vec![cpfp_input(3_330, 0), cpfp_input(1_330, 1)];
        assert!(assign_inputs(&exact, &chains, 250).is_some());
        let short = vec![cpfp_input(3_330, 0), cpfp_input(1_329, 1)];
        assert!(assign_inputs(&short, &chains, 250).is_none());
    }

    #[test_all]
    fn funding_floor_counts_the_weight_of_every_input() {
        // The build gives the first CPFP child of a chain every input of the
        // chain, so its fee is based on their combined weight, and every input
        // counts at its own weight.
        let leaf = leaf_node_n("a", 1_000_000, 1);
        let leaf_id = leaf.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(leaf_id.clone(), leaf)].into_iter().collect();

        let probe = cpfp_input(0, 0);
        let change_len = probe.witness_utxo.script_pubkey.len();
        let dust = probe.witness_utxo.script_pubkey.minimal_non_dust().to_sat();
        let input_weight = probe.signed_input_weight;
        let cpfp_cost = |first_input_weight: u64, change_weight: u64| {
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&leaf_id),
                &UnilateralExitLeafCostParams {
                    initial_cpfp_input_weight: Weight::from_wu(first_input_weight),
                    single_cpfp_input_weight: Weight::from_wu(change_weight),
                    change_script_len: change_len,
                    change_dust_limit: 0,
                    destination_script_len: change_len,
                    fee_rate_sat_per_kw: 250,
                    funding_strategy: CpfpFundingStrategy::PerBranch,
                },
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .unwrap()[0]
                .cpfp_cost
        };
        let chain = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            std::slice::from_ref(&leaf_id),
            &UnilateralExitLeafCostParams {
                initial_cpfp_input_weight: Weight::from_wu(input_weight),
                single_cpfp_input_weight: Weight::from_wu(input_weight),
                change_script_len: change_len,
                change_dust_limit: 0,
                destination_script_len: change_len,
                fee_rate_sat_per_kw: 250,
                funding_strategy: CpfpFundingStrategy::PerBranch,
            },
            UnilateralExitLeafFilter::All,
            &ExitChainState::default(),
        )
        .unwrap()[0]
            .funding[0]
            .chain
            .clone();
        let funding = |inputs: Vec<CpfpInput>| CpfpFunding {
            chain: chain.clone(),
            inputs,
        };

        let four = funding((0..4).map(|vout| cpfp_input(0, vout)).collect());
        assert_eq!(
            four.required_sat(250),
            Some(cpfp_cost(4 * input_weight, input_weight) + dust)
        );
        assert_eq!(
            funding(vec![cpfp_input(0, 0)]).required_sat(250),
            Some(cpfp_cost(input_weight, input_weight) + dust)
        );
        // An input heavier than the reference kind (a Custom funding kind), and
        // the change outputs that have its script.
        let mut heavy = cpfp_input(0, 0);
        heavy.signed_input_weight = 4 * input_weight;
        assert_eq!(
            funding(vec![heavy]).required_sat(250),
            Some(cpfp_cost(4 * input_weight, 4 * input_weight) + dust)
        );
        assert_eq!(funding(Vec::new()).required_sat(250), None);
    }

    #[test_all]
    fn fan_out_emits_one_output_per_chain_and_is_deterministic() {
        let inputs = vec![cpfp_input(100_000, 0)];
        let (amounts, surplus_weights) = ([3_330, 2_330], [3_000, 2_000]);
        let (psbt, outputs) = build_fan_out(&inputs, &amounts, &surplus_weights, 250).unwrap();
        assert_eq!(psbt.unsigned_tx.output.len(), 2);
        assert_eq!(outputs.len(), 2);
        // 100_000 - 141 fee - 5_660 base is split by cost (3:2), remainder to a.
        assert_eq!(outputs[0].witness_utxo.value.to_sat(), 59_850);
        assert_eq!(outputs[1].witness_utxo.value.to_sat(), 40_009);
        let out_total: u64 = psbt
            .unsigned_tx
            .output
            .iter()
            .map(|o| o.value.to_sat())
            .sum();
        assert_eq!(out_total, 100_000 - 141);
        assert_eq!(outputs[0].outpoint.vout, 0);
        assert_eq!(outputs[1].outpoint.vout, 1);
        assert_eq!(
            psbt.unsigned_tx.input[0].sequence,
            Sequence::ENABLE_RBF_NO_LOCKTIME
        );
        let (psbt2, _) = build_fan_out(&inputs, &amounts, &surplus_weights, 250).unwrap();
        assert_eq!(
            psbt.unsigned_tx.compute_txid(),
            psbt2.unsigned_tx.compute_txid()
        );
    }

    #[test_all]
    fn fan_out_funding_boundary_is_exact() {
        // base 5_660 (two chains at cost + 330 dust) + 141 fan-out fee = 5_801.
        let (amounts, surplus_weights) = ([3_330, 2_330], [3_000, 2_000]);
        assert!(build_fan_out(&[cpfp_input(5_801, 0)], &amounts, &surplus_weights, 250).is_ok());
        assert!(build_fan_out(&[cpfp_input(5_800, 0)], &amounts, &surplus_weights, 250).is_err());
    }

    #[test_all]
    fn cpfp_child_spends_anchor_and_chains_change() {
        let parent = create_test_transaction_with_anchor();
        let funding = vec![cpfp_input(10_000, 0)];
        let child = build_cpfp_child(&parent, &funding, 1250).unwrap();
        assert_eq!(child.psbt.unsigned_tx.input.len(), 2);
        assert_eq!(child.psbt.unsigned_tx.output.len(), 1);
        assert_eq!(child.change_input.outpoint.vout, 0);
        assert_eq!(
            child.change_input.outpoint.txid,
            child.psbt.unsigned_tx.compute_txid()
        );
        assert_eq!(child.fee_sat, 872);
        assert_eq!(child.change_input.witness_utxo.value.to_sat(), 10_000 - 872);
    }

    #[test_all]
    fn cpfp_child_dust_boundary_is_exact() {
        let parent = create_test_transaction_with_anchor();
        let dust = test_script().minimal_non_dust().to_sat();
        let fee = compute_cpfp_package_fee(parent.weight(), Weight::from_wu(272), 22, 1250);
        let exact = build_cpfp_child(&parent, &[cpfp_input(fee + dust, 0)], 1250).unwrap();
        assert_eq!(exact.change_input.witness_utxo.value.to_sat(), dust);

        // One sat under the floor: the gate rejects with the exact funding the
        // input needed (fee + non-dust change), so the caller can top up precisely.
        match build_cpfp_child(&parent, &[cpfp_input(fee + dust - 1, 0)], 1250).map(|_| ()) {
            Err(ServiceError::InsufficientCpfpBudget { required_sat }) => {
                assert_eq!(required_sat, fee + dust);
            }
            other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
        }
    }

    #[test_all]
    fn cpfp_child_two_input_funding_boundary_is_exact() {
        // A branch the plan sized on one input but funded with two UTXOs pays
        // the higher two-input fee, so its real floor is fee_2 + dust, above the
        // one-input floor the plan assumed. build_cpfp_child is where that
        // shortfall surfaces, reported exactly.
        let parent = create_test_transaction_with_anchor();
        let dust = test_script().minimal_non_dust().to_sat();
        let fee_1 = compute_cpfp_package_fee(parent.weight(), Weight::from_wu(272), 22, 1250);
        let fee_2 = compute_cpfp_package_fee(parent.weight(), Weight::from_wu(544), 22, 1250);
        assert!(fee_2 > fee_1);

        let split = |total: u64| vec![cpfp_input(total / 2, 0), cpfp_input(total - total / 2, 1)];

        let ok = build_cpfp_child(&parent, &split(fee_2 + dust), 1250).unwrap();
        assert_eq!(ok.change_input.witness_utxo.value.to_sat(), dust);

        match build_cpfp_child(&parent, &split(fee_2 + dust - 1), 1250).map(|_| ()) {
            Err(ServiceError::InsufficientCpfpBudget { required_sat }) => {
                assert_eq!(required_sat, fee_2 + dust);
            }
            other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
        }
    }

    fn leaf_node(id: &str, value: u64) -> TreeNode {
        let mut n = crate::tree::tests::create_test_tree_node(id, value);
        n.node_tx = create_test_transaction_with_anchor();
        n.refund_tx = Some(refund_paying(value, 0));
        n
    }

    /// A leaf whose node and refund txs are unique to `nonce`, so independent
    /// leaves don't collide on a shared txid (which the ancestor walk would
    /// treat as an already-covered ancestor).
    fn leaf_node_n(id: &str, value: u64, nonce: u32) -> TreeNode {
        let mut n = crate::tree::tests::create_test_tree_node(id, value);
        n.node_tx = anchor_tx_n(nonce);
        n.refund_tx = Some(refund_paying(value, nonce + 1_000));
        n
    }

    fn cost_params() -> UnilateralExitLeafCostParams {
        UnilateralExitLeafCostParams {
            initial_cpfp_input_weight: Weight::from_wu(272),
            single_cpfp_input_weight: Weight::from_wu(272),
            change_script_len: 22,
            change_dust_limit: 0,
            destination_script_len: 22,
            fee_rate_sat_per_kw: 250,
            funding_strategy: CpfpFundingStrategy::PerBranch,
        }
    }

    /// An on-chain state naming the given nodes and refunds, for the cases
    /// where only which of them are there matters.
    fn on_chain_state(nodes: &[TreeNodeId], refunds: &[TreeNodeId]) -> ExitChainState {
        ExitChainState {
            nodes: nodes
                .iter()
                .map(|node_id| ConfirmedExitNode {
                    node_id: node_id.clone(),
                    confirmed_by: ExitNodeConfirmation::Cpfp,
                    block_height: None,
                })
                .collect(),
            refunds: refunds
                .iter()
                .map(|leaf_id| ExitRefund {
                    leaf_id: leaf_id.clone(),
                    state: ExitRefundState::Swept,
                })
                .collect(),
            ..Default::default()
        }
    }

    /// A root with one leaf per value below it: the nodes, the root's id and
    /// the leaves' ids.
    fn root_with_leaves(
        values: &[u64],
    ) -> (HashMap<TreeNodeId, TreeNode>, TreeNodeId, Vec<TreeNodeId>) {
        let root = leaf_node_n("root", values.iter().sum(), 1);
        let root_id = root.id.clone();
        let mut leaf_ids = Vec::new();
        let mut nodes: HashMap<TreeNodeId, TreeNode> = HashMap::new();
        for (vout, value) in (0u32..).zip(values) {
            let mut leaf = leaf_node_n(&format!("leaf-{vout}"), *value, 2 + vout);
            leaf.parent_node_id = Some(root_id.clone());
            leaf.vout = vout;
            leaf_ids.push(leaf.id.clone());
            nodes.insert(leaf.id.clone(), leaf);
        }
        nodes.insert(root_id.clone(), root);
        (nodes, root_id, leaf_ids)
    }

    /// The fee of a direct transaction, which comes out of its input.
    const DIRECT_FEE: u64 = 955;

    /// Gives `leaf` its direct tx and its direct refund.
    fn set_direct_txs(leaf: &mut TreeNode) {
        leaf.direct_tx = Some(tx_paying(leaf.value - DIRECT_FEE, 100));
        leaf.direct_refund_tx = Some(tx_paying(leaf.value - 2 * DIRECT_FEE, 101));
    }

    fn refund_on_chain(leaf_id: &TreeNodeId, value: u64) -> ExitRefund {
        ExitRefund {
            leaf_id: leaf_id.clone(),
            state: ExitRefundState::OnChain {
                tx: tx_paying(value, 9),
                vout: 0,
                value,
                block_height: None,
            },
        }
    }

    /// A settled step is not counted, rather than counted and taken off
    /// afterwards, so the first step still to be built is the one funded
    /// directly and is costed on the weight of that funding. Subtracting after
    /// leaves it costed as a chained child, which on a branch funded by several
    /// UTXOs is cheaper than the truth.
    #[test_all]
    fn a_settled_ancestor_leaves_the_next_step_funded_directly() {
        let mut root = leaf_node_n("root", 1_000_000, 1);
        root.parent_node_id = None;
        let mut leaf = leaf_node_n("leaf", 1_000_000, 2);
        leaf.parent_node_id = Some(root.id.clone());
        let leaf_id = leaf.id.clone();
        let root_id = root.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(root_id.clone(), root), (leaf_id.clone(), leaf)]
                .into_iter()
                .collect();

        // The funding child is much heavier than a chained one, so which step
        // is taken to be funded directly is visible in the price.
        let params = UnilateralExitLeafCostParams {
            initial_cpfp_input_weight: Weight::from_wu(4 * 272),
            single_cpfp_input_weight: Weight::from_wu(272),
            ..cost_params()
        };
        let cost_of = |on_chain: &ExitChainState| {
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&leaf_id),
                &params,
                UnilateralExitLeafFilter::All,
                on_chain,
            )
            .unwrap()[0]
                .cpfp_cost
        };

        let fresh = cost_of(&ExitChainState::default());
        let root_on_chain = cost_of(&on_chain_state(std::slice::from_ref(&root_id), &[]));
        assert!(
            root_on_chain < fresh,
            "a settled root costs less: {root_on_chain} vs {fresh}"
        );

        // What is left is the leaf and its refund, the leaf now being the step
        // the funding pays for directly.
        let leaf_only = {
            let mut only = nodes.clone();
            only.remove(&root_id);
            let mut leaf = only.remove(&leaf_id).unwrap();
            leaf.parent_node_id = None;
            only.insert(leaf_id.clone(), leaf);
            evaluate_unilateral_exit_leaf_costs(
                &only,
                std::slice::from_ref(&leaf_id),
                &params,
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .unwrap()[0]
                .cpfp_cost
        };
        assert_eq!(
            root_on_chain, leaf_only,
            "the step below a settled one is priced as the funded step it is"
        );
    }

    /// A leaf the chain has finished with builds nothing, so it is not asked to
    /// be funded for it. It keeps its branch: the build walks the branches to
    /// collect refunds, and dropping it would leave this leaf's out of the sweep.
    #[test_all]
    fn a_finished_leaf_needs_no_funding_but_keeps_its_branch() {
        let node = leaf_node_n("leaf", 1_000_000, 1);
        let leaf_id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(leaf_id.clone(), node)].into_iter().collect();
        // Its own node tx is on-chain too: a leaf still waiting to broadcast
        // has work left whatever its refund has done.
        let on_chain = on_chain_state(
            std::slice::from_ref(&leaf_id),
            std::slice::from_ref(&leaf_id),
        );

        let selected = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            std::slice::from_ref(&leaf_id),
            &cost_params(),
            UnilateralExitLeafFilter::All,
            &on_chain,
        )
        .unwrap();
        assert_eq!(
            selected[0].cpfp_cost, 0,
            "nothing left to build costs nothing"
        );

        let plan = plan_unilateral_exit(
            nodes,
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::ProfitableOnly,
            vec![cpfp_input(1_000, 0)],
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();
        assert_eq!(
            plan.selected_leaves.len(),
            1,
            "the leaf is kept so its refund reaches the sweep"
        );
        assert!(plan.funding.is_empty(), "and it takes no funding");
    }

    #[test_all]
    fn a_leaf_confirmed_by_its_direct_tx_needs_no_funding() {
        let (mut nodes, root_id, leaf_ids) = root_with_leaves(&[1_000_000]);
        set_direct_txs(nodes.get_mut(&leaf_ids[0]).unwrap());
        let mut on_chain = on_chain_state(&[root_id, leaf_ids[0].clone()], &[]);
        on_chain.nodes[1].confirmed_by = ExitNodeConfirmation::Direct;

        let selected = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            &leaf_ids,
            &cost_params(),
            UnilateralExitLeafFilter::All,
            &on_chain,
        )
        .unwrap();

        assert_eq!(selected[0].cpfp_cost, 0);
        assert!(selected[0].funding.is_empty());
    }

    #[test_all]
    fn a_leaf_on_a_stopped_branch_needs_no_funding() {
        let (nodes, root_id, leaf_ids) = root_with_leaves(&[1_000_000]);
        let mut on_chain = on_chain_state(&[root_id], &[]);
        on_chain.refunds = vec![refund_on_chain(&leaf_ids[0], 1_000_000)];
        on_chain.stopped_leaves.clone_from(&leaf_ids);

        let selected = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            &leaf_ids,
            &cost_params(),
            UnilateralExitLeafFilter::All,
            &on_chain,
        )
        .unwrap();

        assert_eq!(selected[0].cpfp_cost, 0);
        assert!(selected[0].funding.is_empty());
    }

    #[test_all]
    fn a_leaf_is_kept_when_its_refund_holds_more_than_its_exit_costs() {
        #[derive(Clone, Copy)]
        enum Refund {
            /// In a block, its fee paid out of the leaf.
            InABlock,
            /// The direct refund, still to be broadcast.
            Direct,
            /// Still to be broadcast with a CPFP child. It holds less than the
            /// value the operators report for the leaf.
            WithChild,
        }
        // The second leaf's refund holds `refund`, which is less than the
        // leaf's value.
        let evaluate = |refund: u64, kind: Refund, filter| {
            let value = refund
                + match kind {
                    Refund::InABlock => DIRECT_FEE,
                    Refund::Direct => 2 * DIRECT_FEE,
                    Refund::WithChild => 1_000,
                };
            let (mut nodes, root_id, leaf_ids) = root_with_leaves(&[1_000_000, value]);
            let mut on_chain =
                on_chain_state(&[root_id, leaf_ids[0].clone(), leaf_ids[1].clone()], &[]);
            on_chain.refunds = vec![refund_on_chain(&leaf_ids[0], 1_000_000)];
            let leaf = nodes.get_mut(&leaf_ids[1]).unwrap();
            match kind {
                Refund::InABlock => {
                    on_chain.refunds.push(refund_on_chain(&leaf_ids[1], refund));
                }
                Refund::Direct => {
                    set_direct_txs(leaf);
                    on_chain.nodes[2].confirmed_by = ExitNodeConfirmation::Direct;
                }
                Refund::WithChild => leaf.refund_tx = Some(refund_paying(refund, 50)),
            }
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                &leaf_ids,
                &cost_params(),
                filter,
                &on_chain,
            )
            .unwrap()
        };

        for kind in [Refund::InABlock, Refund::Direct, Refund::WithChild] {
            let cost = evaluate(1_000, kind, UnilateralExitLeafFilter::All)[1].estimated_cost;
            let at = evaluate(cost, kind, UnilateralExitLeafFilter::ProfitableOnly);
            assert_eq!(at.len(), 1, "a refund worth its exit's cost is left out");
            let above = evaluate(cost + 1, kind, UnilateralExitLeafFilter::ProfitableOnly);
            assert_eq!(above.len(), 2);
        }
    }

    #[test_all]
    fn the_sweep_fee_is_based_on_the_sweeps_inputs() {
        let (nodes, root_id, leaf_ids) = root_with_leaves(&[1_000_000, 500_000]);
        let mut on_chain = on_chain_state(&[root_id, leaf_ids[1].clone()], &[]);
        on_chain.refunds = vec![refund_on_chain(&leaf_ids[1], 500_000)];

        let quote = quote_unilateral_exit(
            &nodes,
            &leaf_ids,
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();

        // Two refunds, and the change of the child built for the first.
        let inputs = p2tr_key_path_input_weight() * 2 + Weight::from_wu(272);
        assert_eq!(quote.selected_leaves.len(), 2);
        assert_eq!(quote.sweep_fee_sat, compute_sweep_fee(inputs, 22, 250));
    }

    #[test_all]
    fn a_refund_in_a_block_is_charged_for_no_change_input() {
        // The leaf holds more than the fee of a sweep of its refund alone (990)
        // and less than the fee of a sweep with a change input as well (1,670).
        let (nodes, root_id, leaf_ids) = root_with_leaves(&[1_500]);
        let mut on_chain = on_chain_state(&[root_id, leaf_ids[0].clone()], &[]);
        on_chain.refunds = vec![refund_on_chain(&leaf_ids[0], 1_500)];

        let quote = quote_unilateral_exit(
            &nodes,
            &leaf_ids,
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            2_500,
            22,
            &on_chain,
        )
        .unwrap();

        assert_eq!(quote.selected_leaves.len(), 1);
        assert_eq!(quote.sweep_fee_sat, 990);
    }

    #[test_all]
    fn a_quote_reports_the_fees_of_direct_transactions() {
        let quote_of = |node: TreeNode, on_chain: &ExitChainState| {
            let leaf_id = node.id.clone();
            let nodes: HashMap<TreeNodeId, TreeNode> =
                [(leaf_id.clone(), node)].into_iter().collect();
            quote_unilateral_exit(
                &nodes,
                &[leaf_id],
                UnilateralExitLeafFilter::All,
                272,
                22,
                DUST,
                CpfpFundingStrategy::PerBranch,
                250,
                22,
                on_chain,
            )
            .unwrap()
        };

        let nothing_on_chain =
            quote_of(leaf_node_n("leaf", 100_000, 1), &ExitChainState::default());
        assert_eq!(nothing_on_chain.refund_fee_sat, 0);

        let node = leaf_node_n("leaf", 100_000, 1);
        let mut on_chain = on_chain_state(std::slice::from_ref(&node.id), &[]);
        on_chain.refunds = vec![ExitRefund {
            leaf_id: node.id.clone(),
            state: ExitRefundState::OnChain {
                tx: tx_paying(99_045, 2),
                vout: 0,
                value: 99_045,
                block_height: None,
            },
        }];
        let direct_refund_on_chain = quote_of(node, &on_chain);
        assert_eq!(direct_refund_on_chain.refund_fee_sat, 955);
        assert_eq!(direct_refund_on_chain.cpfp_fee_sat, 0);
        assert!(direct_refund_on_chain.per_branch_funding.is_empty());

        let mut node = leaf_node_n("leaf", 100_000, 1);
        node.direct_tx = Some(tx_paying(99_045, 2));
        node.direct_refund_tx = Some(tx_paying(98_090, 3));
        let mut on_chain = on_chain_state(std::slice::from_ref(&node.id), &[]);
        on_chain.nodes[0].confirmed_by = ExitNodeConfirmation::Direct;
        let direct_tx_on_chain = quote_of(node, &on_chain);
        assert_eq!(direct_tx_on_chain.refund_fee_sat, 1_910);
        assert_eq!(direct_tx_on_chain.cpfp_fee_sat, 0);
        assert!(direct_tx_on_chain.per_branch_funding.is_empty());
    }

    #[test_all]
    fn the_total_fee_of_a_quote_includes_the_refund_fee() {
        let ordinary = leaf_node_n("ordinary", 100_000, 1);
        let refunded = leaf_node_n("refunded", 100_000, 3);
        let on_chain = ExitChainState {
            nodes: vec![ConfirmedExitNode {
                node_id: refunded.id.clone(),
                confirmed_by: ExitNodeConfirmation::Cpfp,
                block_height: None,
            }],
            refunds: vec![ExitRefund {
                leaf_id: refunded.id.clone(),
                state: ExitRefundState::OnChain {
                    tx: tx_paying(99_045, 5),
                    vout: 0,
                    value: 99_045,
                    block_height: None,
                },
            }],
            ..Default::default()
        };
        let ids = [ordinary.id.clone(), refunded.id.clone()];
        let nodes: HashMap<TreeNodeId, TreeNode> = [ordinary, refunded]
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect();

        let quote = quote_unilateral_exit(
            &nodes,
            &ids,
            UnilateralExitLeafFilter::All,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();

        assert_eq!(quote.refund_fee_sat, 955);
        assert!(quote.cpfp_fee_sat > 0);
        assert_eq!(
            quote.total_fee_sat,
            quote.cpfp_fee_sat + quote.fanout_fee_sat + 955 + quote.sweep_fee_sat
        );
    }

    #[test_all]
    fn select_auto_keeps_profitable_drops_unprofitable() {
        let node = leaf_node("leaf", 1_000_000);
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

        let sel = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            std::slice::from_ref(&id),
            &cost_params(),
            UnilateralExitLeafFilter::ProfitableOnly,
            &ExitChainState::default(),
        )
        .unwrap();
        assert_eq!(sel.len(), 1);

        let small = leaf_node("leaf", 10);
        let sid = small.id.clone();
        let small_nodes: HashMap<TreeNodeId, TreeNode> =
            [(sid.clone(), small)].into_iter().collect();
        let sel = evaluate_unilateral_exit_leaf_costs(
            &small_nodes,
            &[sid],
            &cost_params(),
            UnilateralExitLeafFilter::ProfitableOnly,
            &ExitChainState::default(),
        )
        .unwrap();
        assert!(sel.is_empty());
    }

    /// Selection never consults the status. Gating on the operators' label used
    /// to strand a `TransferLocked` or `Lost` leaf whose pre-signed refund was
    /// still perfectly broadcastable, and an already-`Exited` one has to stay
    /// selectable too so re-running an exit part-way out picks it back up.
    #[test_all]
    fn selects_leaf_in_any_status() {
        for status in [
            TreeNodeStatus::Available,
            TreeNodeStatus::TransferLocked,
            TreeNodeStatus::SplitLocked,
            TreeNodeStatus::Splitted,
            TreeNodeStatus::RenewLocked,
            TreeNodeStatus::Investigation,
            TreeNodeStatus::Lost,
            TreeNodeStatus::OnChain,
            TreeNodeStatus::Exited,
            TreeNodeStatus::Aggregated,
            TreeNodeStatus::Reimbursed,
            TreeNodeStatus::ParentExited,
            TreeNodeStatus::Unknown,
        ] {
            let mut node = leaf_node("leaf", 1_000_000);
            node.status = status;
            let id = node.id.clone();
            let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

            let sel = evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&id),
                &cost_params(),
                UnilateralExitLeafFilter::ProfitableOnly,
                &ExitChainState::default(),
            )
            .unwrap();
            assert_eq!(sel.len(), 1, "a {status} leaf must stay exitable");
        }
    }

    #[test_all]
    fn profitability_boundary_is_strict() {
        let probe = leaf_node("leaf", 1_000_000);
        let pid = probe.id.clone();
        let probe_nodes: HashMap<TreeNodeId, TreeNode> =
            [(pid.clone(), probe)].into_iter().collect();
        let cost = evaluate_unilateral_exit_leaf_costs(
            &probe_nodes,
            &[pid],
            &cost_params(),
            UnilateralExitLeafFilter::All,
            &ExitChainState::default(),
        )
        .unwrap()[0]
            .estimated_cost;
        assert_eq!(cost, 526);

        let at = leaf_node("leaf", cost);
        let at_id = at.id.clone();
        let at_nodes: HashMap<TreeNodeId, TreeNode> = [(at_id.clone(), at)].into_iter().collect();
        assert!(
            evaluate_unilateral_exit_leaf_costs(
                &at_nodes,
                &[at_id],
                &cost_params(),
                UnilateralExitLeafFilter::ProfitableOnly,
                &ExitChainState::default(),
            )
            .unwrap()
            .is_empty(),
            "a leaf worth exactly its exit cost must be dropped under Auto"
        );

        let above = leaf_node("leaf", cost + 1);
        let above_id = above.id.clone();
        let above_nodes: HashMap<TreeNodeId, TreeNode> =
            [(above_id.clone(), above)].into_iter().collect();
        let sel = evaluate_unilateral_exit_leaf_costs(
            &above_nodes,
            &[above_id],
            &cost_params(),
            UnilateralExitLeafFilter::ProfitableOnly,
            &ExitChainState::default(),
        )
        .unwrap();
        assert_eq!(
            sel.len(),
            1,
            "a leaf worth exit cost + 1 must be kept under Auto"
        );
        assert_eq!(sel[0].estimated_cost, cost);
    }

    #[test_all]
    fn evaluate_all_keeps_unprofitable() {
        let small = leaf_node("leaf", 10);
        let sid = small.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(sid.clone(), small)].into_iter().collect();
        let sel = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            &[sid],
            &cost_params(),
            UnilateralExitLeafFilter::All,
            &ExitChainState::default(),
        )
        .unwrap();
        assert_eq!(sel.len(), 1);
    }

    #[test_all]
    fn evaluate_unexitable_errors_under_all_but_skips_under_profitable_only() {
        let mut node = leaf_node("leaf", 1_000_000);
        node.refund_tx = None;
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

        assert!(
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&id),
                &cost_params(),
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .is_err()
        );
        let sel = evaluate_unilateral_exit_leaf_costs(
            &nodes,
            &[id],
            &cost_params(),
            UnilateralExitLeafFilter::ProfitableOnly,
            &ExitChainState::default(),
        )
        .unwrap();
        assert!(sel.is_empty());
    }

    #[test_all]
    fn evaluate_takes_only_unilaterally_exitable_statuses() {
        for status in [
            TreeNodeStatus::WatchtowerExited,
            TreeNodeStatus::WatchtowerExitRecovered,
        ] {
            let mut node = leaf_node("leaf", 1_000_000);
            node.status = status;
            let id = node.id.clone();
            let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

            assert!(
                evaluate_unilateral_exit_leaf_costs(
                    &nodes,
                    std::slice::from_ref(&id),
                    &cost_params(),
                    UnilateralExitLeafFilter::All,
                    &ExitChainState::default(),
                )
                .is_err()
            );
            let sel = evaluate_unilateral_exit_leaf_costs(
                &nodes,
                &[id],
                &cost_params(),
                UnilateralExitLeafFilter::ProfitableOnly,
                &ExitChainState::default(),
            )
            .unwrap();
            assert!(sel.is_empty());
        }
    }

    fn without_anchor(tx: &Transaction) -> Transaction {
        let mut tx = tx.clone();
        tx.output.retain(|out| !is_ephemeral_anchor_output(out));
        tx
    }

    /// A leaf whose nodes are on-chain and whose refund pays its own fee has
    /// nothing left for the funding: it is planned and quoted without any.
    #[test_all]
    fn a_leaf_left_with_an_anchorless_refund_needs_no_funding() {
        let mut node = leaf_node_n("leaf", 1_000_000, 1);
        let refund = without_anchor(node.refund_tx.as_ref().unwrap());
        node.refund_tx = Some(refund.clone());
        let leaf_id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(leaf_id.clone(), node)].into_iter().collect();
        let on_chain = on_chain_state(std::slice::from_ref(&leaf_id), &[]);

        let quote = quote_unilateral_exit(
            &nodes,
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::All,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();
        assert!(quote.per_branch_funding.is_empty());
        assert_eq!(quote.single_utxo_funding_sat, 0);
        assert_eq!(
            quote.refund_fee_sat,
            anchorless_refund_package_fee(&refund, 250),
            "the leaf still pays its refund's fee"
        );

        let plan = plan_unilateral_exit(
            nodes,
            std::slice::from_ref(&leaf_id),
            UnilateralExitLeafFilter::All,
            Vec::new(),
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();
        assert_eq!(plan.selected_leaves.len(), 1);
        assert!(plan.funding.is_empty());
    }

    #[test_all]
    fn an_anchorless_refund_costs_the_leaf_not_the_funding() {
        let anchored = leaf_node("leaf", 1_000_000);
        let mut anchorless = anchored.clone();
        let refund = without_anchor(anchored.refund_tx.as_ref().unwrap());
        anchorless.refund_tx = Some(refund.clone());
        let id = anchored.id.clone();
        let cost_of = |node: TreeNode| {
            let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&id),
                &cost_params(),
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .unwrap()
            .remove(0)
        };
        let with_anchor = cost_of(anchored.clone());
        let without = cost_of(anchorless);

        let refund_cpfp = compute_cpfp_package_fee(
            anchored.refund_tx.as_ref().unwrap().weight(),
            Weight::from_wu(272),
            22,
            250,
        );
        assert_eq!(without.cpfp_cost, with_anchor.cpfp_cost - refund_cpfp);
        assert_eq!(with_anchor.refund_fee, 0);
        assert_eq!(
            without.refund_fee,
            anchorless_refund_package_fee(&refund, 250)
        );
        // The sweep still takes back what the funding of the node's child
        // has left.
        assert_eq!(without.funding.len(), 1);
        assert_eq!(
            without.estimated_cost - without.cpfp_cost,
            with_anchor.estimated_cost - with_anchor.cpfp_cost
        );
    }

    #[test_all]
    fn a_leaf_that_cannot_pay_its_anchorless_refund_is_unexitable() {
        let mut node = leaf_node("leaf", 400);
        node.refund_tx = Some(without_anchor(node.refund_tx.as_ref().unwrap()));
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();
        assert!(
            evaluate_unilateral_exit_leaf_costs(
                &nodes,
                std::slice::from_ref(&id),
                &cost_params(),
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .is_err()
        );
    }

    const DUST: u64 = 330;

    #[test_all]
    fn quote_reports_the_leaves_it_leaves_out() {
        let worth_it = leaf_node_n("worth-it", 1_000_000, 1);
        let too_small = leaf_node_n("too-small", 400, 2);
        let mut no_refund = leaf_node_n("no-refund", 1_000_000, 3);
        no_refund.refund_tx = None;
        let ids = [
            worth_it.id.clone(),
            too_small.id.clone(),
            no_refund.id.clone(),
        ];
        let nodes: HashMap<TreeNodeId, TreeNode> = [worth_it, too_small, no_refund]
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect();

        let quote = quote_unilateral_exit(
            &nodes,
            &ids,
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();

        assert_eq!(quote.selected_leaves.len(), 1);
        assert_eq!(quote.selected_leaves[0].id, ids[0]);
        let skipped: Vec<(TreeNodeId, u64, UnilateralExitSkipReason)> = quote
            .skipped_leaves
            .into_iter()
            .map(|leaf| (leaf.id, leaf.value, leaf.reason))
            .collect();
        assert_eq!(
            skipped,
            vec![
                (ids[1].clone(), 400, UnilateralExitSkipReason::Unprofitable),
                (
                    ids[2].clone(),
                    1_000_000,
                    UnilateralExitSkipReason::Unexitable("no refund transaction".to_string())
                ),
            ]
        );
    }

    #[test_all]
    fn quote_single_leaf_has_no_fanout_fee() {
        let node = leaf_node("leaf", 1_000_000);
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

        let quote = quote_unilateral_exit(
            &nodes,
            &[id],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        assert_eq!(quote.selected_leaves.len(), 1);
        let est = quote.selected_leaves[0].estimated_cost;
        assert_eq!(est, 526);

        assert_eq!(quote.fanout_fee_sat, 0);
        assert_eq!(quote.per_branch_funding.len(), 1);
        assert_eq!(quote.per_branch_funding[0].1, est + DUST);
        assert_eq!(quote.single_utxo_funding_sat, est + DUST);
        assert_eq!(quote.total_fee_sat, est);
        assert_eq!(quote.cpfp_fee_sat, quote.selected_leaves[0].cpfp_cost);
        assert_eq!(quote.sweep_fee_sat, est - quote.cpfp_fee_sat);
    }

    #[test_all]
    fn quote_two_leaves_adds_fanout_fee() {
        let a = leaf_node_n("a", 1_000_000, 1);
        let b = leaf_node_n("b", 1_000_000, 3);
        let (ida, idb) = (a.id.clone(), b.id.clone());
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(ida.clone(), a), (idb.clone(), b)].into_iter().collect();

        let quote = quote_unilateral_exit(
            &nodes,
            &[ida, idb],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();

        // a is the first selected, so it carries the initial CPFP input and a
        // full sweep input (526); b's sweep cost is only the incremental input
        // (485). The fan-out fee (141) is charged once over both branches.
        let est: Vec<u64> = quote
            .selected_leaves
            .iter()
            .map(|l| l.estimated_cost)
            .collect();
        assert_eq!(est, vec![526, 485]);
        assert_eq!(quote.fanout_fee_sat, 141);
        let funding: Vec<u64> = quote.per_branch_funding.iter().map(|(_, s)| *s).collect();
        assert_eq!(funding, vec![526 + DUST, 485 + DUST]);
        assert_eq!(quote.total_fee_sat, 526 + 485 + 141);
        assert_eq!(
            quote.single_utxo_funding_sat,
            (526 + DUST) + (485 + DUST) + 141
        );

        // The per-leaf sweep shares are marginal, so they telescope to the fee
        // of the single sweep that spends both leaves' inputs.
        let per_leaf_input_weight = p2tr_key_path_input_weight() + Weight::from_wu(272);
        assert_eq!(
            quote.sweep_fee_sat,
            compute_sweep_fee(per_leaf_input_weight * 2, 22, 250)
        );
        assert_eq!(
            quote.cpfp_fee_sat + quote.fanout_fee_sat + quote.sweep_fee_sat,
            quote.total_fee_sat
        );
    }

    #[test_all]
    fn plan_multi_leaf_funded_at_quote_amounts_needs_no_fan_out() {
        let a = leaf_node_n("a", 1_000_000, 1);
        let b = leaf_node_n("b", 1_000_000, 3);
        let (ida, idb) = (a.id.clone(), b.id.clone());
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(ida.clone(), a), (idb.clone(), b)].into_iter().collect();

        // Quote against the real script dust that plan_unilateral_exit derives
        // from the funding UTXO, so quote and plan size the branches identically.
        let dust = test_script().minimal_non_dust().to_sat();
        let quote = quote_unilateral_exit(
            &nodes,
            &[ida.clone(), idb.clone()],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        let funding: Vec<u64> = quote.per_branch_funding.iter().map(|(_, s)| *s).collect();
        assert_eq!(funding, vec![820, 779]);

        let fund_at = |a_sat: u64, b_sat: u64| {
            plan_unilateral_exit(
                nodes.clone(),
                &[ida.clone(), idb.clone()],
                UnilateralExitLeafFilter::ProfitableOnly,
                vec![cpfp_input(a_sat, 0), cpfp_input(b_sat, 1)],
                CpfpFundingStrategy::PerBranch,
                250,
                22,
                &ExitChainState::default(),
            )
        };

        // Funded at exactly the quote: a clean one-UTXO-per-branch plan, no fan-out.
        let plan = fund_at(820, 779).unwrap();
        assert!(plan.fan_out_psbt.is_none());
        assert_eq!(plan.funding.len(), 2);
        assert!(plan.funding.iter().all(|f| f.inputs.len() == 1));

        // One sat short on either branch and the exit can no longer be funded.
        assert!(fund_at(819, 779).is_err());
        assert!(fund_at(820, 778).is_err());
    }

    #[test_all]
    fn plan_leaves_under_one_root_funded_at_quote_amounts_needs_no_fan_out() {
        let (nodes, _, leaf_ids) = root_with_leaves(&[1_000_000, 1_000_000]);
        let dust = test_script().minimal_non_dust().to_sat();
        let quote = quote_unilateral_exit(
            &nodes,
            &leaf_ids,
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        // The first amount includes the fee of the root's child.
        let funding: Vec<u64> = quote.per_branch_funding.iter().map(|(_, s)| *s).collect();
        assert_eq!(funding, vec![995, 779]);

        let fund_at = |a_sat: u64, b_sat: u64| {
            plan_unilateral_exit(
                nodes.clone(),
                &leaf_ids,
                UnilateralExitLeafFilter::ProfitableOnly,
                vec![cpfp_input(a_sat, 0), cpfp_input(b_sat, 1)],
                CpfpFundingStrategy::PerBranch,
                250,
                22,
                &ExitChainState::default(),
            )
        };

        let plan = fund_at(995, 779).unwrap();
        assert!(plan.fan_out_psbt.is_none());
        assert!(plan.funding.iter().all(|f| f.inputs.len() == 1));

        assert!(fund_at(994, 779).is_err());
        assert!(fund_at(995, 778).is_err());
    }

    #[test_all]
    fn plan_single_utxo_funding_amount_fans_out() {
        let a = leaf_node_n("a", 1_000_000, 1);
        let b = leaf_node_n("b", 1_000_000, 3);
        let (ida, idb) = (a.id.clone(), b.id.clone());
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(ida.clone(), a), (idb.clone(), b)].into_iter().collect();

        let dust = test_script().minimal_non_dust().to_sat();
        let quote = quote_unilateral_exit(
            &nodes,
            &[ida.clone(), idb.clone()],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        // Two per-branch amounts (820 + 779) plus one fan-out fee (141).
        assert_eq!(quote.single_utxo_funding_sat, 1_740);

        let fund_one = |sat: u64| {
            plan_unilateral_exit(
                nodes.clone(),
                &[ida.clone(), idb.clone()],
                UnilateralExitLeafFilter::ProfitableOnly,
                vec![cpfp_input(sat, 0)],
                CpfpFundingStrategy::PerBranch,
                250,
                22,
                &ExitChainState::default(),
            )
        };

        // One UTXO can't fund two branches directly, so the plan fans out. At the
        // exact quote there is no surplus, so each branch output is its quoted amount.
        let plan = fund_one(quote.single_utxo_funding_sat).unwrap();
        assert!(plan.fan_out_psbt.is_some());
        let branch_outputs: Vec<u64> = plan
            .funding
            .iter()
            .map(|f| f.inputs[0].witness_utxo.value.to_sat())
            .collect();
        assert_eq!(branch_outputs, vec![820, 779]);

        // One sat under the quoted single-UTXO amount and the fan-out can't be funded.
        assert!(fund_one(quote.single_utxo_funding_sat - 1).is_err());
    }

    #[test_all]
    fn plan_single_leaf_funding_boundary_is_exact() {
        let a = leaf_node_n("a", 1_000_000, 1);
        let id = a.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), a)].into_iter().collect();

        let dust = test_script().minimal_non_dust().to_sat();
        let quote = quote_unilateral_exit(
            &nodes,
            std::slice::from_ref(&id),
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        // One branch, no fan-out fee: the single-UTXO recommendation is the
        // branch's own, and reserves sweep-fee headroom over the hard floor.
        let recommended = quote.per_branch_funding[0].1;
        assert_eq!(quote.single_utxo_funding_sat, recommended);

        let fund = |sat: u64| {
            plan_unilateral_exit(
                nodes.clone(),
                std::slice::from_ref(&id),
                UnilateralExitLeafFilter::ProfitableOnly,
                vec![cpfp_input(sat, 0)],
                CpfpFundingStrategy::PerBranch,
                250,
                22,
                &ExitChainState::default(),
            )
        };

        // The plan's hard floor is build_cpfp_child's basis (CPFP fees + dust),
        // below the recommendation by the sweep fee the funding UTXO need not
        // cover (the sweep is paid from the swept value).
        let floor = match fund(0) {
            Err(ServiceError::InsufficientCpfpBudget { required_sat }) => required_sat,
            other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
        };
        assert!(
            floor < recommended,
            "floor {floor} not below recommendation {recommended}"
        );

        // Exactly the floor plans; one sat short rejects up front with that floor.
        let plan = fund(floor).unwrap();
        assert!(plan.fan_out_psbt.is_none());
        assert_eq!(plan.funding.len(), 1);
        match fund(floor - 1) {
            Err(ServiceError::InsufficientCpfpBudget { required_sat }) => {
                assert_eq!(required_sat, floor);
            }
            other => panic!("expected InsufficientCpfpBudget, got {other:?}"),
        }
    }

    #[test_all]
    fn plan_falls_back_to_fan_out_when_a_branch_input_is_too_heavy() {
        // assign_inputs matches by amount and would give each of two chains one
        // UTXO. One UTXO is far heavier than the reference inputs[0]
        // (a Custom funding kind), so its own first-child fee exceeds its value:
        // assign_inputs rejects the split and the plan fans out, rather than
        // passing a plan build_cpfp_child would then fail.
        let a = leaf_node_n("a", 1_000_000, 1);
        let b = leaf_node_n("b", 1_000_000, 3);
        let (ida, idb) = (a.id.clone(), b.id.clone());
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(ida.clone(), a), (idb.clone(), b)].into_iter().collect();

        let dust = test_script().minimal_non_dust().to_sat();
        let quote = quote_unilateral_exit(
            &nodes,
            &[ida.clone(), idb.clone()],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        // b's per-branch funding covers only a light (272 wu) first child.
        let b_required = quote.per_branch_funding[1].1;

        // inputs[0] is the light reference the params size on; a large light
        // input goes to branch a (also covering the fan-out surplus), and a heavy
        // input worth exactly b's light requirement goes to branch b.
        let mut heavy = cpfp_input(b_required, 1);
        heavy.signed_input_weight = 5_000;
        let plan = plan_unilateral_exit(
            nodes,
            &[ida, idb],
            UnilateralExitLeafFilter::ProfitableOnly,
            vec![cpfp_input(50_000, 0), heavy],
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        assert!(
            plan.fan_out_psbt.is_some(),
            "a branch funded by an over-heavy input must fall back to a fan-out"
        );
    }

    #[test_all]
    fn plan_three_leaves_two_utxos_fans_out() {
        // Case e: more leaves than funding UTXOs. The count check routes to a
        // multi-input fan-out (2 inputs, 3 outputs), a shape no single-UTXO
        // fan-out test exercises.
        let a = leaf_node_n("a", 1_000_000, 1);
        let b = leaf_node_n("b", 1_000_000, 3);
        let c = leaf_node_n("c", 1_000_000, 5);
        let (ida, idb, idc) = (a.id.clone(), b.id.clone(), c.id.clone());
        let nodes: HashMap<TreeNodeId, TreeNode> =
            [(ida.clone(), a), (idb.clone(), b), (idc.clone(), c)]
                .into_iter()
                .collect();

        // Two UTXOs, three leaves: unmatchable one-per-branch, so the plan fans
        // out. Funded generously so the fan-out itself is affordable.
        let plan = plan_unilateral_exit(
            nodes,
            &[ida, idb, idc],
            UnilateralExitLeafFilter::ProfitableOnly,
            vec![cpfp_input(10_000, 0), cpfp_input(10_000, 1)],
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        assert!(plan.fan_out_psbt.is_some());
        assert_eq!(plan.funding.len(), 3);
        let fan_out = plan.fan_out_psbt.as_ref().unwrap();
        assert_eq!(fan_out.unsigned_tx.input.len(), 2);
        assert_eq!(fan_out.unsigned_tx.output.len(), 3);
    }

    fn anchor_tx_n(nonce: u32) -> Transaction {
        Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::from_height(nonce).unwrap(),
            input: Vec::new(),
            output: vec![TxOut {
                value: Amount::from_sat(0),
                script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
            }],
        }
    }

    /// A leaf's refund: an output that holds `value`, then the anchor.
    fn refund_paying(value: u64, nonce: u32) -> Transaction {
        let mut tx = anchor_tx_n(nonce);
        tx.output.insert(
            0,
            TxOut {
                value: Amount::from_sat(value),
                script_pubkey: ScriptBuf::new(),
            },
        );
        tx
    }

    fn tx_paying(value: u64, nonce: u32) -> Transaction {
        Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::from_height(nonce).unwrap(),
            input: Vec::new(),
            output: vec![TxOut {
                value: Amount::from_sat(value),
                script_pubkey: ScriptBuf::new(),
            }],
        }
    }

    #[test_all]
    fn a_node_the_scan_did_not_record_is_charged_whatever_its_status() {
        let chain = |root_status: TreeNodeStatus| -> HashMap<TreeNodeId, TreeNode> {
            let mut root = crate::tree::tests::create_test_tree_node("root", 1_000_000);
            root.node_tx = anchor_tx_n(1);
            root.status = root_status;
            let mut leaf = crate::tree::tests::create_test_tree_node("leaf", 1_000_000);
            leaf.node_tx = anchor_tx_n(2);
            leaf.refund_tx = Some(anchor_tx_n(3));
            leaf.parent_node_id = Some(TreeNodeId::from_str("root").unwrap());
            [(root.id.clone(), root), (leaf.id.clone(), leaf)]
                .into_iter()
                .collect()
        };
        let leaf_id = TreeNodeId::from_str("leaf").unwrap();
        let cost_of = |nodes: &HashMap<TreeNodeId, TreeNode>| {
            evaluate_unilateral_exit_leaf_costs(
                nodes,
                std::slice::from_ref(&leaf_id),
                &cost_params(),
                UnilateralExitLeafFilter::All,
                &ExitChainState::default(),
            )
            .unwrap()[0]
                .estimated_cost
        };

        // Root, leaf and refund each get a child (175 each), and the sweep
        // costs 167. The builder builds the root's child whatever status the
        // operators report for the root.
        let cost_all = cost_of(&chain(TreeNodeStatus::Available));
        let cost_onchain = cost_of(&chain(TreeNodeStatus::OnChain));
        assert_eq!(cost_all, 692);
        assert_eq!(cost_onchain, 692);
    }

    #[test_all]
    fn quote_auto_drops_all_unprofitable_to_zero() {
        let node = leaf_node("leaf", 10);
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

        let quote = quote_unilateral_exit(
            &nodes,
            &[id],
            UnilateralExitLeafFilter::ProfitableOnly,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        assert!(quote.selected_leaves.is_empty());
        assert_eq!(quote.per_branch_funding.len(), 0);
        assert_eq!(quote.single_utxo_funding_sat, 0);
        assert_eq!(quote.fanout_fee_sat, 0);
        assert_eq!(quote.total_fee_sat, 0);
    }

    fn refunded_leaves() -> (
        HashMap<TreeNodeId, TreeNode>,
        Vec<TreeNodeId>,
        ExitChainState,
    ) {
        let leaves = [leaf_node_n("a", 100_000, 1), leaf_node_n("b", 100_000, 2)];
        let ids: Vec<TreeNodeId> = leaves.iter().map(|leaf| leaf.id.clone()).collect();
        let mut on_chain = on_chain_state(&ids, &[]);
        on_chain.refunds = leaves
            .iter()
            .map(|leaf| ExitRefund {
                leaf_id: leaf.id.clone(),
                state: ExitRefundState::OnChain {
                    tx: leaf.refund_tx.clone().unwrap(),
                    vout: 0,
                    value: leaf.value,
                    block_height: None,
                },
            })
            .collect();
        let nodes = leaves
            .into_iter()
            .map(|leaf| (leaf.id.clone(), leaf))
            .collect();
        (nodes, ids, on_chain)
    }

    #[test_all]
    fn leaves_with_only_the_sweep_left_need_no_funding() {
        let (nodes, ids, on_chain) = refunded_leaves();

        let quote = quote_unilateral_exit(
            &nodes,
            &ids,
            UnilateralExitLeafFilter::All,
            272,
            22,
            DUST,
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();
        assert_eq!(quote.selected_leaves.len(), 2);
        assert!(quote.per_branch_funding.is_empty());
        assert_eq!(quote.fanout_fee_sat, 0);
        assert_eq!(quote.single_utxo_funding_sat, 0);

        let plan = plan_unilateral_exit(
            nodes,
            &ids,
            UnilateralExitLeafFilter::All,
            Vec::new(),
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &on_chain,
        )
        .unwrap();
        assert_eq!(plan.selected_leaves.len(), 2);
        assert!(plan.fan_out_psbt.is_none());
    }

    #[test_all]
    fn a_leaf_with_steps_left_needs_funding_to_plan() {
        let node = leaf_node("leaf", 1_000_000);
        let id = node.id.clone();
        let nodes: HashMap<TreeNodeId, TreeNode> = [(id.clone(), node)].into_iter().collect();

        let result = plan_unilateral_exit(
            nodes,
            &[id],
            UnilateralExitLeafFilter::All,
            Vec::new(),
            CpfpFundingStrategy::PerBranch,
            250,
            22,
            &ExitChainState::default(),
        );

        assert!(matches!(result, Err(ServiceError::InvalidInput(_))));
    }
}

mod per_node {
    use super::*;
    use std::str::FromStr;

    const LOW: u64 = 250; // 1 sat/vB
    const HIGH: u64 = 38_250; // 153 sat/vB

    fn id(s: &str) -> TreeNodeId {
        TreeNodeId::from_str(s).unwrap()
    }

    fn p2wpkh() -> ScriptBuf {
        let secp = Secp256k1::new();
        let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
        let pk = PublicKey::from_secret_key(&secp, &sk);
        Address::p2wpkh(&CompressedPublicKey(pk), bitcoin::Network::Testnet).script_pubkey()
    }

    /// A v3 tx with a P2A anchor, its txid unique to `nonce`. The input's
    /// witness sets its weight one unit at a time without touching the txid.
    fn anchored_tx(nonce: u32, witness_len: usize) -> Transaction {
        Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::from_height(nonce).unwrap(),
            input: vec![TxIn {
                witness: Witness::from_slice(&[vec![0u8; witness_len]]),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Amount::from_sat(0),
                script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
            }],
        }
    }

    fn node(name: &str, parent: Option<&str>, node_tx: Transaction) -> TreeNode {
        let mut node = crate::tree::tests::create_test_tree_node(name, 1_000_000);
        node.parent_node_id = parent.map(id);
        node.node_tx = node_tx;
        node
    }

    fn leaf(name: &str, parent: Option<&str>, nonce: u32) -> TreeNode {
        let mut leaf = node(name, parent, anchored_tx(nonce, 0));
        leaf.refund_tx = Some(anchored_tx(nonce + 1_000, 0));
        leaf
    }

    fn tree(nodes: Vec<TreeNode>) -> HashMap<TreeNodeId, TreeNode> {
        nodes.into_iter().map(|n| (n.id.clone(), n)).collect()
    }

    fn input(value: u64, vout: u32) -> CpfpInput {
        CpfpInput {
            outpoint: OutPoint {
                txid: Txid::from_byte_array([7u8; 32]),
                vout,
            },
            witness_utxo: TxOut {
                value: Amount::from_sat(value),
                script_pubkey: p2wpkh(),
            },
            signed_input_weight: 272,
        }
    }

    fn selected_all(
        nodes: &HashMap<TreeNodeId, TreeNode>,
        leaves: &[TreeNodeId],
        on_chain: &ExitChainState,
    ) -> Vec<UnilateralExitSelectedLeaf> {
        let params = UnilateralExitLeafCostParams {
            initial_cpfp_input_weight: Weight::from_wu(272),
            single_cpfp_input_weight: Weight::from_wu(272),
            change_script_len: 22,
            change_dust_limit: 0,
            destination_script_len: 22,
            fee_rate_sat_per_kw: LOW,
            funding_strategy: CpfpFundingStrategy::PerNode,
        };
        evaluate_unilateral_exit_leaf_costs(
            nodes,
            leaves,
            &params,
            UnilateralExitLeafFilter::All,
            on_chain,
        )
        .unwrap()
    }

    fn bumped(
        nodes: &HashMap<TreeNodeId, TreeNode>,
        leaves: &[TreeNodeId],
        on_chain: &ExitChainState,
    ) -> Vec<Txid> {
        selected_all(nodes, leaves, on_chain)
            .iter()
            .flat_map(|leaf| &leaf.funding)
            .flat_map(|entry| &entry.chain.parents)
            .map(|parent| parent.txid)
            .collect()
    }

    /// What a one-input child of `tx` needs at `rate`: the floor
    /// `build_cpfp_child` enforces.
    fn needed(tx: &Transaction, rate: u64) -> u64 {
        compute_cpfp_package_fee(tx.weight(), Weight::from_wu(272), 22, rate)
            + p2wpkh().minimal_non_dust().to_sat()
    }

    fn plan(
        nodes: HashMap<TreeNodeId, TreeNode>,
        leaves: &[TreeNodeId],
        inputs: Vec<CpfpInput>,
        rate: u64,
    ) -> Result<UnilateralExitPlan, ServiceError> {
        plan_with(nodes, leaves, inputs, CpfpFundingStrategy::PerNode, rate)
    }

    fn plan_with(
        nodes: HashMap<TreeNodeId, TreeNode>,
        leaves: &[TreeNodeId],
        inputs: Vec<CpfpInput>,
        strategy: CpfpFundingStrategy,
        rate: u64,
    ) -> Result<UnilateralExitPlan, ServiceError> {
        plan_unilateral_exit(
            nodes,
            leaves,
            UnilateralExitLeafFilter::All,
            inputs,
            strategy,
            rate,
            22,
            &ExitChainState::default(),
        )
    }

    /// One input per entry of the quote at `rate`, holding the entry's amount.
    fn funded_for(
        nodes: &HashMap<TreeNodeId, TreeNode>,
        leaves: &[TreeNodeId],
        strategy: CpfpFundingStrategy,
        rate: u64,
    ) -> Vec<CpfpInput> {
        quote_unilateral_exit(
            nodes,
            leaves,
            UnilateralExitLeafFilter::All,
            272,
            22,
            p2wpkh().minimal_non_dust().to_sat(),
            strategy,
            rate,
            22,
            &ExitChainState::default(),
        )
        .unwrap()
        .per_branch_funding
        .iter()
        .zip(0..)
        .map(|((_, sat), vout)| input(*sat, vout))
        .collect()
    }

    /// Which input funds which transaction, as outpoint vouts by txid.
    fn pairing(plan: &UnilateralExitPlan) -> HashMap<Txid, u32> {
        plan.funding
            .iter()
            .flat_map(|f| f.chain.parents.iter().zip(&f.inputs))
            .map(|(parent, input)| (parent.txid, input.outpoint.vout))
            .collect()
    }

    #[test_all]
    fn names_every_transaction_the_build_bumps_in_order() {
        let root = node("root", None, anchored_tx(1, 0));
        let leaf = leaf("leaf", Some("root"), 2);
        let expected = vec![
            root.node_tx.compute_txid(),
            leaf.node_tx.compute_txid(),
            leaf.refund_tx.as_ref().unwrap().compute_txid(),
        ];
        let nodes = tree(vec![root, leaf]);

        assert_eq!(
            bumped(&nodes, &[id("leaf")], &ExitChainState::default()),
            expected,
            "root first, then the leaf's node, then its refund"
        );
    }

    #[test_all]
    fn names_a_shared_ancestor_once() {
        let root = node("root", None, anchored_tx(1, 0));
        let root_txid = root.node_tx.compute_txid();
        let nodes = tree(vec![
            root,
            leaf("leaf-a", Some("root"), 2),
            leaf("leaf-b", Some("root"), 3),
        ]);
        let txids = bumped(
            &nodes,
            &[id("leaf-a"), id("leaf-b")],
            &ExitChainState::default(),
        );

        assert_eq!(txids.len(), 5, "one root, two leaf nodes, two refunds");
        assert_eq!(
            txids.iter().filter(|txid| **txid == root_txid).count(),
            1,
            "the shared root is bumped once, by the first branch"
        );
    }

    #[test_all]
    fn leaves_out_what_the_chain_already_has() {
        let root = node("root", None, anchored_tx(1, 0));
        let leaf = leaf("leaf", Some("root"), 2);
        let leaf_txid = leaf.node_tx.compute_txid();
        let nodes = tree(vec![root, leaf]);
        let root_on_chain = ExitChainState {
            nodes: vec![ConfirmedExitNode {
                node_id: id("root"),
                confirmed_by: ExitNodeConfirmation::Cpfp,
                block_height: Some(100),
            }],
            refunds: vec![ExitRefund {
                leaf_id: id("leaf"),
                state: ExitRefundState::Swept,
            }],
            ..Default::default()
        };

        assert_eq!(
            bumped(&nodes, &[id("leaf")], &root_on_chain),
            vec![leaf_txid],
            "only the leaf's node is left to bump"
        );
    }

    #[test_all]
    fn leaves_out_a_stopped_branch_and_a_direct_refund() {
        let mut went_direct = leaf("went-direct", None, 1);
        went_direct.direct_tx = Some(anchored_tx(50, 0));
        went_direct.direct_refund_tx = Some(anchored_tx(51, 0));
        let nodes = tree(vec![went_direct, leaf("stopped", None, 2)]);
        let on_chain = ExitChainState {
            nodes: vec![ConfirmedExitNode {
                node_id: id("went-direct"),
                confirmed_by: ExitNodeConfirmation::Direct,
                block_height: Some(100),
            }],
            stopped_leaves: vec![id("stopped")],
            ..Default::default()
        };

        assert!(
            bumped(&nodes, &[id("went-direct"), id("stopped")], &on_chain).is_empty(),
            "a direct refund pays its own fee and a stopped branch builds nothing"
        );
    }

    #[test_all]
    fn quote_names_one_entry_per_bumped_transaction() {
        let root = node("root", None, anchored_tx(1, 0));
        let leaf = leaf("leaf", Some("root"), 2);
        let amounts = [
            needed(&root.node_tx, LOW),
            needed(&leaf.node_tx, LOW),
            needed(leaf.refund_tx.as_ref().unwrap(), LOW),
        ];
        let nodes = tree(vec![root, leaf]);
        let dust = p2wpkh().minimal_non_dust().to_sat();
        let quote_of = |strategy| {
            quote_unilateral_exit(
                &nodes,
                &[id("leaf")],
                UnilateralExitLeafFilter::All,
                272,
                22,
                dust,
                strategy,
                LOW,
                22,
                &ExitChainState::default(),
            )
            .unwrap()
        };
        let per_node = quote_of(CpfpFundingStrategy::PerNode);

        assert_eq!(
            per_node
                .per_branch_funding
                .iter()
                .map(|(leaf_id, sat)| (leaf_id.to_string(), *sat))
                .collect::<Vec<_>>(),
            amounts
                .iter()
                .map(|sat| ("leaf".to_string(), *sat))
                .collect::<Vec<_>>(),
            "one entry per transaction, all of the one leaf, each its child's floor"
        );
        assert_eq!(
            per_node.fanout_fee_sat,
            fan_out_fee(Weight::from_wu(272), 22, 3, LOW),
            "the fan-out splits into one output per transaction"
        );
        assert_eq!(
            per_node.single_utxo_funding_sat,
            amounts.iter().sum::<u64>() + per_node.fanout_fee_sat
        );

        // The CPFP fees are the same either way; the sweep is one input per
        // leaf cheaper, the change it no longer pulls.
        let per_branch = quote_of(CpfpFundingStrategy::PerBranch);
        assert_eq!(per_node.cpfp_fee_sat, per_branch.cpfp_fee_sat);
        assert_eq!(
            per_node.sweep_fee_sat,
            compute_sweep_fee(p2tr_key_path_input_weight(), 22, LOW)
        );
        assert_eq!(
            per_branch.sweep_fee_sat,
            compute_sweep_fee(p2tr_key_path_input_weight() + Weight::from_wu(272), 22, LOW)
        );
        assert_eq!(per_branch.fanout_fee_sat, 0, "one branch needs no fan-out");
    }

    #[test_all]
    fn plan_pairs_the_largest_input_with_the_heaviest_transaction() {
        let mut light = leaf("leaf", None, 1);
        light.node_tx = anchored_tx(1, 0);
        light.refund_tx = Some(anchored_tx(1_001, 400));
        let node_txid = light.node_tx.compute_txid();
        let refund_txid = light.refund_tx.as_ref().unwrap().compute_txid();
        let nodes = tree(vec![light]);

        let plan = plan(
            nodes,
            &[id("leaf")],
            vec![input(5_000, 0), input(9_000, 1)],
            LOW,
        )
        .unwrap();

        assert!(plan.fan_out_psbt.is_none());
        let paired = pairing(&plan);
        assert_eq!(
            paired[&refund_txid], 1,
            "the heavier refund takes the larger input"
        );
        assert_eq!(paired[&node_txid], 0);
    }

    /// The property per-node funding exists for: a caller funds each
    /// transaction once, at the amounts quoted for the highest fee rate it will
    /// use, then builds the exit once per fee rate, and every build has to
    /// spend the same UTXO for the same transaction or the children it signed
    /// for different rates do not replace each other.
    ///
    /// The two node transactions here are two weight units apart. At 1 sat/vB
    /// that rounds to the same fee, so they need the same amount; at 153 sat/vB
    /// the heavier one needs more. A tie broken by txid would therefore order
    /// them differently at the two rates and swap their inputs.
    #[test_all]
    fn plan_keeps_each_input_on_its_transaction_at_every_fee_rate() {
        // Find a weight where the two tie at the low rate and the lighter one
        // has the smaller txid, so a tie broken by txid puts it first.
        let (light, heavy) = (0..400)
            .flat_map(|witness| (0..20u32).map(move |nonce| (witness, nonce)))
            .map(|(witness, nonce)| {
                (
                    anchored_tx(10 + nonce, witness),
                    anchored_tx(2_000 + nonce, witness + 2),
                )
            })
            .find(|(light, heavy)| {
                needed(light, LOW) == needed(heavy, LOW)
                    && needed(light, HIGH) < needed(heavy, HIGH)
                    && light.compute_txid() < heavy.compute_txid()
            })
            .expect("a pair that ties at the low rate and not the high one");

        let mut leaf = leaf("leaf", Some("root"), 1);
        leaf.node_tx = heavy.clone();
        let refund_txid = leaf.refund_tx.as_ref().unwrap().compute_txid();
        let nodes = tree(vec![node("root", None, light.clone()), leaf]);
        let quoted = quote_unilateral_exit(
            &nodes,
            &[id("leaf")],
            UnilateralExitLeafFilter::All,
            272,
            22,
            p2wpkh().minimal_non_dust().to_sat(),
            CpfpFundingStrategy::PerNode,
            HIGH,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        let funding: Vec<CpfpInput> = quoted
            .per_branch_funding
            .iter()
            .zip(0..)
            .map(|((_, sat), vout)| input(*sat, vout))
            .collect();

        for rate in [LOW, 2_500, 12_500, HIGH] {
            let plan = plan(nodes.clone(), &[id("leaf")], funding.clone(), rate).unwrap();
            assert!(
                plan.fan_out_psbt.is_none(),
                "funded for {HIGH}, so {rate} needs no fan-out"
            );
            let paired = pairing(&plan);
            assert_eq!(
                paired[&light.compute_txid()],
                0,
                "at {rate} sat/kw the lighter transaction keeps its own input"
            );
            assert_eq!(paired[&heavy.compute_txid()], 1);
            assert_eq!(paired[&refund_txid], 2);
        }
    }

    /// At a zero fee rate every amount is the dust limit, so under either
    /// strategy the entries of a light and a heavy leaf tie. A tie broken by
    /// leaf id would give the light leaf, whose id sorts first, the inputs of
    /// the heavy one.
    #[test_all]
    fn plan_keeps_each_input_on_its_leaf_at_a_zero_fee_rate() {
        let mut heavy = leaf("b", None, 2);
        heavy.node_tx = anchored_tx(2, 400);
        heavy.refund_tx = Some(anchored_tx(1_002, 400));
        let nodes = tree(vec![leaf("a", None, 1), heavy]);
        let leaves = [id("a"), id("b")];

        for strategy in [CpfpFundingStrategy::PerBranch, CpfpFundingStrategy::PerNode] {
            let funding = funded_for(&nodes, &leaves, strategy, HIGH);
            let at =
                |rate| plan_with(nodes.clone(), &leaves, funding.clone(), strategy, rate).unwrap();
            let at_zero = at(0);
            assert!(at_zero.fan_out_psbt.is_none(), "{strategy:?}");
            assert_eq!(pairing(&at_zero), pairing(&at(HIGH)), "{strategy:?}");
        }
    }

    #[test_all]
    fn plan_ignores_the_order_inputs_arrive_in() {
        let nodes = tree(vec![
            node("root", None, anchored_tx(1, 0)),
            leaf("leaf", Some("root"), 2),
        ]);
        let inputs = vec![input(7_000, 0), input(9_000, 1), input(8_000, 2)];
        let mut reversed = inputs.clone();
        reversed.reverse();

        let forward = plan(nodes.clone(), &[id("leaf")], inputs, LOW).unwrap();
        let backward = plan(nodes, &[id("leaf")], reversed, LOW).unwrap();
        assert_eq!(pairing(&forward), pairing(&backward));
    }

    #[test_all]
    fn plan_leaves_the_smallest_surplus_input_out() {
        let nodes = tree(vec![leaf("leaf", None, 1)]);
        let plan = plan(
            nodes,
            &[id("leaf")],
            vec![input(400, 0), input(9_000, 1), input(8_000, 2)],
            LOW,
        )
        .unwrap();

        assert!(plan.fan_out_psbt.is_none());
        let mut used: Vec<u32> = pairing(&plan).into_values().collect();
        used.sort_unstable();
        assert_eq!(used, vec![1, 2], "the 400 sat input is the one left over");
    }

    #[test_all]
    fn plan_funding_boundary_is_exact() {
        let leaf = leaf("leaf", None, 1);
        let refund_txid = leaf.refund_tx.as_ref().unwrap().compute_txid();
        let nodes = tree(vec![leaf]);
        let dust = p2wpkh().minimal_non_dust().to_sat();
        let quoted = quote_unilateral_exit(
            &nodes,
            &[id("leaf")],
            UnilateralExitLeafFilter::All,
            272,
            22,
            dust,
            CpfpFundingStrategy::PerNode,
            LOW,
            22,
            &ExitChainState::default(),
        )
        .unwrap();
        let [(_, node_sat), (_, refund_sat)] = quoted.per_branch_funding[..] else {
            panic!("one entry for the node and one for the refund");
        };
        let funded = |node_sat, refund_sat| {
            plan(
                nodes.clone(),
                &[id("leaf")],
                vec![input(node_sat, 0), input(refund_sat, 1)],
                LOW,
            )
        };

        let exact = funded(node_sat, refund_sat).unwrap();
        assert!(
            exact.fan_out_psbt.is_none(),
            "the quoted amounts are enough"
        );
        for f in &exact.funding {
            let txid = f.chain.parents[0].txid;
            let leaf = &exact.tree_nodes[&id("leaf")];
            let parent = if txid == refund_txid {
                leaf.refund_tx.clone().unwrap()
            } else {
                leaf.node_tx.clone()
            };
            let child = build_cpfp_child(&parent, &f.inputs, LOW).unwrap();
            assert_eq!(
                child.change_input.witness_utxo.value.to_sat(),
                dust,
                "funded at the quoted amount, the change is exactly dust"
            );
        }

        // One sat short on the larger: no split covers, so the two are fanned
        // out instead, and together they are too little for that too.
        let short = funded(node_sat, refund_sat - 1);
        assert!(
            matches!(short, Err(ServiceError::InsufficientCpfpBudget { .. })),
            "got {short:?}"
        );
    }

    #[test_all]
    fn plan_fans_out_one_output_per_bumped_transaction() {
        let nodes = tree(vec![
            node("root", None, anchored_tx(1, 0)),
            leaf("leaf", Some("root"), 2),
        ]);
        let plan = plan(nodes, &[id("leaf")], vec![input(100_000, 0)], LOW).unwrap();

        let fan_out = plan
            .fan_out_psbt
            .as_ref()
            .expect("one input for three transactions");
        assert_eq!(fan_out.unsigned_tx.output.len(), 3);
        let fan_out_txid = fan_out.unsigned_tx.compute_txid();
        let mut vouts: Vec<u32> = plan
            .funding
            .iter()
            .flat_map(|f| &f.inputs)
            .map(|input| {
                assert_eq!(input.outpoint.txid, fan_out_txid);
                input.outpoint.vout
            })
            .collect();
        vouts.sort_unstable();
        assert_eq!(
            vouts,
            vec![0, 1, 2],
            "each transaction gets an output of its own"
        );
        assert_eq!(plan.funding.len(), 3);
    }

    #[test_all]
    fn plan_checks_each_input_against_its_own_weight() {
        let leaf = leaf("leaf", None, 1);
        let needs = needed(&leaf.node_tx, LOW).max(needed(leaf.refund_tx.as_ref().unwrap(), LOW));
        let nodes = tree(vec![leaf]);
        // Exactly what a P2WPKH input needs, but this one signs heavier, so it
        // cannot pay whichever transaction it is paired with. The other input
        // is ample, so the fan-out that takes their place can be built.
        let mut heavy = input(needs, 1);
        heavy.signed_input_weight = 600;

        let plan = plan(nodes, &[id("leaf")], vec![input(50_000, 0), heavy], LOW).unwrap();
        assert!(
            plan.fan_out_psbt.is_some(),
            "an input short of its own child's floor is fanned out, not built to fail"
        );
    }

    #[test_all]
    fn plan_needs_no_funding_when_nothing_is_left_to_bump() {
        let nodes = tree(vec![leaf("leaf", None, 1)]);
        let done = ExitChainState {
            nodes: vec![ConfirmedExitNode {
                node_id: id("leaf"),
                confirmed_by: ExitNodeConfirmation::Cpfp,
                block_height: Some(100),
            }],
            refunds: vec![ExitRefund {
                leaf_id: id("leaf"),
                state: ExitRefundState::Swept,
            }],
            ..Default::default()
        };
        let plan = plan_unilateral_exit(
            nodes,
            &[id("leaf")],
            UnilateralExitLeafFilter::All,
            Vec::new(),
            CpfpFundingStrategy::PerNode,
            LOW,
            22,
            &done,
        )
        .unwrap();

        assert!(plan.funding.is_empty());
        assert_eq!(plan.selected_leaves.len(), 1, "the leaf keeps its branch");
    }
}
