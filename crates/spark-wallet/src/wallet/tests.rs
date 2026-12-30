use super::*;

use std::cell::Cell;

use bitcoin::{OutPoint, ScriptBuf, secp256k1::SecretKey};
use frost_secp256k1_tr::Identifier;
use futures::FutureExt;
use spark::{
    Network,
    operator::{OperatorConfig, OperatorPoolConfig},
    services::TransferStatus,
    signer::{DefaultSigner, LeafSigningKey, SparkSignerAdapter},
    tree::{
        TreeNodeStatus,
        tests::{create_test_leaf_held_under, create_test_node_with_parent, create_test_tree_node},
    },
};

#[macros::test_all]
fn refunds_reject_silent_payment_addresses() {
    assert!(matches!(
        parse_refund_address(
            "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv",
            Network::Mainnet
        ),
        Err(SparkWalletError::SilentPaymentAddressNotSupported(
            "deposit refunds"
        ))
    ));
    assert!(
        parse_refund_address(
            "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080",
            Network::Regtest
        )
        .is_ok()
    );
}

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Address no operator or SSP answers on, so a test that accidentally leaves
/// local storage fails instead of reaching a real deployment.
const UNROUTABLE: &str = "http://127.0.0.1:1";

/// A wallet whose only reachable dependency is `tree_store`. Every wallet
/// built here derives from the same seed, so they share one identity and one
/// exit state.
async fn wallet_over(tree_store: Arc<dyn TreeStore>) -> SparkWallet {
    let spark_signer: Arc<dyn SparkSigner> = Arc::new(SparkSignerAdapter::new(Arc::new(
        DefaultSigner::new(&[7u8; 32], Network::Regtest).unwrap(),
    )));
    let identity_public_key = spark_signer.get_identity_public_key().await.unwrap();

    let mut config = SparkWalletConfig::default_config(Network::Regtest);
    config.operator_pool = OperatorPoolConfig::new(
        0,
        vec![OperatorConfig {
            id: 0,
            identifier: Identifier::try_from(1u16).unwrap(),
            address: UNROUTABLE.to_string(),
            ca_cert: None,
            identity_public_key,
            user_agent: None,
        }],
    )
    .unwrap();
    config.split_secret_threshold = 1;
    config.service_provider_config.base_url = UNROUTABLE.to_string();
    config.leaf_auto_optimize_enabled = false;

    SparkWallet::new(
        config,
        spark_signer,
        Arc::new(InMemorySessionStore::default()),
        tree_store,
        Arc::new(InMemoryTokenOutputStore::default()),
        Arc::new(DefaultConnectionManager::new()),
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap()
}

/// Root-to-leaf ids of every pedigree, for comparing two exit states.
fn chain_ids(pedigrees: &[LeafPedigree]) -> Vec<Vec<String>> {
    pedigrees
        .iter()
        .map(|pedigree| {
            let mut ids: Vec<String> = pedigree
                .ancestors
                .iter()
                .rev()
                .map(|a| a.id.to_string())
                .collect();
            ids.push(pedigree.leaf.id.to_string());
            ids
        })
        .collect()
}

async fn stored_leaf_ids(store: &dyn TreeStore) -> Vec<String> {
    let mut ids: Vec<String> = store
        .get_leaves()
        .await
        .unwrap()
        .available
        .iter()
        .map(|leaf| leaf.id.to_string())
        .collect();
    ids.sort();
    ids
}

/// Ids of the stored leaves the operators no longer report, a flag the
/// store keeps on the leaf row itself.
async fn missing_from_operators_ids(store: &dyn TreeStore) -> Vec<String> {
    let mut ids: Vec<String> = store
        .get_leaves()
        .await
        .unwrap()
        .available_missing_from_operators
        .iter()
        .map(|leaf| leaf.id.to_string())
        .collect();
    ids.sort();
    ids
}

/// Root-to-leaf ids of one stored leaf's chain, so a test with more than one
/// leaf does not depend on the order they come back in.
async fn stored_chain(store: &dyn TreeStore, leaf_id: &str) -> Vec<String> {
    let leaf_id = TreeNodeId::from_str(leaf_id).unwrap();
    let pedigrees = store
        .get_exit_chains(std::slice::from_ref(&leaf_id))
        .await
        .unwrap();
    chain_ids(&pedigrees).into_iter().next().unwrap_or_default()
}

/// A pedigree this wallet owns: attributed to `owner`, and with a verifying
/// key our signing share and the operators' actually come to, which is what
/// the import checks.
async fn pedigree_owned_by(
    wallet: &SparkWallet,
    owner: PublicKey,
    mut leaf: TreeNode,
    ancestors: Vec<TreeNode>,
) -> LeafPedigree {
    leaf.owner_identity_public_key = Some(owner);
    if owner == wallet.get_identity_public_key() {
        let ours = wallet
            .spark_signer
            .get_public_key_for_leaf(&leaf.id)
            .await
            .unwrap();
        leaf.verifying_public_key = ours.combine(&leaf.signing_keyshare.public_key).unwrap();
    }
    LeafPedigree { leaf, ancestors }
}

/// Seeds a store the way the leaf lifecycle does: the leaves through
/// `add_leaves`, their chains through the ancestor-only write.
async fn seed_pedigrees(store: &dyn TreeStore, pedigrees: &[LeafPedigree]) {
    let leaves: Vec<TreeNode> = pedigrees.iter().map(|p| p.leaf.clone()).collect();
    store.add_leaves(&leaves).await.unwrap();
    let with_chains: Vec<LeafPedigree> = pedigrees
        .iter()
        .filter(|p| !p.ancestors.is_empty())
        .cloned()
        .collect();
    if !with_chains.is_empty() {
        store.store_ancestors(&with_chains).await.unwrap();
    }
}

fn refund_tx_at(lock_time: u32) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::from_consensus(lock_time),
        input: vec![TxIn::default()],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

/// A transaction spending `previous_output`, made unique by `tag` so no two
/// test nodes share a txid.
fn node_tx_spending(previous_output: OutPoint, tag: &str) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::from_bytes(tag.as_bytes().to_vec()),
        }],
    }
}

/// A parentless node, its `node_tx` spending the deposit that funded the
/// tree.
fn root_node(id: &str) -> TreeNode {
    let mut node = create_test_node_with_parent(id, None, TreeNodeStatus::Splitted);
    node.node_tx = node_tx_spending(OutPoint::null(), id);
    node
}

/// A node under `parent`, its `node_tx` spending the parent's, which is the
/// linkage an incoming chain has to show.
fn child_of(id: &str, parent: &TreeNode, status: TreeNodeStatus) -> TreeNode {
    let parent_id = parent.id.to_string();
    let mut node = create_test_node_with_parent(id, Some(parent_id.as_str()), status);
    node.node_tx = node_tx_spending(
        OutPoint {
            txid: parent.node_tx.compute_txid(),
            vout: 0,
        },
        id,
    );
    node
}

/// Marks `leaf` as this wallet's: attributed to our identity, and with a
/// verifying key our signing share and the operators' actually come to, which
/// is what the import checks.
async fn owned_by(wallet: &SparkWallet, mut leaf: TreeNode) -> TreeNode {
    leaf.owner_identity_public_key = Some(wallet.get_identity_public_key());
    let ours = wallet
        .spark_signer
        .get_public_key_for_leaf(&leaf.id)
        .await
        .unwrap();
    leaf.verifying_public_key = ours.combine(&leaf.signing_keyshare.public_key).unwrap();
    leaf
}

#[macros::async_test_all]
async fn import_exit_state_keeps_only_leaves_this_wallet_owns() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;

    let mine = owned_by(&wallet, create_test_tree_node("mine", 1_000)).await;
    let theirs = create_test_tree_node("theirs", 2_000);
    assert_ne!(
        theirs.owner_identity_public_key,
        Some(wallet.get_identity_public_key())
    );
    let mut unattributed = create_test_tree_node("unattributed", 3_000);
    unattributed.owner_identity_public_key = None;

    let pedigrees: Vec<LeafPedigree> = [mine, theirs, unattributed]
        .into_iter()
        .map(|leaf| LeafPedigree {
            leaf,
            ancestors: Vec::new(),
        })
        .collect();
    let outcome = wallet.import_exit_state(pedigrees).await.unwrap();

    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(outcome.skipped_foreign_leaves, 2);
    assert_eq!(outcome.skipped_chains, 0);
    assert_eq!(
        stored_leaf_ids(store.as_ref()).await,
        vec!["mine".to_string()]
    );
}

#[macros::async_test_all]
async fn import_exit_state_keeps_a_leaf_renewed_since_the_export() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    // The ordinary renewal rebuilds a leaf's transactions under the parent it
    // already had, so the chain either side of it is the same length and only
    // the leaf row differs.
    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let mut renewed = child_of("leaf", &mid, TreeNodeStatus::Available);
    renewed.refund_tx = Some(refund_tx_at(200));
    seed_pedigrees(
        &*store,
        &[pedigree_owned_by(
            &wallet,
            owner,
            renewed.clone(),
            vec![mid.clone(), root.clone()],
        )
        .await],
    )
    .await;

    let mut before_renewal = child_of("leaf", &mid, TreeNodeStatus::Available);
    before_renewal.refund_tx = Some(refund_tx_at(100));
    let outcome = wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, before_renewal, vec![mid, root]).await,
        ])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 0);
    assert_eq!(outcome.skipped_chains, 1);
    let export = wallet.export_exit_state().await.unwrap();
    assert_eq!(export.pedigrees[0].leaf.refund_tx, renewed.refund_tx);
}

#[macros::async_test_all]
async fn import_exit_state_keeps_a_stored_chain_that_backs_an_exit() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let leaf = child_of("leaf", &mid, TreeNodeStatus::Available);
    seed_pedigrees(
        &*store,
        &[pedigree_owned_by(&wallet, owner, leaf, vec![mid, root.clone()]).await],
    )
    .await;

    // Links its own leaf to a root and is longer, so length is all that
    // separates it from the stored chain.
    let parent = child_of("parent", &root, TreeNodeStatus::Splitted);
    let split = child_of("split", &parent, TreeNodeStatus::Splitted);
    let elsewhere = child_of("leaf", &split, TreeNodeStatus::Available);
    let outcome = wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, elsewhere, vec![split, parent, root]).await,
        ])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 0);
    assert_eq!(outcome.skipped_chains, 1);
    assert_eq!(
        stored_chain(store.as_ref(), "leaf").await,
        ["root".to_string(), "mid".to_string(), "leaf".to_string()]
    );
}

#[macros::async_test_all]
async fn import_exit_state_completes_a_chain_that_reaches_no_root() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    // Stops one node short of a root, so it cannot back an exit.
    let root = root_node("root");
    let gap = child_of("gap", &root, TreeNodeStatus::Splitted);
    let mid = child_of("mid", &gap, TreeNodeStatus::Splitted);
    let leaf = child_of("leaf", &mid, TreeNodeStatus::Available);
    seed_pedigrees(
        &*store,
        &[pedigree_owned_by(&wallet, owner, leaf.clone(), vec![mid.clone(), gap.clone()]).await],
    )
    .await;

    let complete = pedigree_owned_by(&wallet, owner, leaf, vec![mid, gap, root]).await;
    let outcome = wallet
        .import_exit_state(vec![complete.clone()])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(outcome.skipped_chains, 0);
    let expected = vec![
        "root".to_string(),
        "gap".to_string(),
        "mid".to_string(),
        "leaf".to_string(),
    ];
    assert_eq!(stored_chain(store.as_ref(), "leaf").await, expected);

    // The same state again: the stored chain now backs an exit, so it stands.
    let outcome = wallet.import_exit_state(vec![complete]).await.unwrap();
    assert_eq!(outcome.imported_leaves, 0);
    assert_eq!(outcome.skipped_chains, 1);
    assert_eq!(stored_chain(store.as_ref(), "leaf").await, expected);
}

/// A leaf the wallet does not hold, on a chain that disagrees with a node it
/// knows through a different leaf. Ancestors are shared, so an entry can
/// contradict the wallet without naming anything the wallet holds as a leaf.
/// None of the entry is trusted on the strength of that, so the leaf is not
/// restored at all, which is a different outcome from keeping a leaf and
/// leaving its chain and is counted apart from it.
#[macros::async_test_all]
async fn import_exit_state_drops_a_leaf_conflicting_on_a_shared_ancestor() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    // The wallet learns `mid` as leaf-b's ancestor. leaf-a it never holds.
    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let leaf_b = child_of("leaf-b", &mid, TreeNodeStatus::Available);
    seed_pedigrees(
        &*store,
        &[pedigree_owned_by(&wallet, owner, leaf_b, vec![mid.clone(), root.clone()]).await],
    )
    .await;

    // Same node, different value. A node's value is fixed for its lifetime,
    // so this cannot be a later state of `mid`: one of the copies is wrong.
    let mut conflicting_mid = mid.clone();
    conflicting_mid.value += 1;
    let leaf_a = child_of("leaf-a", &mid, TreeNodeStatus::Available);
    let outcome = wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, leaf_a, vec![conflicting_mid, root]).await,
        ])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 0);
    assert_eq!(outcome.skipped_conflicting_leaves, 1);
    // Not a skipped chain: the leaf did not make it in either.
    assert_eq!(outcome.skipped_chains, 0);
    assert!(
        stored_chain(store.as_ref(), "leaf-a").await.is_empty(),
        "a leaf whose entry the import did not trust must not be stored"
    );
}

/// A leaf stored with a chain that stops short of a root, so what the import
/// does with an incoming chain turns on that chain alone. Returns the leaf
/// and the chain that would complete it, nearest first.
async fn store_leaf_short_of_a_root(
    store: &InMemoryTreeStore,
    wallet: &SparkWallet,
    owner: PublicKey,
) -> (TreeNode, Vec<TreeNode>) {
    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let leaf = child_of("leaf", &mid, TreeNodeStatus::Available);
    seed_pedigrees(
        store,
        &[pedigree_owned_by(wallet, owner, leaf.clone(), vec![mid.clone()]).await],
    )
    .await;
    (leaf, vec![mid, root])
}

/// Root-to-leaf ids of the chain [`store_leaf_short_of_a_root`] leaves
/// stored, which is what an import that takes nothing leaves behind.
fn chain_short_of_a_root() -> [String; 2] {
    ["mid".to_string(), "leaf".to_string()]
}

#[macros::async_test_all]
async fn import_exit_state_rejects_a_chain_that_revisits_a_node() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();
    store_leaf_short_of_a_root(store.as_ref(), &wallet, owner).await;

    // Each reaches a root along transactions that spend one another, and only
    // by revisiting an id: two nodes parenting each other, a node parenting
    // itself, and a walk back through the leaf's own id.
    let rooted_mid = root_node("mid");
    let looped = child_of("loop", &rooted_mid, TreeNodeStatus::Splitted);
    let mid_below_loop = child_of("mid", &looped, TreeNodeStatus::Splitted);
    let cycle = vec![mid_below_loop.clone(), looped, rooted_mid.clone()];

    let mid_below_mid = child_of("mid", &rooted_mid, TreeNodeStatus::Splitted);
    let self_parent = vec![mid_below_mid.clone(), rooted_mid.clone()];

    let leaf_as_ancestor = child_of("leaf", &rooted_mid, TreeNodeStatus::Splitted);
    let via_leaf = vec![leaf_as_ancestor.clone(), rooted_mid];

    for (parent, ancestors) in [
        (mid_below_loop, cycle),
        (mid_below_mid, self_parent),
        (leaf_as_ancestor, via_leaf),
    ] {
        let cyclic_leaf = child_of("leaf", &parent, TreeNodeStatus::Available);
        let outcome = wallet
            .import_exit_state(vec![
                pedigree_owned_by(&wallet, owner, cyclic_leaf, ancestors).await,
            ])
            .await
            .unwrap();

        assert_eq!(outcome.imported_leaves, 0);
        assert_eq!(outcome.skipped_chains, 1);
        assert_eq!(
            stored_chain(store.as_ref(), "leaf").await,
            chain_short_of_a_root()
        );
    }
}

#[macros::async_test_all]
async fn import_exit_state_rejects_a_chain_of_unrelated_transactions() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();
    let (leaf, chain) = store_leaf_short_of_a_root(store.as_ref(), &wallet, owner).await;

    // Names the right parents all the way to a root, but the leaf's
    // transaction spends elsewhere, so broadcasting the chain exits nothing.
    let stranger = root_node("stranger");
    let mut adrift = leaf;
    adrift.node_tx = node_tx_spending(
        OutPoint {
            txid: stranger.node_tx.compute_txid(),
            vout: 0,
        },
        "leaf",
    );

    let outcome = wallet
        .import_exit_state(vec![pedigree_owned_by(&wallet, owner, adrift, chain).await])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 0);
    assert_eq!(outcome.skipped_chains, 1);
    assert_eq!(
        stored_chain(store.as_ref(), "leaf").await,
        chain_short_of_a_root()
    );
}

#[macros::async_test_all]
async fn import_exit_state_rejects_a_node_the_wallet_knows_otherwise() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();
    let (leaf, chain) = store_leaf_short_of_a_root(store.as_ref(), &wallet, owner).await;

    let stranger_key = PublicKey::from_slice(&[2; 33]).unwrap();
    assert_ne!(stranger_key, leaf.verifying_public_key);
    let mut richer_chain = chain.clone();
    richer_chain[0].value = leaf.value + 1;
    // Rekeyed after the fixture, which otherwise gives every leaf a verifying
    // key this wallet can prove.
    let mut rekeyed = pedigree_owned_by(&wallet, owner, leaf.clone(), chain.clone()).await;
    rekeyed.leaf.verifying_public_key = stranger_key;

    for pedigree in [
        pedigree_owned_by(&wallet, owner, leaf.clone(), richer_chain).await,
        rekeyed,
    ] {
        let outcome = wallet.import_exit_state(vec![pedigree]).await.unwrap();

        assert_eq!(outcome.imported_leaves, 0);
        assert_eq!(outcome.skipped_chains, 1);
        assert_eq!(
            stored_chain(store.as_ref(), "leaf").await,
            chain_short_of_a_root()
        );
    }

    // The same chain, agreeing with what is stored, is taken.
    let outcome = wallet
        .import_exit_state(vec![pedigree_owned_by(&wallet, owner, leaf, chain).await])
        .await
        .unwrap();
    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(
        stored_chain(store.as_ref(), "leaf").await,
        ["root".to_string(), "mid".to_string(), "leaf".to_string()]
    );
}

#[macros::async_test_all]
async fn import_exit_state_considers_a_leaf_named_twice_once() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();
    let (held, chain) = store_leaf_short_of_a_root(store.as_ref(), &wallet, owner).await;

    // A second entry for the same id, on a chain of its own. Weighing the two
    // entries apart would pair one's leaf with the other's chain.
    let other_root = root_node("other-root");
    let other_mid = child_of("mid", &other_root, TreeNodeStatus::Splitted);
    let mut other_leaf = child_of("leaf", &other_mid, TreeNodeStatus::Available);
    other_leaf.refund_tx = Some(refund_tx_at(200));

    let outcome = wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, held.clone(), chain).await,
            pedigree_owned_by(&wallet, owner, other_leaf, vec![other_mid, other_root]).await,
        ])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(outcome.skipped_chains, 1);
    assert_eq!(
        stored_chain(store.as_ref(), "leaf").await,
        ["root".to_string(), "mid".to_string(), "leaf".to_string()]
    );
    let export = wallet.export_exit_state().await.unwrap();
    assert_eq!(export.pedigrees[0].leaf.refund_tx, held.refund_tx);
}

#[macros::async_test_all]
async fn import_exit_state_restores_a_leaf_spent_since_the_export() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    let root = root_node("root");
    let leaf = child_of("leaf", &root, TreeNodeStatus::Available);
    let pedigree = pedigree_owned_by(&wallet, owner, leaf.clone(), vec![root]).await;
    seed_pedigrees(&*store, std::slice::from_ref(&pedigree)).await;
    let reservation = store
        .try_reserve_leaves_by_ids(std::slice::from_ref(&leaf.id), ReservationPurpose::Payment)
        .await
        .unwrap();
    store
        .finalize_reservation(&reservation.id, None)
        .await
        .unwrap();
    assert!(stored_leaf_ids(store.as_ref()).await.is_empty());

    // The store keeps no record a caller can ask about a spent leaf, so the
    // leaf comes back and stays until a refresh reconciles it.
    let outcome = wallet.import_exit_state(vec![pedigree]).await.unwrap();

    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(outcome.skipped_chains, 0);
    assert_eq!(
        stored_leaf_ids(store.as_ref()).await,
        vec!["leaf".to_string()]
    );
}

#[macros::async_test_all]
async fn import_exit_state_keeps_the_operator_mark_of_a_leaf_it_leaves_alone() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    let root = root_node("root");
    let kept_mid = child_of("kept-mid", &root, TreeNodeStatus::Splitted);
    let kept = child_of("kept", &kept_mid, TreeNodeStatus::Available);
    let chained_mid = child_of("chained-mid", &root, TreeNodeStatus::Splitted);
    let chained = child_of("chained", &chained_mid, TreeNodeStatus::Available);
    let rewritten_mid = child_of("rewritten-mid", &root, TreeNodeStatus::Splitted);
    let rewritten = child_of("rewritten", &rewritten_mid, TreeNodeStatus::Available);
    // The operators stopped reporting all three, which the store records on
    // the leaf row itself.
    let missing = [
        pedigree_owned_by(&wallet, owner, kept.clone(), vec![kept_mid, root.clone()]).await,
        pedigree_owned_by(&wallet, owner, chained.clone(), vec![chained_mid.clone()]).await,
        pedigree_owned_by(
            &wallet,
            owner,
            rewritten.clone(),
            vec![rewritten_mid.clone()],
        )
        .await,
    ];
    let missing_leaves: Vec<TreeNode> = missing.iter().map(|p| p.leaf.clone()).collect();
    let refresh_started_at = store.now().await.unwrap();
    store
        .set_leaves(&[], &missing_leaves, refresh_started_at)
        .await
        .unwrap();
    store.store_ancestors(&missing).await.unwrap();

    let mut renewed = rewritten;
    renewed.refund_tx = Some(refund_tx_at(200));
    wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, kept, vec![root.clone()]).await,
            pedigree_owned_by(&wallet, owner, chained, vec![chained_mid, root.clone()]).await,
            pedigree_owned_by(&wallet, owner, renewed, vec![rewritten_mid, root]).await,
        ])
        .await
        .unwrap();

    // Only the leaf whose row was replaced loses the mark: writing a row is
    // the store's own way of saying the operators reported the leaf.
    assert_eq!(
        missing_from_operators_ids(store.as_ref()).await,
        ["chained".to_string(), "kept".to_string()]
    );
    assert_eq!(
        stored_leaf_ids(store.as_ref()).await,
        vec!["rewritten".to_string()]
    );
}

#[macros::async_test_all]
async fn import_exit_state_takes_a_leaf_it_does_not_hold() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let owner = wallet.get_identity_public_key();

    // Reaches no root, so the leaf goes in for the chain resolver to
    // complete rather than with a chain that cannot back an exit.
    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let leaf = child_of("leaf", &mid, TreeNodeStatus::Available);
    let outcome = wallet
        .import_exit_state(vec![
            pedigree_owned_by(&wallet, owner, leaf, vec![mid]).await,
        ])
        .await
        .unwrap();

    assert_eq!(outcome.imported_leaves, 1);
    assert_eq!(outcome.skipped_chains, 1);
    assert_eq!(
        stored_leaf_ids(store.as_ref()).await,
        vec!["leaf".to_string()]
    );
    let export = wallet.export_exit_state().await.unwrap();
    assert_eq!(chain_ids(&export.pedigrees), vec![vec!["leaf".to_string()]]);
}

#[macros::async_test_all]
async fn exported_exit_state_restores_into_an_empty_store() {
    let source_store = Arc::new(InMemoryTreeStore::new());
    let source = wallet_over(Arc::clone(&source_store) as Arc<dyn TreeStore>).await;
    let owner = source.get_identity_public_key();

    let root = root_node("root");
    let mid = child_of("mid", &root, TreeNodeStatus::Splitted);
    let leaf_a = child_of("leaf-a", &mid, TreeNodeStatus::Available);
    let leaf_b = child_of("leaf-b", &root, TreeNodeStatus::Available);
    seed_pedigrees(
        &*source_store,
        &[
            pedigree_owned_by(&source, owner, leaf_a, vec![mid, root.clone()]).await,
            pedigree_owned_by(&source, owner, leaf_b, vec![root]).await,
        ],
    )
    .await;

    let export = source.export_exit_state().await.unwrap();
    assert_eq!(
        chain_ids(&export.pedigrees),
        vec![
            vec!["root".to_string(), "mid".to_string(), "leaf-a".to_string()],
            vec!["root".to_string(), "leaf-b".to_string()],
        ]
    );

    let restored_store = Arc::new(InMemoryTreeStore::new());
    let restored = wallet_over(Arc::clone(&restored_store) as Arc<dyn TreeStore>).await;
    let outcome = restored
        .import_exit_state(export.pedigrees.clone())
        .await
        .unwrap();
    assert_eq!(outcome.imported_leaves, 2);
    assert_eq!(outcome.skipped_foreign_leaves, 0);
    assert_eq!(outcome.skipped_chains, 0);

    let reexport = restored.export_exit_state().await.unwrap();
    assert_eq!(chain_ids(&reexport.pedigrees), chain_ids(&export.pedigrees));
}

/// A leaf whose exit finished (swept, or stopped with no refund) is left out
/// under either filter, and one with a refund still to sweep is kept. Under
/// `ProfitableOnly` an exited leaf whose chain could not be read is left out
/// too, while an available one is kept.
#[test]
fn exit_context_drops_finished_leaves() {
    use spark::services::{ExitRefund, ExitRefundState};

    let id = |s: &str| TreeNodeId::from_str(s).unwrap();
    let nodes = [
        ("swept", TreeNodeStatus::Exited),
        ("stopped", TreeNodeStatus::Available),
        ("adopted", TreeNodeStatus::Exited),
        ("unread_exited", TreeNodeStatus::Exited),
        ("unread_available", TreeNodeStatus::Available),
    ]
    .map(|(leaf_id, status)| create_test_node_with_parent(leaf_id, None, status));
    let leaf_ids: Vec<TreeNodeId> = nodes.iter().map(|node| node.id.clone()).collect();
    let tree_nodes: HashMap<TreeNodeId, TreeNode> = nodes
        .into_iter()
        .map(|node| (node.id.clone(), node))
        .collect();
    let on_chain = ExitChainState {
        refunds: vec![
            ExitRefund {
                leaf_id: id("swept"),
                state: ExitRefundState::Swept,
            },
            ExitRefund {
                leaf_id: id("adopted"),
                state: ExitRefundState::OnChain {
                    tx: create_test_tree_node("refund", 0).node_tx,
                    vout: 0,
                    value: 1_000,
                    block_height: None,
                },
            },
        ],
        stopped_leaves: vec![id("stopped")],
        unverified_nodes: vec![id("unread_exited"), id("unread_available")],
        ..Default::default()
    };
    let kept = |filter| {
        let mut context = ExitContext {
            leaf_ids: leaf_ids.clone(),
            filter,
            tree_nodes: tree_nodes.clone(),
        };
        context.drop_finished_leaves(&on_chain);
        context.leaf_ids
    };

    assert_eq!(
        kept(UnilateralExitLeafFilter::ProfitableOnly),
        vec![id("adopted"), id("unread_available")]
    );
    assert_eq!(
        kept(UnilateralExitLeafFilter::All),
        vec![id("adopted"), id("unread_exited"), id("unread_available")]
    );
}

/// Builds an operator error carrying a structured `ErrorInfo` reason, the
/// way the operators populate `grpc-status-details-bin` on the wire.
fn error_with_reason(code: tonic::Code, reason: &str) -> OperatorRpcError {
    let details = tonic_types::ErrorDetails::with_error_info(reason, "spark", HashMap::new());
    let status = tonic::Status::with_error_details(code, "operator rejected", details);
    OperatorRpcError::Connection(Box::new(status))
}

#[test]
fn leaf_unavailable_error_matches_error_info_reason() {
    let err = error_with_reason(tonic::Code::FailedPrecondition, LEAF_UNAVAILABLE_REASON);
    assert!(is_leaf_unavailable_error(&err));
}

#[test]
fn leaf_unavailable_error_ignores_other_reasons() {
    // A different ErrorInfo reason on the same status code must not match.
    let err = error_with_reason(tonic::Code::FailedPrecondition, "INVALID_STATE");
    assert!(!is_leaf_unavailable_error(&err));
}

#[test]
fn leaf_unavailable_error_ignores_status_without_details() {
    // A status with no structured detail (just a message) is not a match:
    // detection no longer depends on the human-readable message text.
    let err = OperatorRpcError::Connection(Box::new(tonic::Status::new(
        tonic::Code::FailedPrecondition,
        "leaf is not available to transfer, status: CREATING",
    )));
    assert!(!is_leaf_unavailable_error(&err));
}

#[test]
fn backoff_retryable_covers_rate_limit_and_leaf_unavailable() {
    let rate_limited = OperatorRpcError::Connection(Box::new(tonic::Status::new(
        tonic::Code::ResourceExhausted,
        "rate limited",
    )));
    let leaf_unavailable =
        error_with_reason(tonic::Code::FailedPrecondition, LEAF_UNAVAILABLE_REASON);
    assert!(is_backoff_retryable_error(&rate_limited));
    assert!(is_backoff_retryable_error(&leaf_unavailable));

    // A terminal error is not retried.
    let terminal =
        OperatorRpcError::Connection(Box::new(tonic::Status::new(tonic::Code::Internal, "boom")));
    assert!(!is_backoff_retryable_error(&terminal));
}

#[macros::async_test_all]
async fn a_send_the_wallet_cannot_fund_fails_as_a_shortfall() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let receiver = SparkAddress::new(test_public_key(9), Network::Regtest, None);

    let result = wallet.transfer(1_000, &receiver, None).await;

    assert!(
        matches!(
            &result,
            Err(SparkWalletError::InsufficientFunds {
                token_identifier: None
            })
        ),
        "{result:?}"
    );
}

/// The operators keep the leaf of a swap that failed halfway locked, so the
/// balance no longer covers the send.
#[macros::async_test_all]
async fn a_send_whose_swap_failed_is_not_a_shortfall() {
    let store = Arc::new(InMemoryTreeStore::new());
    let wallet = wallet_over(Arc::clone(&store) as Arc<dyn TreeStore>).await;
    let held_key = wallet
        .spark_signer
        .get_public_key_for_leaf(&"leaf".parse().unwrap())
        .await
        .unwrap();
    let leaf = create_test_leaf_held_under("leaf", held_key);
    let locked = TreeNode {
        status: TreeNodeStatus::TransferLocked,
        ..leaf.clone()
    };
    store.add_leaves(&[leaf]).await.unwrap();
    let receiver = SparkAddress::new(test_public_key(9), Network::Regtest, None);

    let lock_once_reserved = async {
        while store
            .get_leaves()
            .await
            .unwrap()
            .reserved_for_payment
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        store.add_leaves(&[locked]).await.unwrap();
    };
    let (result, ()) =
        future::join(wallet.transfer(3_000, &receiver, None), lock_once_reserved).await;

    assert_eq!(store.get_available_balance().await.unwrap(), 0);
    assert!(
        matches!(
            &result,
            Err(SparkWalletError::TreeServiceError(
                spark::tree::TreeServiceError::ServiceError(ServiceError::ServiceConnectionError(
                    _
                ))
            ))
        ),
        "{result:?}"
    );
}

#[test]
fn missing_entity_error_matches_error_info_reason() {
    let err = error_with_reason(tonic::Code::NotFound, MISSING_ENTITY_REASON);
    assert!(is_missing_entity_error(&err));
}

#[test]
fn missing_entity_error_ignores_other_reasons() {
    let err = error_with_reason(tonic::Code::NotFound, "SOME_OTHER_REASON");
    assert!(!is_missing_entity_error(&err));
}

#[test]
fn missing_entity_is_not_a_leaf_selection_backoff_error() {
    // The refund retry is scoped to its own predicate: folding MISSING_ENTITY
    // into is_backoff_retryable_error would change the leaf-selection paths.
    let err = error_with_reason(tonic::Code::NotFound, MISSING_ENTITY_REASON);
    assert!(!is_backoff_retryable_error(&err));
}

/// A refund output is swept with the key its leaf was held under, which need
/// not derive from the leaf's node id: the refund pays to that key.
#[macros::async_test_all]
async fn a_refund_is_swept_with_the_key_its_leaf_was_held_under() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let secp = Secp256k1::new();
    let held_under = TreeNodeId::generate();
    let held_key = wallet
        .spark_signer
        .get_public_key_for_leaf(&held_under)
        .await
        .unwrap();
    let refund_address = Address::p2tr(
        &secp,
        held_key.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    );
    let refund = RefundOutput {
        outpoint: OutPoint::null(),
        leaf_id: "leaf".parse().unwrap(),
        value: 10_000,
        signing_key: LeafSigningKey {
            derived_from: held_under,
        },
    };

    let psbt = wallet
        .create_refund_sweep_transaction(vec![refund], Vec::new(), refund_address.clone(), 250)
        .await
        .unwrap();

    let prevout = psbt.inputs[0].witness_utxo.clone().unwrap();
    assert_eq!(prevout.script_pubkey, refund_address.script_pubkey());
    let witness = psbt.inputs[0].final_script_witness.clone().unwrap();
    let signature =
        bitcoin::secp256k1::schnorr::Signature::from_slice(&witness.to_vec()[0]).unwrap();
    let sighash =
        sighash_from_multi_input_tx(&psbt.unsigned_tx, 0, std::slice::from_ref(&prevout)).unwrap();
    let output_key =
        bitcoin::XOnlyPublicKey::from_slice(&prevout.script_pubkey.as_bytes()[2..]).unwrap();
    secp.verify_schnorr(
        &signature,
        &bitcoin::secp256k1::Message::from_digest(sighash.to_byte_array()),
        &output_key,
    )
    .expect("the sweep signs with the key the refund pays to");
}

#[macros::async_test_all]
async fn a_sweep_is_built_with_an_output_below_the_dust_limit() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let held_under = TreeNodeId::generate();
    let held_key = wallet
        .spark_signer
        .get_public_key_for_leaf(&held_under)
        .await
        .unwrap();
    let destination = Address::p2tr(
        &Secp256k1::new(),
        held_key.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    );
    let refund = RefundOutput {
        outpoint: OutPoint::null(),
        leaf_id: "leaf".parse().unwrap(),
        value: 200,
        signing_key: LeafSigningKey {
            derived_from: held_under,
        },
    };

    let psbt = wallet
        .create_refund_sweep_transaction(vec![refund], Vec::new(), destination.clone(), 250)
        .await
        .unwrap();

    let output = &psbt.unsigned_tx.output[0];
    assert!(output.value < destination.script_pubkey().minimal_non_dust());
}

#[macros::async_test_all]
async fn fulfill_amountless_sats_invoice_rejects_amount_above_u64() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let receiver_signer = SparkSignerAdapter::new(Arc::new(
        DefaultSigner::new(&[8u8; 32], Network::Regtest).unwrap(),
    ));
    let invoice = SparkAddress::new(
        receiver_signer.get_identity_public_key().await.unwrap(),
        Network::Regtest,
        Some(SparkInvoiceFields {
            id: uuid::Uuid::now_v7(),
            version: 1,
            memo: None,
            sender_public_key: None,
            expiry_time: None,
            payment_type: Some(SparkAddressPaymentType::SatsPayment(SatsPayment {
                amount: None,
            })),
        }),
    )
    .to_invoice_string(&receiver_signer)
    .await
    .unwrap();

    let result = wallet
        .fulfill_spark_invoice(&invoice, Some(u128::from(u64::MAX) + 1), None)
        .await;

    assert!(matches!(result, Err(SparkWalletError::ValidationError(_))));
}

async fn wallet_holding(leaves: &[TreeNode]) -> SparkWallet {
    let store = Arc::new(InMemoryTreeStore::new());
    store.add_leaves(leaves).await.unwrap();
    wallet_over(store as Arc<dyn TreeStore>).await
}

#[macros::async_test_all]
async fn an_exiting_selection_takes_only_the_leaves_whose_exit_started() {
    let reachable: Vec<TreeNode> = [
        TreeNodeStatus::OnChain,
        TreeNodeStatus::Exited,
        TreeNodeStatus::ParentExited,
    ]
    .into_iter()
    .map(|status| create_test_node_with_parent(&format!("{status:?}"), None, status))
    .collect();
    let others = [
        TreeNodeStatus::Available,
        TreeNodeStatus::RenewLocked,
        TreeNodeStatus::WatchtowerExited,
        TreeNodeStatus::WatchtowerExitRecovered,
    ]
    .into_iter()
    .map(|status| create_test_node_with_parent(&format!("{status:?}"), None, status));
    let wallet = wallet_holding(&reachable.iter().cloned().chain(others).collect::<Vec<_>>()).await;

    let (leaf_ids, filter) = wallet
        .resolve_leaf_selection(ExitLeafSelection::Exiting)
        .await
        .unwrap();

    let mut expected: Vec<TreeNodeId> = reachable.into_iter().map(|l| l.id).collect();
    expected.sort();
    assert_eq!(leaf_ids, expected);
    assert_eq!(filter, UnilateralExitLeafFilter::ProfitableOnly);
}

fn test_public_key(n: u8) -> PublicKey {
    SecretKey::from_slice(&[n; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

/// An incoming transfer that is not claimed yet.
fn claimable_transfer(transfer_type: TransferType, created_time: Option<u64>) -> Transfer {
    Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: test_public_key(1),
        receiver_identity_public_key: test_public_key(2),
        status: TransferStatus::SenderKeyTweaked,
        total_value: 1_000,
        expiry_time: None,
        leaves: Vec::new(),
        created_time,
        updated_time: None,
        transfer_type,
        spark_invoice: None,
        receivers: Vec::new(),
    }
}

fn claimable_transfers(count: usize) -> Vec<Transfer> {
    (0..count)
        .map(|_| claimable_transfer(TransferType::Transfer, None))
        .collect()
}

/// From the preimage swap on the operators hold the leaves of a send, so the
/// send keeps its transfer when the request for the SSP to pay failed.
#[macros::async_test_all]
async fn a_lightning_send_whose_ssp_request_failed_keeps_its_transfer() {
    use bitcoin::hashes::{Hash as _, sha256};

    let wallet = wallet_holding(&[]).await;
    let transfer = Transfer {
        status: TransferStatus::SenderKeyTweakPending,
        transfer_type: TransferType::PreimageSwap,
        ..claimable_transfers(1).remove(0)
    };
    let transfer_id = transfer.id.clone();

    let result = wallet
        .finalize_pay_lightning(PayLightningResult {
            transfer,
            lightning_send_payment: None,
            payment_hash: sha256::Hash::hash(b"preimage"),
        })
        .unwrap();

    assert!(matches!(result.route, LightningSendRoute::SspRequestFailed));
    assert_eq!(result.transfer.id, transfer_id);
    let preimage_request = result.transfer.htlc_preimage_request.unwrap();
    assert_eq!(
        preimage_request.status,
        PreimageRequestStatus::WaitingForPreimage
    );
}

/// What a lookup that finds no extra details returns for `transfers`.
fn looked_up(transfers: Vec<Transfer>) -> PagingResult<WalletTransfer> {
    PagingResult::complete(transfers).map(|transfer| {
        WalletTransfer::from_transfer(transfer, None, None, test_public_key(2), test_public_key(3))
    })
}

#[macros::async_test_all]
async fn transfer_details_are_looked_up_while_the_claims_run() {
    let transfers = claimable_transfers(2);
    let claimed_id = transfers[0].id.clone();
    let (claims_started, wait_for_claims) = tokio::sync::oneshot::channel();
    let (lookup_started, wait_for_lookup) = tokio::sync::oneshot::channel();

    // Each side finishes only after the other has started.
    let claims = async {
        claims_started.send(()).unwrap();
        wait_for_lookup.await.unwrap();
        HashSet::from([claimed_id.clone()])
    };
    let channels = Cell::new(Some((lookup_started, wait_for_claims)));
    let look_up = |transfers| {
        let (lookup_started, wait_for_claims) = channels.take().unwrap();
        async move {
            lookup_started.send(()).unwrap();
            wait_for_claims.await.unwrap();
            Ok(looked_up(transfers))
        }
    };
    let claimed = tokio::time::timeout(
        Duration::from_secs(5),
        claimed_transfers(transfers, claims, look_up),
    )
    .await
    .expect("the claims and the lookup did not run at the same time")
    .unwrap();

    // The transfer that failed to claim is left out.
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, claimed_id);
    assert_eq!(claimed[0].status, TransferStatus::Completed);
    assert_eq!(claimed[0].raw().status, TransferStatus::Completed);
}

#[macros::async_test_all]
async fn a_failed_lookup_does_not_cut_the_claims_short() {
    let mut claims_finished = false;
    let transfers = claimable_transfers(1);
    let claimed_id = transfers[0].id.clone();
    let claims = async {
        tokio::task::yield_now().await;
        claims_finished = true;
        HashSet::from([claimed_id])
    };
    let look_up = |_| future::ready(Err(SparkWalletError::Generic("lookup failed".to_string())));

    let result = claimed_transfers(transfers, claims, look_up).await;

    assert!(matches!(result, Err(SparkWalletError::Generic(_))));
    assert!(claims_finished);
}

#[macros::async_test_all]
async fn an_unclaimed_transfer_that_fails_the_lookup_does_not_hide_the_claimed_ones() {
    let transfers = claimable_transfers(2);
    let claimed_id = transfers[0].id.clone();
    let unclaimed_id = transfers[1].id.clone();
    let look_up = |transfers: Vec<Transfer>| {
        future::ready(if transfers.iter().any(|t| t.id == unclaimed_id) {
            Err(SparkWalletError::Generic("lookup failed".to_string()))
        } else {
            Ok(looked_up(transfers))
        })
    };

    let claims = future::ready(HashSet::from([claimed_id.clone()]));
    let claimed = claimed_transfers(transfers, claims, look_up).await.unwrap();

    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, claimed_id);
    assert_eq!(claimed[0].status, TransferStatus::Completed);
}

/// Lists `pages` and returns the listed ids with the number left after each page.
async fn list_pages(pages: Vec<Vec<Transfer>>) -> (Vec<TransferId>, Vec<u32>) {
    let (listed, mut counts) = list_pages_counted_by(&ClaimProgress::default(), pages).await;
    assert_eq!(
        counts.remove(0),
        0,
        "nothing is counted before a page is read"
    );
    (listed, counts)
}

/// Like [`list_pages`] with a progress of the caller's, whose number left before
/// the first page is returned too.
async fn list_pages_counted_by(
    progress: &ClaimProgress,
    pages: Vec<Vec<Transfer>>,
) -> (Vec<TransferId>, Vec<u32>) {
    let left_at_each_query = std::sync::Mutex::new(Vec::new());
    let query_page = |filter: PagingFilter| {
        left_at_each_query.lock().unwrap().push(progress.left());
        let page = usize::try_from(filter.offset / filter.limit).unwrap();
        let next = (page + 1 < pages.len()).then(|| filter.next());
        future::ready(Ok(PagingResult {
            items: pages[page].clone(),
            next,
        }))
    };

    let listed = list_claimable(query_page, progress).await.unwrap();

    let mut counts = left_at_each_query.into_inner().unwrap();
    counts.push(progress.left());
    (listed.into_iter().map(|t| t.id).collect(), counts)
}

fn counter_swap_created(seconds_ago: u64) -> Transfer {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    claimable_transfer(TransferType::CounterSwapV3, Some(now - seconds_ago))
}

#[macros::async_test_all]
async fn the_number_left_grows_with_each_page_and_leaves_out_recent_counter_swaps() {
    let transfer = claimable_transfer(TransferType::Transfer, None);
    let recent_swap = counter_swap_created(0);
    let old_swap = counter_swap_created(COUNTER_SWAP_CLAIM_GRACE_PERIOD_SECS + 60);
    let expected = vec![transfer.id.clone(), old_swap.id.clone()];

    let (listed, counts) = list_pages(vec![vec![transfer, recent_swap], vec![old_swap]]).await;

    assert_eq!(listed, expected);
    assert_eq!(counts, [1, 2]);
}

#[macros::async_test_all]
async fn the_number_left_by_an_earlier_run_does_not_drop_while_the_list_is_read() {
    let pages = vec![
        vec![claimable_transfer(TransferType::Transfer, None)],
        vec![claimable_transfer(TransferType::Transfer, None)],
    ];
    let progress = ClaimProgress::default();
    progress.set_left(5);

    let (_, counts) = list_pages_counted_by(&progress, pages).await;

    assert_eq!(counts, [5, 5, 2]);
}

#[macros::async_test_all]
async fn a_new_list_counts_as_unread_until_its_first_page_is_read() {
    let progress = ClaimProgress::default();
    let first_page_read = || progress.wait_for_first_page().now_or_never().is_some();
    progress.set_left(0);
    assert!(first_page_read());

    let query_page = |_| {
        assert!(!first_page_read());
        future::ready(Ok(PagingResult::complete(claimable_transfers(1))))
    };
    list_claimable(query_page, &progress).await.unwrap();

    assert!(first_page_read());
}

#[macros::async_test_all]
async fn a_page_that_cannot_be_read_is_remembered_until_the_list_is_read() {
    let progress = ClaimProgress::default();
    let query_page = |filter: PagingFilter| {
        future::ready(if filter.offset == 0 {
            Ok(PagingResult {
                items: vec![claimable_transfer(TransferType::Transfer, None)],
                next: Some(filter.next()),
            })
        } else {
            Err(ServiceError::Generic("page failed".to_string()))
        })
    };

    assert!(list_claimable(query_page, &progress).await.is_err());
    assert_eq!(progress.left(), 1);
    assert!(progress.list_error().is_some());

    list_pages_counted_by(&progress, vec![Vec::new()]).await;
    assert!(progress.list_error().is_none());
}

#[macros::async_test_all]
async fn a_page_of_recent_counter_swaps_does_not_end_the_list() {
    let transfer = claimable_transfer(TransferType::Transfer, None);
    let expected = vec![transfer.id.clone()];

    let (listed, counts) = list_pages(vec![vec![counter_swap_created(0)], vec![transfer]]).await;

    assert_eq!(listed, expected);
    assert_eq!(counts, [0, 1]);
}

#[macros::async_test_all]
async fn the_number_left_drops_only_for_claimed_transfers() {
    let transfers = claimable_transfers(3);
    let [first, failing, last] = [0, 1, 2].map(|i: usize| transfers[i].id.clone());
    let progress = ClaimProgress::default();
    progress.set_left(transfers.len());

    let claim = |transfer: Transfer| {
        future::ready(if transfer.id == failing {
            Err(SparkWalletError::Generic("claim failed".to_string()))
        } else {
            Ok(())
        })
    };
    let claimed = claim_each(transfers, 2, claim, &progress).await;

    assert_eq!(claimed, HashSet::from([first, last]));
    assert_eq!(progress.left(), 1);
}

/// A claimer whose run reads its list and then never ends.
struct EndlessClaimer(ClaimProgress);

#[macros::async_trait]
impl ClaimAll for EndlessClaimer {
    async fn claim_all(&self) -> ClaimResult {
        self.0.set_left(6_600);
        future::pending().await
    }
}

#[macros::async_test_all]
async fn a_sync_stops_waiting_while_a_long_run_goes_on() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let (_cancel, cancellation_token) = watch::channel(());
    let progress = ClaimProgress::default();
    let background = BackgroundTransferClaimer::start(
        Arc::new(EndlessClaimer(progress.clone())),
        progress,
        cancellation_token,
    );
    assert!(
        wallet
            .background_transfer_claimer
            .set(Arc::new(background))
            .is_ok()
    );

    let claim = wallet.claim_incoming(Duration::from_millis(20));
    tokio::time::timeout(Duration::from_secs(5), claim)
        .await
        .expect("the sync waited for the whole run")
        .unwrap();
}

#[macros::async_test_all]
async fn a_reconnect_is_reported_while_a_long_run_goes_on() {
    let wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    let (_cancel, cancellation_token) = watch::channel(());
    let progress = ClaimProgress::default();
    let background_transfer_claimer = Arc::new(BackgroundTransferClaimer::start(
        Arc::new(EndlessClaimer(progress.clone())),
        progress,
        cancellation_token,
    ));
    let processor = BackgroundProcessor::new(
        Arc::clone(&wallet.operator_pool),
        Arc::clone(&wallet.event_manager),
        wallet.identity_public_key,
        Duration::from_secs(1),
        Arc::clone(&wallet.tree_service),
        Arc::clone(&wallet.ssp_client),
        Arc::clone(&wallet.transfer_service),
        Arc::clone(&wallet.htlc_service),
        Arc::clone(&wallet.leaf_optimizer),
        false,
        wallet.exit_state_changed_rx.clone(),
        Arc::clone(&wallet.token_service),
        wallet.config.token_outputs_optimization_options.clone(),
        background_transfer_claimer,
    );
    let mut events = wallet.subscribe_events();

    let reconnect = processor.process_connected_event(Duration::from_millis(20));
    tokio::time::timeout(Duration::from_secs(5), reconnect)
        .await
        .expect("the reconnect waited for the whole run")
        .unwrap();

    assert!(matches!(
        events.try_recv(),
        Ok(WalletEvent::StreamConnected)
    ));
    assert!(matches!(events.try_recv(), Ok(WalletEvent::Synced)));
}

#[macros::async_test_all]
async fn background_processing_starts_a_claimer_that_stops_with_the_wallet() {
    let mut wallet = wallet_over(Arc::new(InMemoryTreeStore::new())).await;
    assert!(wallet.background_transfer_claimer.get().is_none());
    wallet.start_background_processing().await;
    let background = Arc::clone(wallet.background_transfer_claimer.get().unwrap());

    drop(wallet.cancel.take());

    let requested = tokio::time::timeout(
        Duration::from_secs(5),
        background.request_claim_and_wait(Duration::from_secs(60)),
    )
    .await;
    assert!(
        matches!(
            &requested,
            Ok(Err(SparkWalletError::Generic(m))) if m.contains("claiming has stopped")
        ),
        "{requested:?}"
    );
}
