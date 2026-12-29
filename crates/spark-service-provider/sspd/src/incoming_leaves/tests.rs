use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bitcoin::absolute::LockTime;
use bitcoin::key::{Keypair, TweakedPublicKey};
use bitcoin::secp256k1::SecretKey;
use bitcoin::transaction::Version;
use bitcoin::{Address, Amount, BlockHash, Network, ScriptBuf, Sequence, TxIn, Witness};
use deadpool_postgres::Pool;
use spark::operator::rpc::OperatorRpcError;
use spark::tree::{SigningKeyshare, TreeNodeStatus, chain_reaches_root};
use uuid::Uuid;

use super::*;
use crate::chain::{
    AddressUtxo, BlockHeader, ChainRepository as _, OutputSpend, RequestChainClient, Txo,
};
use crate::postgresql::testing::TestDatabase;

fn key(byte: u8) -> SecretKey {
    SecretKey::from_slice(&[byte; 32]).unwrap()
}

fn output(key: &SecretKey, value: u64) -> TxOut {
    let (xonly, _) = key.public_key(&Secp256k1::new()).x_only_public_key();
    TxOut {
        value: Amount::from_sat(value),
        script_pubkey: ScriptBuf::new_p2tr_tweaked(TweakedPublicKey::dangerous_assume_tweaked(
            xonly,
        )),
    }
}

fn signed(
    outpoint: OutPoint,
    spent: &TxOut,
    signer: &SecretKey,
    outputs: Vec<TxOut>,
) -> Transaction {
    let mut transaction = Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: outpoint,
            sequence: Sequence::ZERO,
            ..Default::default()
        }],
        output: outputs,
    };
    let sighash = SighashCache::new(&transaction)
        .taproot_key_spend_signature_hash(
            0,
            &Prevouts::All(std::slice::from_ref(spent)),
            TapSighashType::Default,
        )
        .unwrap();
    let secp = Secp256k1::new();
    let signature = secp.sign_schnorr_no_aux_rand(
        &Message::from_digest(*sighash.as_byte_array()),
        &Keypair::from_secret_key(&secp, signer),
    );
    transaction.input[0].witness = Witness::from_slice(&[signature.as_ref()]);
    transaction
}

/// The refund's signature is not valid: no code under test verifies a
/// refund's signature.
fn refund(above: &Transaction, sequence: Sequence) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(above.compute_txid(), 0),
            sequence,
            witness: Witness::from_slice(&[[1u8; 64]]),
            ..Default::default()
        }],
        output: above.output.clone(),
    }
}

fn node(id: u128, tree: u8, parent: Option<&TreeNode>, node_tx: Transaction) -> TreeNode {
    let public = key(9).public_key(&Secp256k1::new());
    TreeNode {
        id: Uuid::from_u128(id).to_string().parse().unwrap(),
        tree_id: Uuid::from_u128(u128::from(tree)).to_string(),
        value: node_tx.output.iter().map(|o| o.value.to_sat()).sum(),
        parent_node_id: parent.map(|parent| parent.id.clone()),
        vout: node_tx.input[0].previous_output.vout,
        node_tx,
        refund_tx: None,
        direct_tx: None,
        direct_refund_tx: None,
        direct_from_cpfp_refund_tx: None,
        verifying_public_key: public,
        owner_identity_public_key: Some(public),
        signing_keyshare: SigningKeyshare {
            owner_identifiers: vec![],
            threshold: 2,
            public_key: public,
        },
        status: TreeNodeStatus::Available,
    }
}

struct Tree {
    funding: OutPoint,
    funded: TxOut,
    pedigree: LeafPedigree,
}

impl Tree {
    /// A tree made with another `funding_byte` has another funding output.
    /// The function signs the root, the node below it and the leaf's node
    /// transaction with the keys in `signers`, in that order. The
    /// signatures are valid only when `signers` is `[1, 2, 3]`.
    fn signed_with(funding_byte: u8, signers: [u8; 3]) -> Self {
        let funding = OutPoint::new(Txid::from_byte_array([funding_byte; 32]), 0);
        let funded = output(&key(1), 3_000);
        let ids = u128::from(funding_byte).saturating_mul(10);
        let root_tx = signed(
            funding,
            &funded,
            &key(signers[0]),
            vec![output(&key(2), 3_000)],
        );
        let root = node(ids, funding_byte, None, root_tx);
        let middle_tx = signed(
            OutPoint::new(root.node_tx.compute_txid(), 0),
            &root.node_tx.output[0],
            &key(signers[1]),
            vec![output(&key(3), 3_000)],
        );
        let middle = node(ids.saturating_add(1), funding_byte, Some(&root), middle_tx);
        let leaf_tx = signed(
            OutPoint::new(middle.node_tx.compute_txid(), 0),
            &middle.node_tx.output[0],
            &key(signers[2]),
            vec![output(&key(4), 3_000)],
        );
        let mut leaf = node(ids.saturating_add(2), funding_byte, Some(&middle), leaf_tx);
        leaf.refund_tx = Some(refund(&leaf.node_tx, Sequence::from_height(2000)));
        Self {
            funding,
            funded,
            pedigree: LeafPedigree {
                leaf,
                ancestors: vec![middle, root],
            },
        }
    }

    fn new() -> Self {
        Self::signed_with(7, [1, 2, 3])
    }

    fn root(&self) -> &TreeNode {
        &self.pedigree.ancestors[1]
    }

    fn middle(&self) -> &TreeNode {
        &self.pedigree.ancestors[0]
    }

    fn renewed(&self) -> LeafPedigree {
        let middle = self.middle();
        let leaf_tx = signed(
            OutPoint::new(middle.node_tx.compute_txid(), 0),
            &middle.node_tx.output[0],
            &key(3),
            vec![output(&key(5), 3_000)],
        );
        let mut leaf = self.pedigree.leaf.clone();
        leaf.refund_tx = Some(refund(&leaf_tx, Sequence::from_height(2000)));
        leaf.node_tx = leaf_tx;
        LeafPedigree {
            leaf,
            ancestors: self.pedigree.ancestors.clone(),
        }
    }

    fn validate(
        &self,
        spends: &[(OutPoint, Txid, Option<u64>)],
        funding_confirmations: Option<u64>,
    ) -> Result<(), String> {
        let spends = spends
            .iter()
            .map(|(outpoint, by, height)| {
                (
                    *outpoint,
                    Spent {
                        by: *by,
                        height: *height,
                    },
                )
            })
            .collect();
        let chain = ExitChain::of(&self.pedigree);
        validate(&chain, &spends, funding_confirmations, 110, 3).map_err(|e| e.to_string())
    }
}

#[test]
fn a_leaf_with_a_signed_chain_and_a_confirmed_funding_output_passes() {
    let tree = Tree::new();
    assert!(verify_pedigree(&tree.pedigree).is_ok());
    assert!(is_signed_for(&tree.root().node_tx, &tree.funded));
    assert_eq!(tree.validate(&[], Some(3)), Ok(()));
}

#[test]
fn a_funding_output_needs_its_confirmations() {
    let refused = Tree::new().validate(&[], Some(2)).unwrap_err();
    assert!(refused.contains("too few confirmations"), "{refused}");
}

#[test]
fn a_funding_output_that_is_not_on_chain_is_refused() {
    let refused = Tree::new().validate(&[], None).unwrap_err();
    assert!(refused.contains("not on chain"), "{refused}");
}

#[test]
fn every_transaction_below_the_root_needs_the_signature_of_the_key_above_it() {
    for signers in [[1, 8, 3], [1, 2, 8]] {
        let refused = verify_pedigree(&Tree::signed_with(7, signers).pedigree)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("without a valid signature"), "{refused}");
    }
}

#[test]
fn a_node_has_to_have_an_output_of_the_node_above_it_as_its_input() {
    let mut tree = Tree::new();
    let elsewhere = OutPoint::new(Txid::from_byte_array([5; 32]), 0);
    tree.pedigree.leaf.node_tx.input[0].previous_output = elsewhere;

    let refused = verify_pedigree(&tree.pedigree).unwrap_err().to_string();

    assert!(refused.contains("is no output of its parent"), "{refused}");
}

#[test]
fn a_leaf_stays_acceptable_when_only_its_root_has_confirmed() {
    let tree = Tree::new();
    let root = tree.root().node_tx.compute_txid();

    // The root is in the block at height 100, so the funding transaction
    // has at least 11 confirmations at a tip of 110.
    assert_eq!(
        tree.validate(&[(tree.funding, root, Some(100))], None),
        Ok(())
    );

    let refused = tree
        .validate(&[(tree.funding, root, Some(109))], None)
        .unwrap_err();
    assert!(refused.contains("too few confirmations"), "{refused}");
    let refused = tree
        .validate(&[(tree.funding, root, None)], None)
        .unwrap_err();
    assert!(refused.contains("too few confirmations"), "{refused}");
}

#[test]
fn an_exiting_leaf_is_refused() {
    let tree = Tree::new();
    let root = tree.root().node_tx.compute_txid();
    let middle = tree.middle().node_tx.compute_txid();
    let spends = [
        (tree.funding, root, Some(100)),
        (OutPoint::new(root, 0), middle, Some(101)),
    ];

    let refused = tree.validate(&spends, None).unwrap_err();

    assert!(refused.contains("is exiting"), "{refused}");
}

#[test]
fn a_leaf_below_an_output_another_transaction_spent_is_refused() {
    let tree = Tree::new();
    let another = Txid::from_byte_array([6; 32]);

    let refused = tree
        .validate(&[(tree.funding, another, Some(100))], None)
        .unwrap_err();

    assert!(
        refused.contains("a conflicting transaction spends"),
        "{refused}"
    );
}

#[test]
fn a_timelock_not_in_blocks_or_above_the_initial_timelock_is_refused() {
    for sequence in [
        Sequence::from_height(2001),
        Sequence::from_512_second_intervals(10),
        Sequence::MAX,
    ] {
        let mut tree = Tree::new();
        let leaf = &mut tree.pedigree.leaf;
        leaf.refund_tx = Some(refund(&leaf.node_tx, sequence));

        let refused = verify_pedigree(&tree.pedigree).unwrap_err().to_string();

        assert!(refused.contains("above the initial timelock"), "{refused}");
    }
}

#[test]
fn a_refund_that_needs_renewal_passes() {
    for blocks in [100, 0] {
        let mut tree = Tree::new();
        let leaf = &mut tree.pedigree.leaf;
        leaf.refund_tx = Some(refund(&leaf.node_tx, Sequence::from_height(blocks)));

        assert!(verify_pedigree(&tree.pedigree).is_ok());
    }
}

#[test]
fn a_leaf_without_a_refund_is_refused() {
    let mut tree = Tree::new();
    tree.pedigree.leaf.refund_tx = None;

    let refused = verify_pedigree(&tree.pedigree).unwrap_err().to_string();

    assert!(refused.contains("has no refund"), "{refused}");
}

#[test]
fn only_a_key_path_signature_of_a_taproot_output_counts() {
    let tree = Tree::new();
    let root = &tree.root().node_tx;
    assert!(is_signed_for(root, &tree.funded));

    let mut other_script = tree.funded.clone();
    other_script.script_pubkey = ScriptBuf::new_op_return([1]);
    assert!(!is_signed_for(root, &other_script));
    let mut other_value = tree.funded.clone();
    other_value.value = Amount::from_sat(1);
    assert!(!is_signed_for(root, &other_value));
}

#[test]
fn a_claimed_leaf_needs_a_root_the_ssp_checked_and_signatures_below_it() {
    let tree = Tree::new();
    let root = tree.root().node_tx.compute_txid();
    let all: HashSet<Txid> = std::iter::once(&tree.pedigree.leaf)
        .chain(&tree.pedigree.ancestors)
        .map(|node| node.node_tx.compute_txid())
        .collect();
    assert_eq!(verify_claimed(&tree.pedigree, &all), Ok(()));
    // With only the root stored, the SSP verifies each transaction below
    // the root against the output above it.
    assert_eq!(
        verify_claimed(&tree.pedigree, &HashSet::from([root])),
        Ok(())
    );

    let unchecked = verify_claimed(&tree.pedigree, &HashSet::new()).unwrap_err();
    assert!(
        unchecked.contains("has not checked the root"),
        "{unchecked}"
    );

    let forged = Tree::signed_with(7, [1, 8, 3]);
    let root = forged.root().node_tx.compute_txid();
    let unsigned = verify_claimed(&forged.pedigree, &HashSet::from([root])).unwrap_err();
    assert!(unsigned.contains("without a valid signature"), "{unsigned}");
}

#[derive(Default)]
struct Coordinator {
    pedigrees: Mutex<Vec<LeafPedigree>>,
    queries: AtomicUsize,
    failing: AtomicBool,
}

#[async_trait::async_trait]
impl Ancestors for Coordinator {
    async fn of(&self, leaves: &[TreeNode]) -> Result<Vec<LeafPedigree>, AncestorsError> {
        self.queries.fetch_add(1, Ordering::SeqCst);
        if self.failing.load(Ordering::SeqCst) {
            let outage = OperatorRpcError::Transport("the coordinator is unavailable".into());
            return Err(AncestorsError::Query(outage));
        }
        let pedigrees = self.pedigrees.lock().unwrap();
        let reported: Vec<LeafPedigree> = leaves
            .iter()
            .filter_map(|leaf| {
                pedigrees
                    .iter()
                    .find(|pedigree| pedigree.leaf.node_tx == leaf.node_tx)
                    .cloned()
            })
            .collect();
        if let Some(pedigree) = reported
            .iter()
            .find(|pedigree| !chain_reaches_root(&pedigree.leaf, &pedigree.ancestors))
        {
            return Err(AncestorsError::MissingAncestors(pedigree.leaf.id.clone()));
        }
        Ok(reported)
    }
}

struct Bitcoind {
    best_block: BlockHash,
    unspent: Mutex<HashMap<OutPoint, (TxOut, u64)>>,
    spends: Mutex<Vec<OutputSpend>>,
    calls: AtomicUsize,
    failing: AtomicBool,
    silent: AtomicBool,
}

impl Bitcoind {
    async fn called(&self) -> Result<(), ChainError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.failing.load(Ordering::SeqCst) {
            return Err(ChainError::General("bitcoind unavailable".into()));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl RequestChainClient for Bitcoind {
    async fn unspent_output(
        &self,
        outpoint: &OutPoint,
    ) -> Result<Option<UnspentOutput>, ChainError> {
        self.called().await?;
        Ok(self
            .unspent
            .lock()
            .unwrap()
            .get(outpoint)
            .map(|(tx_out, confirmations)| UnspentOutput {
                tx_out: tx_out.clone(),
                confirmations: *confirmations,
                best_block: self.best_block,
            }))
    }

    async fn get_spends(&self, outpoints: &[OutPoint]) -> Result<Vec<OutputSpend>, ChainError> {
        self.called().await?;
        let spends = self.spends.lock().unwrap();
        Ok(spends
            .iter()
            .filter(|spend| outpoints.contains(&spend.outpoint))
            .cloned()
            .collect())
    }

    async fn send_to_address(
        &self,
        _address: &str,
        _amount_sats: u64,
    ) -> Result<String, ChainError> {
        unimplemented!()
    }
}

const TIP: u64 = 110;

fn block(height: u64) -> BlockHeader {
    let mut hash = [0; 32];
    hash[..8].copy_from_slice(&height.to_be_bytes());
    BlockHeader {
        hash: BlockHash::from_byte_array(hash),
        height,
    }
}

struct Fixture {
    check: IncomingLeafCheck,
    coordinator: Arc<Coordinator>,
    bitcoind: Arc<Bitcoind>,
    pool: Arc<Pool>,
    _database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        let pool = Arc::clone(&database.pool);
        let chain = Arc::new(ChainRepository::new(Arc::clone(&pool), Network::Regtest));
        for height in 100..=TIP {
            chain.add_block(&block(height), &[], &[]).await.unwrap();
        }
        let identity = key(1).public_key(&Secp256k1::new());
        let coordinator = Arc::new(Coordinator::default());
        let bitcoind = Arc::new(Bitcoind {
            best_block: block(TIP).hash,
            unspent: Mutex::default(),
            spends: Mutex::default(),
            calls: AtomicUsize::new(0),
            failing: AtomicBool::new(false),
            silent: AtomicBool::new(false),
        });
        let check = IncomingLeafCheck {
            leaf_store: Arc::new(PostgresLeafStore::new(
                Arc::clone(&pool),
                identity,
                Arc::clone(&chain),
            )),
            chain_repository: chain,
            chain_tip: ChainTip::at(block(TIP)),
            ancestors: Arc::clone(&coordinator) as Arc<dyn Ancestors>,
            call_queue: Arc::new(CallQueue::new(
                Arc::clone(&bitcoind) as Arc<dyn RequestChainClient>
            )),
            synced: Synced::at_tip(),
            confirmations: 3,
            timeout: Duration::from_secs(5),
        };
        Self {
            check,
            coordinator,
            bitcoind,
            pool,
            _database: database,
        }
    }

    async fn check(&self, leaf: &TreeNode) -> Result<(), String> {
        self.check
            .check_leaves(&[leaf])
            .await
            .map_err(|e| e.to_string())
    }

    fn calls(&self) -> (usize, usize) {
        (
            self.coordinator.queries.load(Ordering::SeqCst),
            self.bitcoind.calls.load(Ordering::SeqCst),
        )
    }

    fn reported_elsewhere(&self, tree: &Tree, pedigree: &LeafPedigree, confirmations: u64) {
        self.coordinator
            .pedigrees
            .lock()
            .unwrap()
            .push(pedigree.clone());
        self.bitcoind
            .unspent
            .lock()
            .unwrap()
            .insert(tree.funding, (tree.funded.clone(), confirmations));
    }

    async fn own(&self, tree: &Tree, height: u64) {
        let chain = &self.check.chain_repository;
        let address = Address::from_script(&tree.funded.script_pubkey, Network::Regtest).unwrap();
        chain
            .add_watch_addresses(std::slice::from_ref(&address))
            .await
            .unwrap();
        let funded = AddressUtxo {
            address,
            utxo: Txo {
                block_height: height,
                outpoint: tree.funding,
                tx_out: tree.funded.clone(),
            },
        };
        chain
            .add_block(&block(height), &[funded], &[])
            .await
            .unwrap();
        let mut client = self.pool.get().await.unwrap();
        let db = client.transaction().await.unwrap();
        self.check
            .leaf_store
            .insert_leaves(&db, std::slice::from_ref(&tree.pedigree))
            .await
            .unwrap();
        db.commit().await.unwrap();
        self.record_unspent().await;
    }

    async fn record_unspent(&self) {
        let chain = &self.check.chain_repository;
        let queued = chain.next_unchecked_outputs(u32::MAX).await.unwrap();
        chain.record_checked_outputs(&queued, &[]).await.unwrap();
        chain.drop_unconfirmed_outputs().await.unwrap();
    }
}

#[tokio::test]
async fn a_leaf_of_a_tree_the_ssp_has_stored_takes_no_call() {
    let mut fixture = Fixture::new().await;
    let tree = Tree::new();
    fixture.own(&tree, 105).await;

    assert_eq!(fixture.check(&tree.pedigree.leaf).await, Ok(()));
    assert_eq!(fixture.calls(), (0, 0));

    // Once the chain record has the leaf's parent as confirmed, the leaf is
    // exiting.
    let root = tree.root().node_tx.compute_txid();
    let middle = tree.middle().node_tx.compute_txid();
    let spends = [
        crate::chain::SpentTxo {
            outpoint: tree.funding,
            spending_tx: root,
            spending_input_index: 0,
        },
        crate::chain::SpentTxo {
            outpoint: OutPoint::new(root, 0),
            spending_tx: middle,
            spending_input_index: 0,
        },
    ];
    fixture
        .check
        .chain_repository
        .add_block(&block(TIP.saturating_add(1)), &[], &spends)
        .await
        .unwrap();
    fixture.check.chain_tip = ChainTip::at(block(TIP.saturating_add(1)));
    let refused = fixture.check(&tree.pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("is exiting"), "{refused}");
    assert_eq!(fixture.calls(), (0, 0));
}

#[tokio::test]
async fn a_funding_output_the_record_has_too_shallow_is_refused_without_a_call() {
    let fixture = Fixture::new().await;
    let tree = Tree::new();
    fixture.own(&tree, TIP.saturating_sub(1)).await;

    let refused = fixture.check(&tree.pedigree.leaf).await.unwrap_err();

    assert!(refused.contains("too few confirmations"), "{refused}");
    assert_eq!(fixture.calls(), (0, 0));
}

#[tokio::test]
async fn a_renewed_leaf_of_a_tree_the_ssp_has_stored_takes_one_call_to_the_coordinator() {
    let fixture = Fixture::new().await;
    let tree = Tree::new();
    fixture.own(&tree, 105).await;
    let renewed = tree.renewed();
    fixture
        .coordinator
        .pedigrees
        .lock()
        .unwrap()
        .push(renewed.clone());

    assert_eq!(fixture.check(&renewed.leaf).await, Ok(()));
    assert_eq!(fixture.calls(), (1, 0));

    let node_txid = renewed.leaf.node_tx.compute_txid();
    let stored = fixture
        .check
        .leaf_store
        .stored_transactions(&[node_txid])
        .await
        .unwrap();
    assert!(stored.contains(&node_txid));
}

#[tokio::test]
async fn a_leaf_of_a_tree_the_ssp_has_not_seen_takes_one_call_each_the_first_time() {
    let fixture = Fixture::new().await;
    let tree = Tree::new();
    fixture.reported_elsewhere(&tree, &tree.pedigree, 4);

    assert_eq!(fixture.check(&tree.pedigree.leaf).await, Ok(()));
    assert_eq!(fixture.calls(), (1, 1));

    // The SSP has stored the exit chain now. Until the spend check has
    // queried bitcoind for the outputs on that chain, the SSP queries
    // bitcoind on each check.
    assert_eq!(fixture.check(&tree.pedigree.leaf).await, Ok(()));
    assert_eq!(fixture.calls(), (1, 2));

    fixture.record_unspent().await;
    assert_eq!(fixture.check(&tree.pedigree.leaf).await, Ok(()));
    assert_eq!(fixture.calls(), (1, 2));
}

#[tokio::test]
async fn a_tree_the_ssp_has_not_seen_is_validated_by_what_bitcoind_reports() {
    let fixture = Fixture::new().await;
    let shallow = Tree::signed_with(7, [1, 2, 3]);
    fixture.reported_elsewhere(&shallow, &shallow.pedigree, 2);
    let refused = fixture.check(&shallow.pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("too few confirmations"), "{refused}");

    let forged = Tree::signed_with(8, [8, 2, 3]);
    fixture.reported_elsewhere(&forged, &forged.pedigree, 6);
    let refused = fixture.check(&forged.pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("root has no valid signature"), "{refused}");

    let missing = Tree::signed_with(9, [1, 2, 3]);
    fixture
        .coordinator
        .pedigrees
        .lock()
        .unwrap()
        .push(missing.pedigree.clone());
    let refused = fixture.check(&missing.pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("not on chain"), "{refused}");

    // The root of this tree is in a block, and the leaf's parent is in the
    // mempool.
    let exiting = Tree::signed_with(10, [1, 2, 3]);
    fixture
        .coordinator
        .pedigrees
        .lock()
        .unwrap()
        .push(exiting.pedigree.clone());
    let root = exiting.root().node_tx.compute_txid();
    let middle = exiting.middle().node_tx.compute_txid();
    fixture.bitcoind.spends.lock().unwrap().extend([
        OutputSpend {
            outpoint: exiting.funding,
            spender: root,
            block: Some(block(100)),
        },
        OutputSpend {
            outpoint: OutPoint::new(root, 0),
            spender: middle,
            block: None,
        },
    ]);
    let refused = fixture.check(&exiting.pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("is exiting"), "{refused}");

    // The SSP stores nothing of a leaf it refuses.
    let refused_nodes: Vec<Txid> = [&shallow, &forged, &missing, &exiting]
        .iter()
        .map(|tree| tree.pedigree.leaf.node_tx.compute_txid())
        .collect();
    let stored = fixture
        .check
        .leaf_store
        .stored_transactions(&refused_nodes)
        .await
        .unwrap();
    assert!(stored.is_empty());
}

#[tokio::test]
async fn a_leaf_the_coordinator_reports_without_its_root_is_refused() {
    let fixture = Fixture::new().await;
    let tree = Tree::new();
    let mut pedigree = tree.pedigree.clone();
    pedigree.ancestors.pop();
    fixture.reported_elsewhere(&tree, &pedigree, 4);
    let refused = fixture.check(&pedigree.leaf).await.unwrap_err();
    assert!(refused.contains("up to its tree's root"), "{refused}");
    assert_eq!(fixture.calls(), (1, 0));
}

#[tokio::test]
async fn a_request_fails_when_the_ssp_cannot_check_the_leaves_and_the_next_one_goes_through() {
    let mut fixture = Fixture::new().await;
    fixture.check.timeout = Duration::from_millis(100);
    let tree = Tree::new();
    fixture.reported_elsewhere(&tree, &tree.pedigree, 4);
    let leaf = &tree.pedigree.leaf;
    let unavailable = IncomingLeafError::Unavailable.to_string();

    fixture.check.synced = Synced::new();
    assert_eq!(fixture.check(leaf).await, Err(unavailable.clone()));
    assert_eq!(fixture.calls(), (0, 0), "not synced");
    fixture.check.synced = Synced::at_tip();

    fixture.coordinator.failing.store(true, Ordering::SeqCst);
    assert_eq!(fixture.check(leaf).await, Err(unavailable.clone()));
    fixture.coordinator.failing.store(false, Ordering::SeqCst);

    fixture.bitcoind.failing.store(true, Ordering::SeqCst);
    assert_eq!(fixture.check(leaf).await, Err(unavailable.clone()));
    fixture.bitcoind.failing.store(false, Ordering::SeqCst);

    fixture.bitcoind.silent.store(true, Ordering::SeqCst);
    assert_eq!(fixture.check(leaf).await, Err(unavailable));
    fixture.bitcoind.silent.store(false, Ordering::SeqCst);

    let node_txid = leaf.node_tx.compute_txid();
    let stored = fixture
        .check
        .leaf_store
        .stored_transactions(&[node_txid])
        .await
        .unwrap();
    assert!(stored.is_empty(), "a failed check stores nothing");

    assert_eq!(fixture.check(leaf).await, Ok(()));
}
