use std::str::FromStr;

use bitcoin::{Transaction, absolute::LockTime, transaction::Version};
use frost_secp256k1_tr::Identifier;
use macros::{async_test_all, test_all};
use uuid::Uuid;

use super::*;
use crate::{
    operator::{OperatorConfig, OperatorPoolConfig, rpc::DefaultConnectionManager},
    services::TransferService,
    session_store::{InMemorySessionStore, SessionStore},
    signer::{SparkSignerAdapter, create_test_signer},
    ssp::{RetryConfig, ServiceProvider, ServiceProviderConfig},
    tree::{
        InMemoryTreeStore, SigningKeyshare, TreeNode, TreeNodeId, TreeNodeStatus,
        select_helper::{find_exact_multiple_match, find_exact_single_match},
        tests::create_test_node_with_parent,
    },
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// Helper function to create test leaves with specific values
fn create_test_leaves(values: &[u64]) -> Vec<TreeNode> {
    values
        .iter()
        .map(|&value| TreeNode {
            id: TreeNodeId::generate(),
            tree_id: Uuid::now_v7().to_string(),
            value,
            parent_node_id: None,
            node_tx: Transaction {
                version: Version::non_standard(3),
                lock_time: LockTime::ZERO,
                input: vec![],
                output: vec![],
            },
            refund_tx: None,
            direct_tx: None,
            direct_refund_tx: None,
            direct_from_cpfp_refund_tx: None,
            vout: 0,
            verifying_public_key: PublicKey::from_slice(&[2; 33]).unwrap(),
            owner_identity_public_key: Some(PublicKey::from_slice(&[2; 33]).unwrap()),
            signing_keyshare: SigningKeyshare {
                owner_identifiers: Vec::new(),
                threshold: 0,
                public_key: PublicKey::from_slice(&[2; 33]).unwrap(),
            },
            status: TreeNodeStatus::Available,
        })
        .collect()
}

fn empty_leaves() -> Leaves {
    Leaves {
        available: Vec::new(),
        not_available: Vec::new(),
        available_missing_from_operators: Vec::new(),
        reserved_for_payment: Vec::new(),
        reserved_for_swap: Vec::new(),
    }
}

#[test_all]
fn operators_agree_on_an_identical_leaf() {
    let leaf = create_test_leaves(&[1000]).remove(0);
    assert!(!leaf_copies_disagree(&leaf, &leaf.clone()));
}

#[test_all]
fn a_value_reported_differently_by_an_operator_is_a_disagreement() {
    // A coordinator deflating or inflating a leaf's value on its own: the
    // operators that validated the leaf's transaction still hold the amount
    // it carries.
    let leaf = create_test_leaves(&[1000]).remove(0);
    let mut deflated = leaf.clone();
    deflated.value = 600;
    assert!(leaf_copies_disagree(&deflated, &leaf));
    let mut inflated = leaf.clone();
    inflated.value = 1400;
    assert!(leaf_copies_disagree(&inflated, &leaf));
}

#[test_all]
fn a_different_transaction_or_status_is_a_disagreement() {
    let leaf = create_test_leaves(&[1000]).remove(0);
    let mut other_status = leaf.clone();
    other_status.status = TreeNodeStatus::TransferLocked;
    assert!(leaf_copies_disagree(&leaf, &other_status));
    let mut other_tx = leaf.clone();
    other_tx.node_tx.lock_time = LockTime::from_consensus(1);
    assert!(leaf_copies_disagree(&leaf, &other_tx));
}

/// How a cancel sorts the single reserved leaf `stored` when the coordinator
/// reports `reported` for it.
fn classify_on_cancel(stored: &TreeNode, reported: Option<TreeNode>) -> ClassifiedCancelledLeaves {
    let identity = stored.owner_identity_public_key.unwrap();
    let classified = classify_cancelled_leaves(
        std::slice::from_ref(stored),
        reported.into_iter().collect(),
        &identity,
    );
    assert_eq!(
        classified.keep.len() + classified.changed.len() + classified.dropped.len(),
        1
    );
    classified
}

/// `stored` as the coordinator reports it after a change to its value.
fn revalued(stored: &TreeNode, value: u64) -> TreeNode {
    let mut leaf = stored.clone();
    leaf.value = value;
    leaf
}

#[test_all]
fn a_cancel_returns_the_stored_copy_of_a_leaf_still_held_for_us() {
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let mut reported = stored.clone();
    reported.direct_tx = Some(stored.node_tx.clone());

    assert_eq!(
        classify_on_cancel(&stored, Some(reported)).keep,
        vec![stored]
    );
}

#[test_all]
fn a_cancel_holds_back_a_leaf_the_coordinator_reports_changed() {
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let mut other_refund = stored.clone();
    set_refund_sequence(&mut other_refund, 1_000);
    let mut other_node_tx = stored.clone();
    other_node_tx.node_tx.lock_time = LockTime::from_consensus(1);

    for reported in [
        revalued(&stored, stored.value / 2),
        revalued(&stored, stored.value * 2),
        other_refund,
        other_node_tx,
    ] {
        assert_eq!(
            classify_on_cancel(&stored, Some(reported.clone())).changed,
            vec![reported]
        );
    }
}

#[test_all]
fn a_cancel_drops_a_changed_leaf_with_new_keys_or_a_malformed_tx() {
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let other_key = PublicKey::from_slice(&[2; 33]).unwrap();
    let mut new_verifying_key = revalued(&stored, 500);
    new_verifying_key.verifying_public_key = other_key;
    let mut new_keyshare = stored.clone();
    new_keyshare.signing_keyshare.public_key = other_key;
    let mut malformed = revalued(&stored, 500);
    malformed.refund_tx.as_mut().unwrap().input.clear();

    for reported in [new_verifying_key, new_keyshare, malformed] {
        assert_eq!(classify_on_cancel(&stored, Some(reported)).dropped.len(), 1);
    }
}

#[test_all]
fn a_cancel_drops_a_leaf_no_longer_ours_or_available() {
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let mut not_ours = stored.clone();
    not_ours.owner_identity_public_key = Some(PublicKey::from_slice(&[2; 33]).unwrap());
    let mut locked = stored.clone();
    locked.status = TreeNodeStatus::TransferLocked;

    for reported in [Some(not_ours), Some(locked), None] {
        assert_eq!(classify_on_cancel(&stored, reported).dropped.len(), 1);
    }
}

#[test_all]
fn a_changed_leaf_every_operator_reports_goes_back_as_reported() {
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let changed = revalued(&stored, 500);
    let operators = vec![vec![changed.clone()], vec![changed.clone()]];

    let (confirmed, dropped) = confirm_changed_leaves(vec![changed.clone()], &operators);

    assert_eq!(confirmed, vec![changed]);
    assert!(dropped.is_empty());
}

#[test_all]
fn a_changed_leaf_an_operator_reports_differently_or_not_at_all_is_dropped() {
    // A coordinator deflating a leaf on its own: the other operators still
    // report the value it carries. Back in the pool at the deflated value,
    // the next payment would hand over its real one.
    let stored = leaf_with_refund_sequence("leaf", 2_000);
    let deflated = revalued(&stored, stored.value / 2);

    for operators in [
        vec![vec![deflated.clone()], vec![stored.clone()]],
        vec![vec![deflated.clone()], vec![]],
    ] {
        let (confirmed, dropped) = confirm_changed_leaves(vec![deflated.clone()], &operators);
        assert!(confirmed.is_empty());
        assert_eq!(dropped.len(), 1);
    }
}

#[test_all]
fn leaf_ids_unions_every_bucket() {
    let leaves = create_test_leaves(&[1_000, 2_000, 3_000]);

    let all_available = Leaves {
        available: leaves.clone(),
        ..empty_leaves()
    };
    let spread = Leaves {
        available: vec![leaves[2].clone()],
        not_available: vec![leaves[2].clone()],
        reserved_for_payment: vec![leaves[0].clone()],
        reserved_for_swap: vec![leaves[1].clone()],
        ..empty_leaves()
    };

    assert_eq!(all_available.leaf_ids().len(), 3);
    assert_eq!(all_available.leaf_ids(), spread.leaf_ids());
}

/// A service whose only reachable dependency is `store`, publishing exit
/// state changes to `exit_state_changed`. Its operator and SSP endpoints are
/// unroutable, so a test that accidentally leaves local storage fails
/// instead of reaching a real deployment.
pub(super) async fn service_over(
    store: Arc<dyn TreeStore>,
    exit_state_changed: Option<tokio::sync::watch::Sender<()>>,
) -> SynchronousTreeService {
    const UNROUTABLE: &str = "http://127.0.0.1:1";

    let spark_signer: Arc<dyn SparkSigner> =
        Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
    let identity_pubkey = spark_signer.get_identity_public_key().await.unwrap();
    let session_store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::default());
    let operator_pool_config = OperatorPoolConfig::new(
        0,
        vec![OperatorConfig {
            id: 0,
            identifier: Identifier::try_from(1u16).unwrap(),
            address: UNROUTABLE.to_string(),
            ca_cert: None,
            identity_public_key: identity_pubkey,
            user_agent: None,
        }],
    )
    .unwrap();
    let operator_pool = Arc::new(
        OperatorPool::connect(
            &operator_pool_config,
            Arc::new(DefaultConnectionManager::new()),
            Arc::clone(&session_store),
            Arc::clone(&spark_signer),
            None,
        )
        .await
        .unwrap(),
    );
    let ssp_client = Arc::new(
        ServiceProvider::new(
            ServiceProviderConfig {
                base_url: UNROUTABLE.to_string(),
                schema_endpoint: None,
                identity_public_key: identity_pubkey,
                user_agent: None,
                retry_config: RetryConfig::default(),
            },
            Arc::clone(&spark_signer),
            session_store,
            None,
        )
        .unwrap(),
    );
    let transfer_service = Arc::new(TransferService::new(
        Arc::clone(&spark_signer),
        Network::Regtest,
        1,
        Arc::clone(&operator_pool),
        None,
        false,
    ));
    let swap_service = Arc::new(Swap::new(
        Network::Regtest,
        Arc::clone(&operator_pool),
        Arc::clone(&spark_signer),
        ssp_client,
        transfer_service,
    ));
    let timelock_manager = Arc::new(TimelockManager::new(
        Arc::clone(&spark_signer),
        Network::Regtest,
        Arc::clone(&operator_pool),
        false,
    ));

    SynchronousTreeService::new(
        identity_pubkey,
        Network::Regtest,
        operator_pool,
        store,
        timelock_manager,
        spark_signer,
        Some(swap_service),
        exit_state_changed,
    )
}

/// Sets the refund timelock the renewal check reads to decide whether a
/// leaf's refund is about to expire.
fn set_refund_sequence(leaf: &mut TreeNode, sequence: u32) {
    leaf.refund_tx = Some(Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            sequence: bitcoin::Sequence::from_consensus(sequence),
            ..Default::default()
        }],
        output: vec![bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(1_000),
            script_pubkey: bitcoin::ScriptBuf::new(),
        }],
    });
}

/// A leaf held under the key derived from its node id, as the service's own
/// leaves are, carrying a refund tx with `sequence`.
async fn our_leaf_with_refund_sequence(
    service: &SynchronousTreeService,
    id: &str,
    sequence: u32,
) -> TreeNode {
    let mut leaf = owned_leaf(service, id, Some("root"), TreeNodeStatus::Available).await;
    set_refund_sequence(&mut leaf, sequence);
    leaf
}

/// A leaf carrying a refund tx with `sequence`.
pub(super) fn leaf_with_refund_sequence(id: &str, sequence: u32) -> TreeNode {
    let mut leaf = create_test_node_with_parent(id, Some("root"), TreeNodeStatus::Available);
    set_refund_sequence(&mut leaf, sequence);
    leaf
}

#[test_all]
fn renewal_is_pending_only_for_an_expiring_refund_timelock() {
    let expiring = leaf_with_refund_sequence("expiring", 50);
    let fresh = leaf_with_refund_sequence("fresh", 2_000);

    assert!(any_needs_renewal(std::slice::from_ref(&expiring)).unwrap());
    assert!(!any_needs_renewal(std::slice::from_ref(&fresh)).unwrap());
    assert!(any_needs_renewal(&[fresh, expiring]).unwrap());
}

/// A returned leaf is unspendable until renewed, however far out its refund
/// timelock is.
#[test_all]
fn renewal_is_pending_for_a_returned_leaf() {
    let mut returned = leaf_with_refund_sequence("returned", 2_000);
    returned.status = TreeNodeStatus::Returned;

    assert!(any_needs_renewal(std::slice::from_ref(&returned)).unwrap());
}

/// The refund timelock a renewal resets a leaf's to, far enough out that a
/// leaf handed back by one is no longer due.
const RENEWED_REFUND_SEQUENCE: u32 = 2_000;

/// What the timelock manager returns for the ordinary renewal: the leaf
/// where it was, its refund transaction rebuilt.
fn renew_in_place(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
    candidates
        .into_iter()
        .map(|RenewalCandidate { mut pedigree, .. }| {
            set_refund_sequence(&mut pedigree.leaf, RENEWED_REFUND_SEQUENCE);
            pedigree
        })
        .collect()
}

/// What it returns for a renewal the operators refused: the leaf exactly as
/// it arrived, to be tried again on the next pass.
fn renewal_refused(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
    candidates.into_iter().map(|c| c.pedigree).collect()
}

/// What it returns for the renewal that injects a split node: the same
/// rebuilt leaf, reparented onto the split node the chain now leads with.
fn reparent_onto_split(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
    renew_in_place(candidates)
        .into_iter()
        .map(|mut pedigree| {
            let split =
                create_test_node_with_parent("split", Some("root"), TreeNodeStatus::Splitted);
            pedigree.leaf.parent_node_id = Some(split.id.clone());
            pedigree.ancestors.insert(0, split);
            pedigree
        })
        .collect()
}

#[test]
fn a_leaf_on_its_way_out_is_not_offered_for_renewal() {
    let node = |id, status| create_test_node_with_parent(id, Some("root"), status);
    let available = node("available", TreeNodeStatus::Available);
    let returned = node("returned", TreeNodeStatus::Returned);
    // Every status but Available and Returned, so one added later is held
    // out until someone decides it belongs.
    let others: Vec<TreeNode> = [
        TreeNodeStatus::OnChain,
        TreeNodeStatus::Exited,
        TreeNodeStatus::TransferLocked,
        TreeNodeStatus::SplitLocked,
        TreeNodeStatus::Splitted,
        TreeNodeStatus::RenewLocked,
        TreeNodeStatus::Investigation,
        TreeNodeStatus::Lost,
        TreeNodeStatus::Aggregated,
        TreeNodeStatus::Reimbursed,
        TreeNodeStatus::ParentExited,
        TreeNodeStatus::Consolidated,
        TreeNodeStatus::WatchtowerExited,
        TreeNodeStatus::WatchtowerExitRecovered,
        TreeNodeStatus::Unknown,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, status)| node(Box::leak(format!("other-{i}").into_boxed_str()), status))
    .collect();

    let mut all = vec![available.clone(), returned.clone()];
    all.extend(others.iter().cloned());
    let (renewable, kept) = partition_renewable(all);

    assert_eq!(
        renewable.iter().map(|l| l.id.clone()).collect::<Vec<_>>(),
        vec![available.id, returned.id],
        "only a leaf that is or becomes spendable is worth a new timelock"
    );
    assert_eq!(
        kept.len(),
        others.len(),
        "the rest are kept, just not renewed"
    );
}

/// The service renews each of its leaves under the key derived from the
/// leaf's node id.
#[async_test_all]
async fn leaves_are_renewed_under_the_key_derived_from_their_node_id() {
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
        recorded.lock().unwrap().extend(
            candidates
                .iter()
                .map(|c| (c.pedigree.leaf.id.clone(), c.signing_key.clone())),
        );
        renewal_refused(candidates)
    }));

    service
        .insert_leaves(vec![
            our_leaf_with_refund_sequence(&service, "due", 50).await,
            leaf_with_refund_sequence("fresh", 2_000),
        ])
        .await
        .unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (leaf_id, key) in seen.iter() {
        assert_eq!(key.derived_from, *leaf_id);
    }
}

/// A due leaf held under a key other than the one derived from its node id
/// is left as it arrived: the service never renews it under the wrong key.
#[async_test_all]
async fn a_due_leaf_held_under_another_key_is_left_alone() {
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let offered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&offered);
    service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
        recorded
            .lock()
            .unwrap()
            .extend(candidates.iter().map(|c| c.pedigree.leaf.id.to_string()));
        renew_in_place(candidates)
    }));
    let mut elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;
    set_refund_sequence(&mut elsewhere, 50);
    let ours = our_leaf_with_refund_sequence(&service, "ours", 50).await;

    let inserted = service
        .insert_leaves(vec![elsewhere.clone(), ours])
        .await
        .unwrap();

    assert_eq!(*offered.lock().unwrap(), ["ours"]);
    assert!(inserted.contains(&elsewhere));
}

/// What the timelock manager returns for a returned leaf the operators
/// renewed: its refunds one interval lower and the leaf available again.
fn decrement_returned(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
    candidates
        .into_iter()
        .map(|RenewalCandidate { mut pedigree, .. }| {
            set_refund_sequence(&mut pedigree.leaf, 1_900);
            pedigree.leaf.status = TreeNodeStatus::Available;
            pedigree
        })
        .collect()
}

async fn our_returned_leaf(service: &SynchronousTreeService, id: &str) -> TreeNode {
    let mut leaf = owned_leaf(service, id, Some("root"), TreeNodeStatus::Returned).await;
    set_refund_sequence(&mut leaf, 2_000);
    leaf
}

#[async_test_all]
async fn a_renewed_returned_leaf_counts_towards_the_balance() {
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    service.renew_stub = Some(Box::new(decrement_returned));

    let returned = our_returned_leaf(&service, "returned").await;
    service.insert_leaves(vec![returned.clone()]).await.unwrap();

    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(
        leaves.available.iter().map(|l| &l.id).collect::<Vec<_>>(),
        [&returned.id]
    );
    assert_eq!(
        service.get_available_balance().await.unwrap(),
        returned.value
    );
}

/// A returned leaf the operators would not renew is kept out of the balance
/// and of selection, and offered again on the next pass: they keep
/// reporting it returned until it is renewed.
#[async_test_all]
async fn a_returned_leaf_not_renewed_stays_unspendable_and_is_retried() {
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let offered = Arc::new(std::sync::Mutex::new(0));
    let recorded = Arc::clone(&offered);
    service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
        *recorded.lock().unwrap() += candidates.len();
        renewal_refused(candidates)
    }));

    let returned = our_returned_leaf(&service, "returned").await;
    for pass in 1..=2 {
        service.insert_leaves(vec![returned.clone()]).await.unwrap();
        assert_eq!(*offered.lock().unwrap(), pass);
    }

    let leaves = service.list_leaves().await.unwrap();
    assert!(leaves.available.is_empty());
    assert_eq!(
        leaves
            .not_available
            .iter()
            .map(|l| &l.id)
            .collect::<Vec<_>>(),
        [&returned.id]
    );
    assert_eq!(service.get_available_balance().await.unwrap(), 0);
    assert!(matches!(
        service
            .reserve_leaves_by_ids(
                std::slice::from_ref(&returned.id),
                ReservationPurpose::Payment
            )
            .await,
        Err(TreeServiceError::NonReservableLeaves)
    ));
}

#[async_test_all]
async fn renewing_a_leaf_signals_the_exit_state_changed() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
    service.renew_stub = Some(Box::new(reparent_onto_split));

    let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
    service.insert_leaves(vec![expiring]).await.unwrap();

    assert!(rx.has_changed().unwrap());
    // The chain the renewal rebuilt is the new split node alone, which stops
    // short of a root, so it is not stored: the leaf stays one the exit chain
    // resolver will fetch a whole chain for.
    assert_eq!(stored_chain(&service, "leaf").await, ["leaf"]);
}

#[async_test_all]
async fn a_due_leaf_signals_though_the_renewal_moves_it_nowhere() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
    // The ordinary renewal leaves a leaf where it is, so a signal cannot
    // wait on the tree changing shape around it.
    service.renew_stub = Some(Box::new(renew_in_place));

    let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
    service.insert_leaves(vec![expiring]).await.unwrap();

    assert!(rx.has_changed().unwrap());
}

#[async_test_all]
async fn a_due_leaf_the_operators_would_not_renew_stays_quiet() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
    // A refused renewal is not fatal: the leaf is kept as it arrived and
    // retried next pass. It stays due, so deciding the signal on what was due
    // would re-announce on every refresh for an exit state that never moved.
    service.renew_stub = Some(Box::new(renewal_refused));

    let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
    service.insert_leaves(vec![expiring]).await.unwrap();

    assert!(!rx.has_changed().unwrap());
}

#[async_test_all]
async fn a_leaf_not_due_stays_quiet_though_the_renewal_moves_it() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
    service.renew_stub = Some(Box::new(reparent_onto_split));

    let fresh = leaf_with_refund_sequence("leaf", 2_000);
    service.insert_leaves(vec![fresh]).await.unwrap();

    // The renewal left the leaf on the timelock it arrived with, so there is
    // nothing an export would hold differently. The rebuilt chain stops short
    // of a root either way, so it is not stored.
    assert_eq!(stored_chain(&service, "leaf").await, ["leaf"]);
    assert!(!rx.has_changed().unwrap());
}

#[async_test_all]
async fn inserting_leaves_without_a_renewal_does_not_signal() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

    let leaf = leaf_with_refund_sequence("leaf", 2_000);
    let inserted = service.insert_leaves(vec![leaf.clone()]).await.unwrap();

    assert_eq!(inserted, vec![leaf]);
    assert!(!rx.has_changed().unwrap());
}

/// A refund tx with no inputs is what the renewal check would read input 0 of.
fn malformed_leaf(id: &str) -> TreeNode {
    let mut leaf = leaf_with_refund_sequence(id, 2_000);
    leaf.refund_tx.as_mut().unwrap().input.clear();
    leaf
}

#[async_test_all]
async fn inserting_leaves_leaves_out_a_malformed_one() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let good = leaf_with_refund_sequence("good", 2_000);

    let inserted = service
        .insert_leaves(vec![malformed_leaf("malformed"), good.clone()])
        .await
        .unwrap();

    assert_eq!(inserted, vec![good.clone()]);
    assert_eq!(service.list_leaves().await.unwrap().available, vec![good]);
}

/// A reservation whose leaves a swap spent, with `outputs` as what the swap
/// returned.
async fn reservation_spent_by_a_swap(
    service: &SynchronousTreeService,
    outputs: &[u64],
) -> (LeavesReservation, RenewalOutcome) {
    let mut spent = leaf_with_refund_sequence("spent", 2_000);
    spent.value = outputs.iter().sum();
    service
        .state
        .add_leaves(std::slice::from_ref(&spent))
        .await
        .unwrap();
    let reservation = service
        .reserve_leaves_by_ids(&[spent.id], ReservationPurpose::Payment)
        .await
        .unwrap();
    let outputs = outputs
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let mut leaf = leaf_with_refund_sequence(&format!("output-{i}"), 2_000);
            leaf.value = *value;
            leaf
        })
        .collect();
    let outcome = RenewalOutcome {
        pedigrees: bare_pedigrees(outputs),
        any_renewal_landed: false,
    };
    (reservation, outcome)
}

#[async_test_all]
async fn swap_output_matching_the_target_is_reserved() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let (reservation, outcome) = reservation_spent_by_a_swap(&service, &[512, 256]).await;
    let target = TargetAmounts::new_amount_and_fee(512, None);

    let reserved = service
        .reserve_swap_output(&reservation.id, outcome, |leaves| {
            target_leaves(leaves, Some(&target))
        })
        .await
        .unwrap();

    assert_eq!(reserved.sum(), 512);
    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(leaves.available.iter().map(|l| l.value).sum::<u64>(), 256);
}

#[async_test_all]
async fn swap_output_no_selection_fits_is_released() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let mut added = service.subscribe_leaves_added();
    let (reservation, outcome) = reservation_spent_by_a_swap(&service, &[1_024, 1_024]).await;
    let target = TargetAmounts::new_amount_and_fee(600, None);

    let result = service
        .reserve_swap_output(&reservation.id, outcome, |leaves| {
            target_leaves(leaves, Some(&target))
        })
        .await;

    assert!(matches!(result, Err(TreeServiceError::UnselectableAmount)));
    let leaves = service.list_leaves().await.unwrap();
    assert!(leaves.reserved_for_payment.is_empty());
    assert_eq!(
        leaves.available.iter().map(|l| l.value).collect::<Vec<_>>(),
        vec![1_024, 1_024]
    );
    assert!(added.try_recv().is_ok(), "the outputs are announced");
}

#[async_test_all]
async fn finalizing_a_reservation_leaves_out_a_malformed_leaf() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let spent = leaf_with_refund_sequence("spent", 2_000);
    service
        .state
        .add_leaves(std::slice::from_ref(&spent))
        .await
        .unwrap();
    let reservation = service
        .reserve_leaves_by_ids(&[spent.id], ReservationPurpose::Swap)
        .await
        .unwrap();
    let change = leaf_with_refund_sequence("change", 2_000);

    service
        .finalize_reservation(
            reservation.id,
            Some(&[malformed_leaf("malformed"), change.clone()]),
        )
        .await
        .unwrap();

    assert_eq!(service.list_leaves().await.unwrap().available, vec![change]);
}

#[async_test_all]
async fn restore_leaves_leaves_out_a_malformed_leaf() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let mut malformed = owned_leaf(
        &service,
        "malformed",
        Some("root"),
        TreeNodeStatus::Available,
    )
    .await;
    malformed.node_tx.output.clear();

    service
        .restore_leaves(&bare_pedigrees(vec![malformed]))
        .await
        .unwrap();

    assert!(service.list_leaves().await.unwrap().available.is_empty());
}

/// A leaf this wallet owns: our signing share plus the operators' comes to its
/// verifying key, which is what the ownership check asks for.
async fn owned_leaf(
    service: &SynchronousTreeService,
    id: &str,
    parent: Option<&str>,
    status: TreeNodeStatus,
) -> TreeNode {
    let mut leaf = create_test_node_with_parent(id, parent, status);
    let ours = service
        .spark_signer
        .get_public_key_for_leaf(&leaf.id)
        .await
        .unwrap();
    leaf.verifying_public_key = ours.combine(&leaf.signing_keyshare.public_key).unwrap();
    leaf
}

/// Import is the one path whose leaves come from outside the SDK, and a
/// refresh will not check them later: it skips a leaf whose stored keys match
/// the ones reported, which an unchecked import satisfies by definition.
#[async_test_all]
async fn restore_leaves_keeps_only_the_leaves_this_wallet_owns() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let ours = owned_leaf(&service, "ours", Some("root"), TreeNodeStatus::Available).await;
    // Somebody else's: its verifying key is not our share plus the operators'.
    let theirs = create_test_node_with_parent("theirs", Some("root"), TreeNodeStatus::Available);

    service
        .restore_leaves(&[
            LeafPedigree {
                leaf: ours,
                ancestors: vec![root.clone()],
            },
            LeafPedigree {
                leaf: theirs,
                ancestors: vec![root],
            },
        ])
        .await
        .unwrap();

    let stored = service.list_leaves().await.unwrap();
    let ids: Vec<String> = stored
        .available
        .iter()
        .chain(&stored.not_available)
        .map(|l| l.id.to_string())
        .collect();
    assert_eq!(ids, vec!["ours".to_string()]);
}

/// Root-to-leaf ids of a stored chain.
async fn stored_chain(service: &SynchronousTreeService, leaf_id: &str) -> Vec<String> {
    let leaf_id = TreeNodeId::from_str(leaf_id).unwrap();
    let pedigrees = service
        .load_exit_chains(std::slice::from_ref(&leaf_id))
        .await
        .unwrap();
    let pedigree = pedigrees.first().expect("leaf is not stored");
    let mut ids: Vec<String> = pedigree
        .ancestors
        .iter()
        .rev()
        .map(|a| a.id.to_string())
        .collect();
    ids.push(pedigree.leaf.id.to_string());
    ids
}

#[async_test_all]
async fn restore_leaves_keeps_the_given_chain_of_every_leaf() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let mid = create_test_node_with_parent("mid", Some("root"), TreeNodeStatus::Splitted);
    let leaf_a = owned_leaf(&service, "leaf-a", Some("mid"), TreeNodeStatus::Available).await;
    let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;

    service
        .restore_leaves(&[LeafPedigree {
            leaf: leaf_a,
            ancestors: vec![mid, root.clone()],
        }])
        .await
        .unwrap();
    service
        .restore_leaves(&[LeafPedigree {
            leaf: leaf_b,
            ancestors: vec![root],
        }])
        .await
        .unwrap();

    assert_eq!(
        stored_chain(&service, "leaf-a").await,
        ["root", "mid", "leaf-a"]
    );
    assert_eq!(stored_chain(&service, "leaf-b").await, ["root", "leaf-b"]);
}

/// The coordinator is unroutable in `service_over`, so the cancel's check
/// fails every attempt.
#[async_test_all]
async fn a_cancel_the_coordinator_cannot_check_returns_every_leaf() {
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
    let service = service_over(Arc::clone(&store), None).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
    let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
    let ids = [leaf_a.id.clone(), leaf_b.id.clone()];
    service
        .restore_leaves(&[
            LeafPedigree {
                leaf: leaf_a,
                ancestors: vec![root.clone()],
            },
            LeafPedigree {
                leaf: leaf_b,
                ancestors: vec![root],
            },
        ])
        .await
        .unwrap();
    let reservation = store
        .try_reserve_leaves_by_ids(&ids, ReservationPurpose::Payment)
        .await
        .unwrap();

    service.cancel_reservation(reservation).await.unwrap();

    let leaves = service.list_leaves().await.unwrap();
    let mut ids: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
    ids.sort();
    assert_eq!(ids, ["leaf-a", "leaf-b"]);
    assert_eq!(service.get_available_balance().await.unwrap(), 2_000);
    assert_eq!(stored_chain(&service, "leaf-a").await, ["root", "leaf-a"]);
}

#[async_test_all]
async fn a_cancel_the_coordinator_cannot_check_leaves_out_a_leaf_a_refresh_changed() {
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
    let service = service_over(Arc::clone(&store), None).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
    let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
    let ids = [leaf_a.id.clone(), leaf_b.id.clone()];
    service
        .restore_leaves(&[
            LeafPedigree {
                leaf: leaf_a.clone(),
                ancestors: vec![root.clone()],
            },
            LeafPedigree {
                leaf: leaf_b.clone(),
                ancestors: vec![root],
            },
        ])
        .await
        .unwrap();
    let reservation = store
        .try_reserve_leaves_by_ids(&ids, ReservationPurpose::Payment)
        .await
        .unwrap();

    let mut leaf_a_locked = leaf_a;
    leaf_a_locked.status = TreeNodeStatus::TransferLocked;
    let refresh_started_at = store.now().await.unwrap();
    store
        .set_leaves(&[leaf_a_locked, leaf_b], &[], refresh_started_at)
        .await
        .unwrap();

    service.cancel_reservation(reservation).await.unwrap();

    let leaves = service.list_leaves().await.unwrap();
    let available: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
    assert_eq!(available, ["leaf-b"]);
    assert!(leaves.not_available.is_empty());
    assert_eq!(service.get_available_balance().await.unwrap(), 1_000);
}

#[async_test_all]
async fn a_cancel_the_coordinator_cannot_check_leaves_out_a_leaf_a_swap_spent() {
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
    let service = service_over(Arc::clone(&store), None).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
    let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
    let leaf_c = owned_leaf(&service, "leaf-c", Some("root"), TreeNodeStatus::Available).await;
    service
        .restore_leaves(&[
            LeafPedigree {
                leaf: leaf_a.clone(),
                ancestors: vec![root.clone()],
            },
            LeafPedigree {
                leaf: leaf_b.clone(),
                ancestors: vec![root.clone()],
            },
            LeafPedigree {
                leaf: leaf_c.clone(),
                ancestors: vec![root],
            },
        ])
        .await
        .unwrap();
    let payment = store
        .try_reserve_leaves_by_ids(&[leaf_a.id, leaf_b.id.clone()], ReservationPurpose::Payment)
        .await
        .unwrap();
    let swap = store
        .try_reserve_leaves_by_ids(&[leaf_c.id], ReservationPurpose::Swap)
        .await
        .unwrap();
    store
        .update_reservation(&swap.id, &[leaf_b], &[])
        .await
        .unwrap();
    store.finalize_reservation(&swap.id, None).await.unwrap();

    service.cancel_reservation(payment).await.unwrap();

    let leaves = service.list_leaves().await.unwrap();
    let available: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
    assert_eq!(available, ["leaf-a"]);
    assert_eq!(service.get_available_balance().await.unwrap(), 1_000);
}

#[async_test_all]
async fn a_chain_reaching_the_leaf_signals_when_stored() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    service
        .restore_leaves(&bare_pedigrees(vec![leaf.clone()]))
        .await
        .unwrap();
    // Nothing yet: the leaf went in with no chain, so it is no more exitable
    // offline than it was.
    assert!(!rx.has_changed().unwrap());

    service
        .store_exit_chains(&[LeafPedigree {
            leaf,
            ancestors: vec![root],
        }])
        .await
        .unwrap();

    assert!(rx.has_changed().unwrap());
}

#[async_test_all]
async fn a_chain_replayed_from_a_backup_does_not_signal() {
    let (tx, rx) = tokio::sync::watch::channel(());
    let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    let pedigree = LeafPedigree {
        leaf,
        ancestors: vec![root],
    };
    service
        .restore_leaves(std::slice::from_ref(&pedigree))
        .await
        .unwrap();
    service.restore_exit_chains(&[pedigree]).await.unwrap();

    assert!(!rx.has_changed().unwrap());
}

/// The refresh asks for the statuses a leaf we hold can be reported in, so a
/// leaf part-way through an exit keeps coming back instead of vanishing from
/// every operator at once. `TransferLocked` is deliberately not among them: a
/// leaf of ours in that status is one we are sending, and re-reading it would
/// undo the send.
#[test_all]
fn refresh_query_requests_held_leaf_statuses() {
    let owner = PublicKey::from_slice(&[2; 33]).unwrap();
    let req = query_nodes_request(
        &owner,
        None,
        false,
        Network::Mainnet,
        &PagingFilter::default(),
        held_leaf_statuses(),
    );
    assert_eq!(
        req.statuses,
        vec![
            ProtoTreeNodeStatus::Available as i32,
            ProtoTreeNodeStatus::OnChain as i32,
            ProtoTreeNodeStatus::Exited as i32,
            ProtoTreeNodeStatus::RenewLocked as i32,
            ProtoTreeNodeStatus::ParentExited as i32,
            ProtoTreeNodeStatus::WatchtowerExited as i32,
            ProtoTreeNodeStatus::WatchtowerExitRecovered as i32,
            ProtoTreeNodeStatus::Returned as i32,
        ]
    );
    assert!(
        !req.statuses
            .contains(&(ProtoTreeNodeStatus::TransferLocked as i32))
    );
    assert!(matches!(req.source, Some(Source::OwnerIdentityPubkey(_))));
}

#[test_all]
fn node_id_query_is_not_status_filtered() {
    let owner = PublicKey::from_slice(&[2; 33]).unwrap();
    let source = Source::NodeIds(TreeNodeIds {
        node_ids: vec!["n".to_string()],
    });
    let req = query_nodes_request(
        &owner,
        Some(source),
        false,
        Network::Mainnet,
        &PagingFilter::default(),
        vec![],
    );
    assert!(req.statuses.is_empty());
    assert!(matches!(req.source, Some(Source::NodeIds(_))));
}

#[test_all]
fn test_find_exact_single_match() {
    let leaves = create_test_leaves(&[8192, 4096, 2048, 1024]);

    // Should find an exact match
    let result = find_exact_single_match(&leaves, 4096);
    assert!(result.is_some());
    assert_eq!(result.unwrap().value, 4096);

    // Should not find a match
    let result = find_exact_single_match(&leaves, 7000);
    assert!(result.is_none());
}

#[test_all]
fn test_find_exact_multiple_match_simple_case() {
    let leaves = create_test_leaves(&[8192, 4096, 2048, 1024]);

    // Should find 4096 + 1024 = 5120
    let result = find_exact_multiple_match(&leaves, 5120);
    assert!(result.is_some());

    let selected = result.unwrap();
    let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
    assert_eq!(total, 5120);

    // Verify we're using the correct leaves (greedy picks largest first)
    let values: Vec<u64> = selected.iter().map(|leaf| leaf.value).collect();
    assert!(values.contains(&4096));
    assert!(values.contains(&1024));
}

#[test_all]
fn test_find_exact_multiple_match_complex_case() {
    let leaves = create_test_leaves(&[16384, 8192, 4096, 2048, 1024, 512]);

    // Should find a combination adding up to 12288 (8192 + 4096)
    let result = find_exact_multiple_match(&leaves, 12288);
    assert!(result.is_some());

    let selected = result.unwrap();
    let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
    assert_eq!(total, 12288);
}

#[test_all]
fn test_find_exact_multiple_match_edge_cases() {
    // Empty leaves
    let leaves = Vec::<TreeNode>::new();
    assert!(find_exact_multiple_match(&leaves, 1024).is_none());

    // Zero target
    let leaves = create_test_leaves(&[1024, 512]);
    assert_eq!(find_exact_multiple_match(&leaves, 0).unwrap().len(), 0);

    // Impossible combination (greedy picks 8192, remaining=1808, can't make it)
    let leaves = create_test_leaves(&[8192, 4096, 2048]);
    assert!(find_exact_multiple_match(&leaves, 10000).is_none());

    // Target equals single leaf value
    let leaves = create_test_leaves(&[8192, 4096, 2048]);
    let result = find_exact_multiple_match(&leaves, 4096);
    assert!(result.is_some());
    let result = result.unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].value, 4096);
}

#[test_all]
fn test_find_exact_multiple_match_large_values() {
    // Test with larger power-of-two values to ensure our algorithm scales properly
    let leaves = create_test_leaves(&[
        134_217_728, // 2^27
        67_108_864,  // 2^26
        33_554_432,  // 2^25
        16_777_216,  // 2^24
        8_388_608,   // 2^23
    ]);

    // Should find a combination adding up to 100_663_296 (2^26 + 2^25)
    let result = find_exact_multiple_match(&leaves, 100_663_296);
    assert!(result.is_some());

    let selected = result.unwrap();
    let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
    assert_eq!(total, 100_663_296);
}

#[test_all]
fn test_greedy_with_non_power_of_two_success() {
    // [3000, 2048, 1024] targeting 3072
    // Pass 1: picks 3000, remaining=72, can't find → fails
    // Pass 2: filters to [2048, 1024], picks 2048, remaining=1024, picks 1024 → success!
    let leaves = create_test_leaves(&[3000, 2048, 1024]);

    let result = find_exact_multiple_match(&leaves, 3072);
    assert!(result.is_some());

    let selected = result.unwrap();
    let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
    assert_eq!(total, 3072);

    // Verify we selected the power-of-two leaves, not the odd one
    let values: Vec<u64> = selected.iter().map(|leaf| leaf.value).collect();
    assert!(values.contains(&2048));
    assert!(values.contains(&1024));
    assert!(!values.contains(&3000));
}

#[test_all]
fn test_greedy_with_non_power_of_two_failure() {
    // [3000, 2048, 1024] targeting 3080
    // Pass 1: picks 3000, remaining=80, can't find → fails
    // Pass 2: filters to [2048, 1024], picks 2048, remaining=1032, can't find → returns None
    let leaves = create_test_leaves(&[3000, 2048, 1024]);

    let result = find_exact_multiple_match(&leaves, 3080);
    assert!(result.is_none());
}

/// A leaf held under a key other than the one derived from its node id, the
/// key the service signs with.
async fn leaf_held_elsewhere(service: &SynchronousTreeService, id: &str) -> TreeNode {
    let mut leaf = create_test_node_with_parent(id, Some("root"), TreeNodeStatus::Available);
    let elsewhere = service
        .spark_signer
        .get_public_key_for_leaf(&TreeNodeId::generate())
        .await
        .unwrap();
    leaf.verifying_public_key = elsewhere
        .combine(&leaf.signing_keyshare.public_key)
        .unwrap();
    set_refund_sequence(&mut leaf, 2_000);
    leaf
}

/// The service sends a leaf under the key derived from its node id only
/// once it has checked the leaf is held under that key.
#[async_test_all]
async fn leaves_are_sent_only_under_the_key_they_are_held_under() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let ours = owned_leaf(&service, "ours", Some("root"), TreeNodeStatus::Available).await;
    let elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;

    let tweaks = service.leaves_to_send(vec![ours.clone()]).await.unwrap();
    assert_eq!(tweaks.len(), 1);
    assert_eq!(tweaks[0].node, ours);
    assert_eq!(tweaks[0].signing_key.derived_from, ours.id);

    let refused = service.leaves_to_send(vec![ours, elsewhere]).await;
    assert!(
        matches!(&refused, Err(TreeServiceError::Generic(message)) if message.contains("elsewhere")),
        "{refused:?}"
    );
}

/// A payment that needs a swap refuses a leaf held under another key before
/// asking the service provider for anything.
#[async_test_all]
async fn a_swap_refuses_a_leaf_held_under_another_key() {
    let store = Arc::new(InMemoryTreeStore::new());
    let service = service_over(Arc::clone(&store) as Arc<dyn TreeStore>, None).await;
    let elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;
    store.add_leaves(&[elsewhere]).await.unwrap();

    let result = service
        .select_leaves(
            Some(&TargetAmounts::new_amount_and_fee(600, None)),
            ReservationPurpose::Payment,
            SelectLeavesOptions::no_wait(),
        )
        .await;

    assert!(
        matches!(&result, Err(TreeServiceError::Generic(message))
            if message.contains("not held under the key derived from its node id")),
        "{result:?}"
    );
}

/// A service holding available leaves of its own of `values`.
async fn holding(values: &[u64]) -> (SynchronousTreeService, Vec<TreeNode>) {
    let store = Arc::new(InMemoryTreeStore::new());
    let service = service_over(Arc::clone(&store) as Arc<dyn TreeStore>, None).await;
    let mut leaves = Vec::new();
    for (i, value) in values.iter().enumerate() {
        let mut leaf = our_leaf_with_refund_sequence(&service, &format!("leaf{i}"), 2_000).await;
        leaf.value = *value;
        leaves.push(leaf);
    }
    store.add_leaves(&leaves).await.unwrap();
    (service, leaves)
}

fn sorted_ids(leaves: &[TreeNode]) -> Vec<TreeNodeId> {
    let mut ids: Vec<TreeNodeId> = leaves.iter().map(|l| l.id.clone()).collect();
    ids.sort_by_key(ToString::to_string);
    ids
}

/// Whether every reservation has been released. Releasing checks the
/// leaves with the coordinator, which is unreachable here, so they leave
/// the pool until a refresh rather than turn available.
async fn nothing_reserved(service: &SynchronousTreeService) -> bool {
    let leaves = service.list_leaves().await.unwrap();
    leaves.reserved_for_payment.is_empty() && leaves.reserved_for_swap.is_empty()
}

#[async_test_all]
async fn leaves_already_split_into_the_amounts_are_reserved_as_they_are() {
    let (service, leaves) = holding(&[1_000, 500, 250]).await;

    // Any swap fails against the unroutable operators, so success means
    // none was asked for.
    let reservation = service
        .select_leaves_for_amounts(
            &[250, 1_500],
            ReservationPurpose::Payment,
            SelectLeavesOptions::no_wait(),
        )
        .await
        .unwrap();

    assert_eq!(sorted_ids(&reservation.leaves), sorted_ids(&leaves));
}

#[async_test_all]
async fn only_the_leaves_the_amounts_need_are_reserved() {
    let (service, leaves) = holding(&[1_000, 500, 250]).await;

    let reservation = service
        .select_leaves_for_amounts(
            &[250, 500],
            ReservationPurpose::Payment,
            SelectLeavesOptions::no_wait(),
        )
        .await
        .unwrap();

    assert_eq!(sorted_ids(&reservation.leaves), sorted_ids(&leaves[1..]));
    let available = service.list_leaves().await.unwrap().available;
    assert_eq!(sorted_ids(&available), sorted_ids(&leaves[..1]));
}

#[async_test_all]
async fn amounts_a_reservation_for_their_total_would_not_split_are_found_among_all_leaves() {
    let (service, leaves) =
        holding(&[8_192, 1_024, 512, 256, 128, 64, 32, 16, 16, 8, 8, 4, 2, 2]).await;

    let reservation = service
        .select_leaves_for_amounts(
            &[10_000, 170, 30],
            ReservationPurpose::Payment,
            SelectLeavesOptions::no_wait(),
        )
        .await
        .unwrap();

    let reserved: u64 = reservation.leaves.iter().map(|l| l.value).sum();
    assert_eq!(reserved, 10_200);
    let available = service.list_leaves().await.unwrap().available;
    assert_eq!(available.len() + reservation.leaves.len(), leaves.len());
}

#[async_test_all]
async fn leaves_that_need_a_swap_are_released_when_it_fails() {
    let (service, _) = holding(&[1_000, 500, 250]).await;

    let result = service
        .select_leaves_for_amounts(
            &[600, 1_150],
            ReservationPurpose::Payment,
            SelectLeavesOptions::no_wait(),
        )
        .await;

    assert!(result.is_err(), "{result:?}");
    assert!(nothing_reserved(&service).await);
}

async fn package_for(values: &[u64], amounts: &[u64]) -> (LeafSelection, Vec<TreeNode>) {
    let (service, leaves) = holding(values).await;
    let selection = service
        .select_leaves_for_package_by_amounts(amounts)
        .await
        .unwrap();
    (selection, leaves)
}

#[async_test_all]
async fn a_package_is_funded_by_one_leaf_per_amount_among_change() {
    let (selection, leaves) = package_for(&[10_000, 30, 4_096], &[10_000, 30]).await;

    let LeafSelection::Exact(selected) = selection else {
        panic!("expected leaves funding the amounts as they are");
    };
    assert_eq!(sorted_ids(&selected), sorted_ids(&leaves[..2]));
}

#[async_test_all]
async fn a_package_is_funded_by_each_amounts_pieces_among_change() {
    let pieces = [8_192, 1_024, 512, 256, 16, 16, 8, 4, 2];
    let (selection, leaves) =
        package_for(&[&pieces[..], &[4_096, 64]].concat(), &[10_000, 30]).await;

    let LeafSelection::Exact(selected) = selection else {
        panic!("expected leaves funding the amounts as they are");
    };
    assert_eq!(sorted_ids(&selected), sorted_ids(&leaves[..pieces.len()]));
}

#[async_test_all]
async fn a_package_whose_leaves_cannot_be_split_needs_a_swap() {
    let (selection, _) = package_for(&[16_384], &[10_000, 30]).await;

    assert!(matches!(selection, LeafSelection::SwapNeeded(leaves) if leaves.len() == 1));
}
