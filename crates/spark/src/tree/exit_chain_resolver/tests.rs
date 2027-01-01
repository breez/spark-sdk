use super::*;
use crate::services::LeafKeyTweak;
use crate::tree::tests::create_test_node_with_parent;
use crate::tree::{
    LeafSelection, Leaves, LeavesReservation, LeavesReservationId, ReservationPurpose,
    ResumedSwaps, SelectLeavesOptions, TargetAmounts, TreeNode, TreeNodeStatus,
};
use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn pedigree(leaf: &TreeNode, ancestors: Vec<TreeNode>) -> LeafPedigree {
    LeafPedigree {
        leaf: leaf.clone(),
        ancestors,
    }
}

#[derive(Default)]
struct MockState {
    leaves: Vec<TreeNode>,
    /// What `load_exit_chains` returns for a leaf id, if seeded.
    stored_chains: HashMap<TreeNodeId, LeafPedigree>,
    /// What `fetch_pedigrees_from_operators` returns for a leaf id, if seeded.
    operator_responses: HashMap<TreeNodeId, LeafPedigree>,
    /// Leaf ids passed to each `fetch_pedigrees_from_operators` call, in order.
    fetch_calls: Vec<Vec<TreeNodeId>>,
    /// Pedigrees passed to `store_exit_chains`, accumulated across calls.
    stored: Vec<LeafPedigree>,
    /// What `fetch_nodes` returns. Unset when the operators cannot be
    /// reached.
    operator_nodes: Option<Vec<TreeNode>>,
}

/// Backs the `TreeService` methods the resolver calls, recording each
/// request so tests can assert on it. Every other method is unreachable from
/// this worker and panics if called.
#[derive(Default)]
struct MockTreeService {
    state: Mutex<MockState>,
}

impl MockTreeService {
    async fn seed_leaf(&self, leaf: TreeNode, stored_chain: LeafPedigree) {
        let mut state = self.state.lock().await;
        state.stored_chains.insert(leaf.id.clone(), stored_chain);
        state.leaves.push(leaf);
    }

    async fn set_operator_response(&self, leaf_id: TreeNodeId, pedigree: LeafPedigree) {
        self.state
            .lock()
            .await
            .operator_responses
            .insert(leaf_id, pedigree);
    }

    async fn set_operator_nodes(&self, nodes: Option<Vec<TreeNode>>) {
        self.state.lock().await.operator_nodes = nodes;
    }

    async fn fetch_call_count(&self) -> usize {
        self.state.lock().await.fetch_calls.len()
    }

    async fn fetch_calls(&self) -> Vec<Vec<TreeNodeId>> {
        self.state.lock().await.fetch_calls.clone()
    }

    async fn stored(&self) -> Vec<LeafPedigree> {
        self.state.lock().await.stored.clone()
    }
}

#[macros::async_trait]
#[allow(clippy::unimplemented, reason = "methods these tests never call")]
impl TreeService for MockTreeService {
    fn subscribe_leaves_added(&self) -> platform_utils::tokio::sync::broadcast::Receiver<()> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn get_available_balance(&self) -> Result<u64, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn leaves_to_send(
        &self,
        _leaves: Vec<TreeNode>,
    ) -> Result<Vec<LeafKeyTweak>, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn list_leaves(&self) -> Result<Leaves, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn list_leaves_with_status(
        &self,
        _statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn fetch_nodes(
        &self,
        _node_ids: &[TreeNodeId],
        _include_parents: bool,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        self.state
            .lock()
            .await
            .operator_nodes
            .clone()
            .ok_or_else(|| TreeServiceError::Generic("operators unreachable".to_string()))
    }

    async fn load_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError> {
        let state = self.state.lock().await;
        Ok(leaf_ids
            .iter()
            .filter_map(|id| state.stored_chains.get(id).cloned())
            .collect())
    }

    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError> {
        let state = self.state.lock().await;
        Ok(state
            .leaves
            .iter()
            .filter(|leaf| {
                leaf.parent_node_id.is_some()
                    && !state.stored_chains.get(&leaf.id).is_some_and(is_complete)
            })
            .map(|leaf| leaf.id.clone())
            .collect())
    }

    async fn store_exit_chains(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        let mut state = self.state.lock().await;
        state.stored.extend_from_slice(pedigrees);
        // A stored chain is what stops a leaf being reported missing, so
        // without this the resolver would keep refetching the same leaf.
        for pedigree in pedigrees {
            state
                .stored_chains
                .insert(pedigree.leaf.id.clone(), pedigree.clone());
        }
        Ok(())
    }

    async fn restore_exit_chains(
        &self,
        _pedigrees: &[LeafPedigree],
    ) -> Result<(), TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn fetch_pedigrees_from_operators(&self, leaf_ids: &[TreeNodeId]) -> Vec<LeafPedigree> {
        self.state.lock().await.fetch_calls.push(leaf_ids.to_vec());
        let state = self.state.lock().await;
        leaf_ids
            .iter()
            .filter_map(|id| state.operator_responses.get(id).cloned())
            .collect()
    }

    async fn refresh_leaves(&self) -> Result<(), TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn resume_swaps(&self) -> ResumedSwaps {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn insert_leaves(
        &self,
        _leaves: Vec<TreeNode>,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn restore_leaves(&self, _leaves: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn select_leaves(
        &self,
        _target_amounts: Option<&TargetAmounts>,
        _purpose: ReservationPurpose,
        _options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn reserve_leaves_by_ids(
        &self,
        _leaf_ids: &[TreeNodeId],
        _purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn select_leaves_for_package(
        &self,
        _target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn select_leaves_for_package_by_amounts(
        &self,
        _amounts: &[u64],
    ) -> Result<LeafSelection, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn select_leaves_for_amounts(
        &self,
        _amounts: &[u64],
        _purpose: ReservationPurpose,
        _options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn cancel_reservation(
        &self,
        _reservation: LeavesReservation,
    ) -> Result<(), TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }

    async fn finalize_reservation(
        &self,
        _id: LeavesReservationId,
        _new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError> {
        unimplemented!("not exercised by ExitChainResolver")
    }
}
#[async_test_all]
async fn test_fetched_ancestors_are_stored_when_they_changed() {
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::WatchtowerExited);
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Available);
    let on_chain_root = create_test_node_with_parent("root", None, TreeNodeStatus::OnChain);
    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, vec![root]))
        .await;
    mock.set_operator_nodes(Some(vec![leaf.clone(), on_chain_root.clone()]))
        .await;
    let resolver = ExitChainResolver::new(mock.clone());

    let nodes = resolver
        .fetch_nodes_with_ancestors(std::slice::from_ref(&leaf.id))
        .await
        .unwrap();

    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[&on_chain_root.id].status, TreeNodeStatus::OnChain);
    let stored = mock.stored().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].ancestors, vec![on_chain_root]);

    // The operators return the same ancestors again.
    resolver
        .fetch_nodes_with_ancestors(std::slice::from_ref(&leaf.id))
        .await
        .unwrap();
    assert_eq!(mock.stored().await.len(), 1);
}

#[async_test_all]
async fn test_stored_ancestors_are_read_when_the_operators_cannot_be_reached() {
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::WatchtowerExited);
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::OnChain);
    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, vec![root.clone()]))
        .await;
    let resolver = ExitChainResolver::new(mock.clone());
    let leaf_ids = std::slice::from_ref(&leaf.id);

    assert!(resolver.fetch_nodes_with_ancestors(leaf_ids).await.is_err());
    let nodes = resolver
        .stored_nodes_with_ancestors(leaf_ids)
        .await
        .unwrap();

    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[&root.id], root);
    assert!(mock.stored().await.is_empty());

    // The wallet holds no chain for this leaf.
    let unknown =
        create_test_node_with_parent("other", Some("root"), TreeNodeStatus::WatchtowerExited);
    let nodes = resolver
        .stored_nodes_with_ancestors(&[unknown.id])
        .await
        .unwrap();
    assert!(nodes.is_empty());
}

#[async_test_all]
async fn test_incomplete_stored_chain_is_fetched_and_stored() {
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, vec![root.clone()]))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert_eq!(mock.fetch_calls().await, vec![vec![leaf.id.clone()]]);
    let stored = mock.stored().await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].leaf, leaf);
    assert_eq!(stored[0].ancestors, vec![root]);
}

#[async_test_all]
async fn test_candidates_are_resolved_in_batches() {
    // A wallet with no chains stored yet reports every leaf at once, and each
    // chain fetched carries a node per level of the tree. Fetching and storing
    // in batches is what keeps that off the heap all at once.
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Available);
    let mock = Arc::new(MockTreeService::default());
    let mut ids = Vec::new();
    for name in ["leaf-a", "leaf-b", "leaf-c"] {
        let leaf = create_test_node_with_parent(name, Some("root"), TreeNodeStatus::Available);
        mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
            .await;
        mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, vec![root.clone()]))
            .await;
        ids.push(leaf.id);
    }

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert_eq!(
        mock.fetch_calls().await,
        vec![vec![ids[0].clone(), ids[1].clone()], vec![ids[2].clone()]]
    );
    // Every leaf still ends up resolved: batching splits the work, it does not
    // drop any of it.
    assert_eq!(mock.stored().await.len(), 3);
}

#[async_test_all]
async fn test_an_unanswered_leaf_stores_nothing() {
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    // No operator response, so the fetch comes back empty and there is
    // nothing to store.
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert_eq!(mock.fetch_calls().await, vec![vec![leaf.id]]);
    assert!(mock.stored().await.is_empty());
}

#[async_test_all]
async fn test_complete_stored_chain_is_not_fetched() {
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, vec![root]))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert_eq!(mock.fetch_call_count().await, 0);
    assert!(mock.stored().await.is_empty());
}

#[async_test_all]
async fn test_chain_stopping_short_of_a_root_is_not_stored() {
    // The operators answer with the leaf's parent but nothing above it. Storing
    // that would leave the leaf reading as complete for good, since a stored
    // chain is only ever checked as far as the parent.
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);
    let mid = create_test_node_with_parent("mid", Some("root"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, vec![mid]))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert!(mock.stored().await.is_empty());
}

#[async_test_all]
async fn test_root_leaf_is_treated_as_complete() {
    // A root leaf has no parent and needs no ancestors, so its stored chain
    // (seeded here with none) already satisfies `is_complete`.
    let root_leaf = create_test_node_with_parent("root-leaf", None, TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(root_leaf.clone(), pedigree(&root_leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();

    assert_eq!(mock.fetch_call_count().await, 0);
    assert!(mock.stored().await.is_empty());
}

#[async_test_all]
async fn test_repeated_failure_backs_off() {
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    // The operators return the leaf but none of its ancestry, so the chain
    // still does not reach its parent and the leaf must back off.
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());

    resolver.resolve_missing_chains().await.unwrap();
    assert_eq!(mock.fetch_call_count().await, 1);

    resolver.resolve_missing_chains().await.unwrap();
    assert_eq!(
        mock.fetch_call_count().await,
        1,
        "leaf must not be re-requested before its retry delay elapses"
    );
}

#[async_test_all]
async fn test_leaf_the_operators_omit_backs_off() {
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    // No operator response seeded: the leaf is left out of the reply, exactly
    // as a whole failed fetch leaves out every leaf it was asked about.

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();
    assert_eq!(mock.fetch_call_count().await, 1);

    resolver.resolve_missing_chains().await.unwrap();
    assert_eq!(
        mock.fetch_call_count().await,
        1,
        "a leaf absent from the reply must back off like one that came back incomplete"
    );
}

#[async_test_all]
async fn test_resolving_all_ignores_backoff() {
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();
    assert_eq!(mock.fetch_call_count().await, 1);
    assert!(resolver.backoff.lock().await.contains_key(&leaf.id));

    resolver.resolve_all_missing_chains().await.unwrap();
    assert_eq!(
        mock.fetch_call_count().await,
        2,
        "the exit path asks again inside the retry delay"
    );
}

#[async_test_all]
async fn test_resolving_all_does_not_escalate_a_live_backoff() {
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();
    let earned = *resolver.backoff.lock().await.get(&leaf.id).unwrap();

    // However many times the exit path runs, the delay the periodic path
    // will honour must not grow: it tracks how long the leaf has been
    // failing, not how often someone asked about it.
    for _ in 0..4 {
        resolver.resolve_all_missing_chains().await.unwrap();
    }
    let after = *resolver.backoff.lock().await.get(&leaf.id).unwrap();
    assert_eq!(after.delay, earned.delay, "delay must not grow per pass");
    assert_eq!(after.retry_at, earned.retry_at, "retry must not slide out");
}

#[async_test_all]
async fn test_success_clears_earlier_backoff() {
    let leaf = create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Available);

    let mock = Arc::new(MockTreeService::default());
    mock.seed_leaf(leaf.clone(), pedigree(&leaf, Vec::new()))
        .await;
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, Vec::new()))
        .await;

    let resolver = ExitChainResolver::new(mock.clone());
    resolver.resolve_missing_chains().await.unwrap();
    assert!(resolver.backoff.lock().await.contains_key(&leaf.id));

    // The resolver's clock can't be mocked, so simulate the delay elapsing by
    // backdating the recorded retry time directly.
    {
        let mut backoff = resolver.backoff.lock().await;
        backoff.get_mut(&leaf.id).unwrap().retry_at = SystemTime::now() - Duration::from_secs(1);
    }
    // This time the operators return the chain, so it reaches the parent.
    let mid_rooted = create_test_node_with_parent("mid", Some("root"), TreeNodeStatus::Splitted);
    mock.set_operator_response(leaf.id.clone(), pedigree(&leaf, vec![mid_rooted, root]))
        .await;

    resolver.resolve_missing_chains().await.unwrap();
    assert!(!resolver.backoff.lock().await.contains_key(&leaf.id));
}
