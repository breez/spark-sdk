use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use spark::operator::OperatorPool;
use spark::operator::rpc::{ConnectionManager, DefaultConnectionManager};
use spark::services::{Swap, TimelockManager, TransferId, TransferService, TransferStatus};
use spark::session_store::InMemorySessionStore;
use spark::signer::{Signer, SparkSigner, SparkSignerAdapter};
use spark::ssp::ServiceProvider;
use spark::tree::{
    InMemoryTreeStore, Leaves, LeavesReservation, ReservationPurpose, SynchronousTreeService,
    TreeNode, TreeNodeId, TreeService, TreeStore,
};
use spark::utils::leaf_key_tweak::with_node_id_keys;
use spark_itest::fixtures::sspd::internal_api;
use spark_itest::{
    fixtures::setup::{TestFixtures, create_test_signer_alice, create_test_signer_bob},
    helpers::deposit_with_amount,
};
use spark_wallet::{
    RetryConfig, ServiceProviderConfig, SparkWallet, SparkWalletConfig, WalletBuilder, WalletEvent,
};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tracing::info;

/// How often a loop below looks again: a local cluster answers in milliseconds.
const POLL: Duration = Duration::from_millis(250);

struct SwapFixture {
    pub fixtures: TestFixtures,
    pub alice_wallet: SparkWallet,
    pub alice_signer: Arc<dyn Signer>,
    pub alice_config: SparkWalletConfig,
    pub ssp_config: ServiceProviderConfig,
}

impl SwapFixture {
    async fn swaps(&self) -> Result<Vec<internal_api::Swap>> {
        self.fixtures.sspd().swaps().await
    }
}

/// One run of a wallet over `tree_store`, with its first `resume_swaps` ahead of it.
async fn client_services(
    config: &SparkWalletConfig,
    signer: Arc<dyn Signer>,
    ssp_config: &ServiceProviderConfig,
    tree_store: Arc<dyn TreeStore>,
) -> Result<(Arc<Swap>, SynchronousTreeService)> {
    let network = config.network;
    let spark_signer: Arc<dyn SparkSigner> = Arc::new(SparkSignerAdapter::new(signer.clone()));
    let identity_public_key = spark::signer::derive_identity_public_key(signer.as_ref()).await?;

    let session_store = Arc::new(InMemorySessionStore::default());
    let connection_manager: Arc<dyn ConnectionManager> = Arc::new(DefaultConnectionManager::new());
    let operator_pool = Arc::new(
        OperatorPool::connect(
            &config.operator_pool,
            connection_manager,
            session_store.clone(),
            spark_signer.clone(),
            None,
        )
        .await?,
    );

    let transfer_service = Arc::new(TransferService::new(
        spark_signer.clone(),
        network,
        config.split_secret_threshold,
        operator_pool.clone(),
        None,
        true,
    ));

    let service_provider = Arc::new(ServiceProvider::new(
        ssp_config.clone(),
        spark_signer.clone(),
        session_store.clone(),
        None,
    )?);

    let swap_service = Arc::new(Swap::new(
        network,
        operator_pool.clone(),
        spark_signer.clone(),
        service_provider,
        transfer_service,
    ));

    let timelock_manager = Arc::new(TimelockManager::new(
        spark_signer.clone(),
        network,
        operator_pool.clone(),
        true,
    ));
    let tree_service = SynchronousTreeService::new(
        identity_public_key,
        network,
        operator_pool.clone(),
        tree_store,
        timelock_manager,
        spark_signer.clone(),
        Some(swap_service.clone()),
        None,
    );

    Ok((swap_service, tree_service))
}

async fn client_swap_leaves(
    config: &SparkWalletConfig,
    signer: Arc<dyn Signer>,
    ssp_config: &ServiceProviderConfig,
    leaf_ids: &[TreeNodeId],
    target_amounts: Option<Vec<u64>>,
) -> Result<Vec<TreeNode>> {
    let (swap_service, tree_service) = client_services(
        config,
        signer,
        ssp_config,
        Arc::new(InMemoryTreeStore::default()),
    )
    .await?;

    tree_service.refresh_leaves().await?;
    let leaves = tree_service.list_leaves().await?;
    let mut nodes = Vec::with_capacity(leaf_ids.len());
    for id in leaf_ids {
        let node = leaves
            .available
            .iter()
            .find(|n| n.id == *id)
            .ok_or_else(|| anyhow::anyhow!("leaf not available for swap: {id}"))?;
        nodes.push(node.clone());
    }

    Ok(swap_service
        .swap_leaves(&with_node_id_keys(nodes), target_amounts, None)
        .await?)
}

async fn setup_swap_fixture() -> Result<SwapFixture> {
    let fixtures = TestFixtures::builder().with_sspd().build().await?;
    let sspd = fixtures.sspd();
    sspd.wait_for_pool(&fixtures.bitcoind, 1, Duration::from_secs(600))
        .await
        .context("waiting for the daemon to stock its pool")?;

    let ssp_config = ServiceProviderConfig {
        base_url: sspd.base_url.clone(),
        schema_endpoint: Some("graphql/spark/rc".to_string()),
        identity_public_key: sspd.identity_public_key,
        user_agent: Some("spark-itest/0.1.0".to_string()),
        retry_config: RetryConfig::default(),
    };
    let alice_config = fixtures
        .create_wallet_config_with_ssp(Some(ssp_config.clone()))
        .await?;
    let alice_signer: Arc<dyn Signer> = Arc::new(create_test_signer_alice());
    let alice_spark_signer: Arc<dyn SparkSigner> =
        Arc::new(SparkSignerAdapter::new(alice_signer.clone()));
    let alice_wallet = SparkWallet::connect(alice_config.clone(), alice_spark_signer).await?;

    let mut alice_listener = alice_wallet.subscribe_events();
    alice_wallet.start_background_processing().await;
    loop {
        let event = alice_listener.recv().await?;
        if matches!(event, WalletEvent::Synced) {
            break;
        }
    }

    Ok(SwapFixture {
        fixtures,
        alice_wallet,
        alice_signer,
        alice_config,
        ssp_config,
    })
}

#[tokio::test]
#[test_log::test]
async fn test_swap_from_tree_pool() -> Result<()> {
    let fixture = setup_swap_fixture().await?;
    let alice = &fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    deposit_with_amount(alice, bitcoind, 3072).await?;
    let alice_balance = alice.get_balance().await?;
    info!("Alice balance before swap: {} sats", alice_balance);
    assert_eq!(alice_balance, 3072);

    let leaves_before = alice.list_leaves().await?;
    assert_eq!(leaves_before.available.len(), 1);
    let leaf_to_swap = leaves_before.available[0].id.clone();

    info!("Starting swap...");
    let claimed_nodes = client_swap_leaves(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        &[leaf_to_swap],
        None,
    )
    .await?;
    alice.sync().await?;
    info!(
        "Swap completed. Claimed {} leaves: {:?}",
        claimed_nodes.len(),
        claimed_nodes.iter().map(|n| n.value).collect::<Vec<_>>()
    );

    let alice_balance_after = alice.get_balance().await?;
    info!("Alice balance after swap: {} sats", alice_balance_after);
    assert_eq!(alice_balance_after, 3072);

    let leaves_after = alice.list_leaves().await?;
    let mut values: Vec<u64> = leaves_after.available.iter().map(|l| l.value).collect();
    values.sort_unstable();
    info!("Alice leaves after swap: {:?}", values);
    assert_eq!(values, vec![1024, 2048]);

    Ok(())
}

#[tokio::test]
#[test_log::test]
async fn test_swap_ssp_claims_user_leaves() -> Result<()> {
    let fixture = setup_swap_fixture().await?;
    let alice = &fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    // The daemon's pool has only leaves of trees that the daemon created. Alice
    // first swaps her deposit's leaf for one of them, then swaps that.
    let deposited: Vec<TreeNodeId> = deposit_with_amount(alice, bitcoind, 2048)
        .await?
        .into_iter()
        .map(|leaf| leaf.id)
        .collect();
    client_swap_leaves(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        &deposited,
        None,
    )
    .await?;
    alice.sync().await?;
    let leaves_before = alice.list_leaves().await?;
    assert_eq!(leaves_before.available.len(), 1);
    let leaf_to_swap = leaves_before.available[0].id.clone();

    client_swap_leaves(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        std::slice::from_ref(&leaf_to_swap),
        None,
    )
    .await?;

    let inbound = claimed_by_daemon(&fixture, &leaf_to_swap).await?;
    let claimed_total: u64 = inbound.iter().map(|leaf| leaf.value_sats).sum();
    assert_eq!(inbound.len(), 1, "the daemon takes Alice's single leaf");
    assert_eq!(claimed_total, 2048, "the daemon takes 2048 sats from Alice");

    // A claimed leaf is admitted to the pool separately, after its refund
    // timelock is checked.
    let claimed_id = inbound
        .iter()
        .map(|l| l.leaf_id.parse().map_err(anyhow::Error::msg))
        .collect::<Result<Vec<_>, _>>()?;
    let store = fixture.fixtures.sspd().leaf_store().await?;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        if !store.available_among(&claimed_id).await?.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the leaf the daemon claimed never joined the pool"
        );
        tokio::time::sleep(POLL).await;
    }

    claimed_by_daemon(&fixture, &deposited[0]).await?;
    assert!(
        !store
            .node_ids(None, usize::MAX)
            .await?
            .contains(&deposited[0]),
        "the daemon keeps the deposit's own leaf out of its pool"
    );

    Ok(())
}

/// The leaves the daemon claimed in the swap that took `leaf`.
async fn claimed_by_daemon(
    fixture: &SwapFixture,
    leaf: &TreeNodeId,
) -> Result<Vec<internal_api::SwapLeaf>> {
    let leaf = leaf.to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while std::time::Instant::now() < deadline {
        let swaps = fixture.swaps().await?;
        if let Some(swap) = swaps
            .iter()
            .find(|swap| swap.inbound.iter().any(|claimed| claimed.leaf_id == leaf))
        {
            return Ok(swap.inbound.clone());
        }
        tokio::time::sleep(POLL).await;
    }
    anyhow::bail!("the daemon did not claim leaf {leaf} within the timeout")
}

#[tokio::test]
#[test_log::test]
async fn test_swap_power_of_two_from_tree_pool() -> Result<()> {
    let fixture = setup_swap_fixture().await?;
    let alice = &fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    deposit_with_amount(alice, bitcoind, 4096).await?;
    assert_eq!(alice.get_balance().await?, 4096);

    let leaves_before = alice.list_leaves().await?;
    let leaf_to_swap = leaves_before.available[0].id.clone();

    let claimed_nodes = client_swap_leaves(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        &[leaf_to_swap],
        None,
    )
    .await?;
    alice.sync().await?;
    info!(
        "Swap completed. Claimed {} leaves: {:?}",
        claimed_nodes.len(),
        claimed_nodes.iter().map(|n| n.value).collect::<Vec<_>>()
    );

    assert_eq!(alice.get_balance().await?, 4096);

    let leaves_after = alice.list_leaves().await?;
    assert_eq!(leaves_after.available.len(), 1);
    assert_eq!(leaves_after.available[0].value, 4096);

    Ok(())
}

/// The swapped amount decomposes into denominations above the largest the daemon
/// stocks.
#[tokio::test]
#[test_log::test]
async fn test_swap_insufficient_tree_pool() -> Result<()> {
    let fixture = setup_swap_fixture().await?;
    let alice = &fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    let beyond_the_pool = 2 * pool_ceiling_sats();
    deposit_with_amount(alice, bitcoind, beyond_the_pool).await?;

    let leaf_to_swap = alice.list_leaves().await?.available[0].id.clone();
    let result = client_swap_leaves(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        &[leaf_to_swap],
        None,
    )
    .await;

    let error = result.err().context("a swap beyond the pool must fail")?;
    info!("got the expected refusal: {error:?}");
    assert_eq!(
        alice.get_balance().await?,
        beyond_the_pool,
        "a refused swap leaves the user's funds where they were"
    );

    Ok(())
}

struct PoolUser {
    wallet: SparkWallet,
    signer: Arc<dyn Signer>,
    config: SparkWalletConfig,
}

async fn add_pool_user(
    fixtures: &TestFixtures,
    ssp_config: &ServiceProviderConfig,
    deposit_sats: u64,
) -> Result<PoolUser> {
    let config = fixtures
        .create_wallet_config_with_ssp(Some(ssp_config.clone()))
        .await?;
    let signer: Arc<dyn Signer> = Arc::new(create_test_signer_bob());
    let spark_signer: Arc<dyn SparkSigner> = Arc::new(SparkSignerAdapter::new(signer.clone()));
    let wallet = SparkWallet::connect(config.clone(), spark_signer).await?;

    let mut events = wallet.subscribe_events();
    wallet.start_background_processing().await;
    loop {
        if matches!(events.recv().await?, WalletEvent::Synced) {
            break;
        }
    }
    deposit_with_amount(&wallet, &fixtures.bitcoind, deposit_sats).await?;

    Ok(PoolUser {
        wallet,
        signer,
        config,
    })
}

#[tokio::test]
#[test_log::test]
async fn test_swap_never_hands_one_leaf_to_two_users() -> Result<()> {
    const USERS: usize = 4;

    let fixture = setup_swap_fixture().await?;
    let top_denomination = 1u64 << spark_itest::fixtures::sspd::MAX_DENOMINATION_POWER;
    // Asked of the daemon, since trees are built whole and the pool can hold more
    // than its target.
    let stocked = *fixture
        .fixtures
        .sspd()
        .pool_leaf_counts()
        .await?
        .get(&top_denomination)
        .context("the pool stocks the top denomination")?;

    let leaves_wanted = (stocked as usize / USERS) + 1;
    let want = vec![top_denomination; leaves_wanted];
    let deposit = top_denomination * leaves_wanted as u64;
    info!(
        "{USERS} users want {leaves_wanted} leaves of {top_denomination} each; the pool holds {stocked}"
    );

    let mut users = Vec::with_capacity(USERS);
    for _ in 0..USERS {
        users.push(add_pool_user(&fixture.fixtures, &fixture.ssp_config, deposit).await?);
    }

    // Concurrent, since sequential swaps would each see the pool the previous one
    // left.
    let ssp_config = fixture.ssp_config.clone();
    let swaps = users.iter().map(|user| {
        let ssp_config = ssp_config.clone();
        let want = want.clone();
        async move {
            let leaves = user.wallet.list_leaves().await?;
            let leaf = leaves
                .available
                .first()
                .context("a funded user has a leaf to swap")?
                .id
                .clone();
            client_swap_leaves(
                &user.config,
                user.signer.clone(),
                &ssp_config,
                &[leaf],
                Some(want),
            )
            .await
        }
    });
    let outcomes = futures::future::join_all(swaps).await;

    let mut received: Vec<TreeNodeId> = Vec::new();
    let mut served = 0usize;
    let mut refused = 0usize;
    for (index, outcome) in outcomes.iter().enumerate() {
        match outcome {
            Ok(nodes) => {
                served += 1;
                received.extend(nodes.iter().map(|node| node.id.clone()));
            }
            Err(e) => {
                refused += 1;
                info!("user {index} was refused, as some had to be: {e:?}");
            }
        }
    }
    info!("{served} users served, {refused} refused");

    let mut seen = std::collections::HashSet::new();
    for leaf in &received {
        assert!(
            seen.insert(leaf.clone()),
            "leaf {leaf} was handed to two users at once"
        );
    }

    let mut given = std::collections::HashSet::new();
    for swap in fixture.swaps().await? {
        for leaf in &swap.outbound {
            assert!(
                given.insert(leaf.leaf_id.clone()),
                "the daemon recorded leaf {} as sent in two swaps",
                leaf.leaf_id
            );
        }
    }

    assert!(
        served > 0,
        "the pool could serve someone, so someone must have been served"
    );
    assert!(
        refused > 0,
        "{USERS} users wanting {leaves_wanted} leaves each of a denomination the pool holds \
         {stocked} of must not all be served"
    );

    Ok(())
}

fn pool_ceiling_sats() -> u64 {
    let per_denomination = u64::from(spark_itest::fixtures::sspd::LEAVES_PER_DENOMINATION);
    (0..=spark_itest::fixtures::sspd::MAX_DENOMINATION_POWER)
        .map(|power| per_denomination * (1u64 << power))
        .sum()
}

#[tokio::test]
#[test_log::test]
async fn test_swap_refronts_a_reclaimed_pool_leaf() -> Result<()> {
    const ROUNDS: usize = 6;

    let fixture = setup_swap_fixture().await?;
    let alice = &fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    deposit_with_amount(alice, bitcoind, 3072).await?;

    for round in 0..ROUNDS {
        let held: Vec<TreeNodeId> = alice
            .list_leaves()
            .await?
            .available
            .iter()
            .map(|leaf| leaf.id.clone())
            .collect();
        client_swap_leaves(
            &fixture.alice_config,
            fixture.alice_signer.clone(),
            &fixture.ssp_config,
            &held,
            None,
        )
        .await
        .with_context(|| format!("swap {round} failed"))?;
        alice.sync().await?;

        if let Some(leaf_id) = refronted_leaf(&fixture.swaps().await?) {
            info!("daemon re-fronted reclaimed leaf {leaf_id} by swap {round}");
            return Ok(());
        }
        // Gives the asynchronous claim of this swap's leaves time to land before
        // the next swap.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    anyhow::bail!(
        "the daemon never re-fronted a leaf it had claimed back across {ROUNDS} swaps, so \
         whether it can still sign one was not exercised"
    )
}

/// `swaps` is newest first, so it is walked in reverse to check each swap against
/// only earlier ones.
fn refronted_leaf(swaps: &[internal_api::Swap]) -> Option<String> {
    let mut reclaimed: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for swap in swaps.iter().rev() {
        if let Some(leaf) = swap
            .outbound
            .iter()
            .find(|leaf| reclaimed.contains(leaf.leaf_id.as_str()))
        {
            return Some(leaf.leaf_id.clone());
        }
        reclaimed.extend(swap.inbound.iter().map(|leaf| leaf.leaf_id.as_str()));
    }
    None
}

/// Starts a run over `store` and reserves `leaf`, which it is about to swap, for
/// `purpose`.
async fn run_with_reserved_swap(
    fixture: &SwapFixture,
    store: &Arc<dyn TreeStore>,
    leaf: &TreeNodeId,
    purpose: ReservationPurpose,
) -> Result<(Arc<Swap>, LeavesReservation)> {
    let (swap_service, tree_service) = client_services(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        store.clone(),
    )
    .await?;
    tree_service.refresh_leaves().await?;
    let reservation = tree_service
        .reserve_leaves_by_ids(std::slice::from_ref(leaf), purpose)
        .await?;
    Ok((swap_service, reservation))
}

/// Starts another run over `store`, which holds the leftover reservation of a swap
/// of `swapped`, and resumes and refreshes until that swap is complete.
async fn assert_restart_completes_swap(
    fixture: &SwapFixture,
    store: &Arc<dyn TreeStore>,
    swapped: &TreeNodeId,
    deposit_sats: u64,
) -> Result<()> {
    let (_, tree_service) = client_services(
        &fixture.alice_config,
        fixture.alice_signer.clone(),
        &fixture.ssp_config,
        store.clone(),
    )
    .await?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let resumed = tree_service.resume_swaps().await;
        tree_service.refresh_leaves().await?;
        let pending = store.reservation_ids(ReservationPurpose::Swap).await?;
        if pending.is_empty() {
            assert!(resumed.output_stored, "the completed swap was not reported");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the restarted run never completed the swap of leaf {swapped}: still reserved \
             {pending:?}"
        );
        tokio::time::sleep(POLL).await;
    }

    assert_swap_replaced(&tree_service.list_leaves().await?, swapped, deposit_sats);
    Ok(())
}

/// The swap's output has taken the place of `swapped`, with nothing left reserved.
fn assert_swap_replaced(leaves: &Leaves, swapped: &TreeNodeId, deposit_sats: u64) {
    assert!(
        !leaves.leaf_ids().contains(swapped),
        "the swapped leaf {swapped} is still in the store"
    );
    assert!(
        leaves.reserved_for_swap.is_empty(),
        "leaves are still reserved for a swap"
    );
    assert_eq!(
        leaves.available_balance(),
        deposit_sats,
        "the swap's output replaces the deposit ({} sats missing from an operator, {} leaves \
         not available)",
        leaves.missing_operators_balance(),
        leaves.not_available.len()
    );
}

/// Deposits to Alice and leaves `store` as a run does that stops once the daemon
/// took its swap of the deposit's leaf, reserved for `purpose`. Returns that leaf,
/// the run's swap service and the swap's transfer id.
async fn stop_swap_before_its_claim(
    fixture: &SwapFixture,
    store: &Arc<dyn TreeStore>,
    deposit_sats: u64,
    purpose: ReservationPurpose,
) -> Result<(TreeNodeId, Arc<Swap>, TransferId)> {
    let deposited = deposit_with_amount(
        &fixture.alice_wallet,
        &fixture.fixtures.bitcoind,
        deposit_sats,
    )
    .await?;
    let leaf_to_swap = deposited[0].id.clone();

    let (swap_service, reservation) =
        run_with_reserved_swap(fixture, store, &leaf_to_swap, purpose).await?;
    let leaves = with_node_id_keys(reservation.leaves);
    let request = swap_service.prepare_swap(
        &leaves,
        None,
        Swap::reservation_transfer_id(&reservation.id),
    )?;
    let transfer_id = request.transfer_id.clone();
    let prepared = SparkSignerAdapter::new(fixture.alice_signer.clone())
        .prepare_transfer(request)
        .await?;
    let incoming_transfer_id = swap_service
        .start_swap(transfer_id.clone(), &leaves, None, prepared)
        .await?;
    info!("The daemon took the swap; its output is in transfer {incoming_transfer_id}");
    assert_eq!(store.reservation_ids(purpose).await?, [reservation.id]);
    Ok((leaf_to_swap, swap_service, transfer_id))
}

/// A wallet of Alice's over `store`, with no background processing started.
async fn restarted_wallet(fixture: &SwapFixture, store: Arc<dyn TreeStore>) -> Result<SparkWallet> {
    let mut config = fixture.alice_config.clone();
    config.leaf_auto_optimize_enabled = false;
    let signer = Arc::new(SparkSignerAdapter::new(fixture.alice_signer.clone()));
    Ok(WalletBuilder::new(config, signer)
        .with_tree_store(store)
        .build()
        .await?)
}

/// The first run claims the swap's output and stops before it finalizes the
/// reservation.
#[tokio::test]
#[test_log::test]
async fn test_leftover_swap_completed_after_its_claim() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;

    let fixture = setup_swap_fixture().await?;
    let deposited = deposit_with_amount(
        &fixture.alice_wallet,
        &fixture.fixtures.bitcoind,
        DEPOSIT_SATS,
    )
    .await?;
    let leaf_to_swap = &deposited[0].id;

    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let (swap_service, reservation) =
        run_with_reserved_swap(&fixture, &store, leaf_to_swap, ReservationPurpose::Swap).await?;
    let claimed = swap_service
        .swap_leaves(
            &with_node_id_keys(reservation.leaves),
            None,
            Swap::reservation_transfer_id(&reservation.id),
        )
        .await?;
    drop(swap_service);
    assert_eq!(
        claimed.iter().map(|leaf| leaf.value).sum::<u64>(),
        DEPOSIT_SATS,
        "the first run claims the swap's output"
    );
    assert_eq!(
        store.reservation_ids(ReservationPurpose::Swap).await?,
        [reservation.id]
    );

    assert_restart_completes_swap(&fixture, &store, leaf_to_swap, DEPOSIT_SATS).await
}

/// The first run stops once the daemon took the swap, with its output unclaimed.
#[tokio::test]
#[test_log::test]
async fn test_leftover_swap_completed_before_its_claim() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;

    let fixture = setup_swap_fixture().await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let (leaf_to_swap, ..) =
        stop_swap_before_its_claim(&fixture, &store, DEPOSIT_SATS, ReservationPurpose::Swap)
            .await?;

    assert_restart_completes_swap(&fixture, &store, &leaf_to_swap, DEPOSIT_SATS).await
}

#[tokio::test]
#[test_log::test]
async fn test_wallet_sync_resumes_a_leftover_swap() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;

    let fixture = setup_swap_fixture().await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let (leaf_to_swap, ..) =
        stop_swap_before_its_claim(&fixture, &store, DEPOSIT_SATS, ReservationPurpose::Swap)
            .await?;

    // Background processing stays off: its startup task resumes swaps too, which
    // would let this pass without `sync` doing so.
    let wallet = restarted_wallet(&fixture, store.clone()).await?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        wallet.sync().await?;
        let pending = store.reservation_ids(ReservationPurpose::Swap).await?;
        if pending.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the wallet's sync never completed the swap of leaf {leaf_to_swap}: still reserved \
             {pending:?}"
        );
        tokio::time::sleep(POLL).await;
    }

    assert_swap_replaced(&store.get_leaves().await?, &leaf_to_swap, DEPOSIT_SATS);
    Ok(())
}

/// The run stops in a payment. The sync brings the output of its swap back and leaves
/// the payment's reservation as it is.
#[tokio::test]
#[test_log::test]
async fn test_wallet_sync_resumes_a_leftover_payment_swap() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;

    let fixture = setup_swap_fixture().await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let (swapped, ..) =
        stop_swap_before_its_claim(&fixture, &store, DEPOSIT_SATS, ReservationPurpose::Payment)
            .await?;

    // Background processing stays off: its startup task resumes swaps too, which
    // would let this pass without `sync` doing so.
    let wallet = restarted_wallet(&fixture, store.clone()).await?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let leaves = loop {
        wallet.sync().await?;
        let leaves = store.get_leaves().await?;
        if leaves.available_balance() == DEPOSIT_SATS {
            break leaves;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the wallet's sync never brought back the output of the payment's swap of leaf \
             {swapped}: {} of {DEPOSIT_SATS} sats available",
            leaves.available_balance()
        );
        tokio::time::sleep(POLL).await;
    };

    assert!(
        leaves.available.iter().all(|leaf| leaf.id != swapped),
        "the swapped leaf {swapped} is available again"
    );
    assert!(
        leaves.reserved_for_swap.is_empty(),
        "leaves are reserved for a swap"
    );
    let reserved: Vec<&TreeNodeId> = leaves
        .reserved_for_payment
        .iter()
        .map(|leaf| &leaf.id)
        .collect();
    assert_eq!(
        reserved,
        [&swapped],
        "the payment's reservation is not as the stopped run left it"
    );
    Ok(())
}

#[tokio::test]
#[test_log::test]
async fn test_wallet_startup_resumes_a_leftover_swap() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;

    let fixture = setup_swap_fixture().await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let (leaf_to_swap, swap_service, transfer_id) =
        stop_swap_before_its_claim(&fixture, &store, DEPOSIT_SATS, ReservationPurpose::Swap)
            .await?;

    // The swap has to be claimable before the wallet starts, so that the startup
    // task's first look completes it.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let status = swap_service
            .swap_transfer_statuses(std::slice::from_ref(&transfer_id))
            .await?
            .remove(&transfer_id);
        if status == Some(TransferStatus::Completed) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the swap's transfer {transfer_id} never completed: last seen {status:?}"
        );
        tokio::time::sleep(POLL).await;
    }

    // No `sync` here: only the startup task may resume the swap.
    let wallet = restarted_wallet(&fixture, store.clone()).await?;
    wallet.start_background_processing().await;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let pending = store.reservation_ids(ReservationPurpose::Swap).await?;
        if pending.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the wallet's startup never completed the swap of leaf {leaf_to_swap}: still \
             reserved {pending:?}"
        );
        tokio::time::sleep(POLL).await;
    }

    assert_swap_replaced(&store.get_leaves().await?, &leaf_to_swap, DEPOSIT_SATS);
    Ok(())
}

/// Forwards `client`, and every later connection to `gate`, to `upstream`.
async fn open_gate(gate: TcpListener, mut client: TcpStream, upstream: String) -> Result<()> {
    loop {
        let mut server = TcpStream::connect(&upstream).await?;
        platform_utils::spawn(async move { copy_bidirectional(&mut client, &mut server).await });
        (client, _) = gate.accept().await?;
    }
}

/// The wallet starts while the swap is still on its way, so the startup task's first
/// look has nothing to complete yet.
#[tokio::test]
#[test_log::test]
async fn test_wallet_startup_keeps_resuming_a_swap_on_its_way() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;
    /// Ample for the startup task's first look, which takes a fraction of a second.
    const FIRST_LOOK: Duration = Duration::from_secs(2);

    let mut fixture = setup_swap_fixture().await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());

    let gate = TcpListener::bind("127.0.0.1:0").await?;
    let gated_url = format!("http://{}", gate.local_addr()?);
    let daemon_url = std::mem::replace(&mut fixture.ssp_config.base_url, gated_url);
    let daemon = daemon_url
        .strip_prefix("http://")
        .context("the daemon is not on plain HTTP")?
        .to_string();

    let start_wallet = async {
        // The swap calls the daemon only once its leaves are handed over, and the
        // daemon does not see the call before the gate opens.
        let (call, _) = gate.accept().await?;
        // No `sync` here: only the startup task may resume the swap.
        let wallet = restarted_wallet(&fixture, store.clone()).await?;
        wallet.start_background_processing().await;
        tokio::time::sleep(FIRST_LOOK).await;
        platform_utils::spawn(open_gate(gate, call, daemon));
        Ok(wallet)
    };
    let ((leaf_to_swap, ..), _wallet) = tokio::try_join!(
        stop_swap_before_its_claim(&fixture, &store, DEPOSIT_SATS, ReservationPurpose::Swap),
        start_wallet
    )?;

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !store
        .reservation_ids(ReservationPurpose::Swap)
        .await?
        .is_empty()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the wallet's startup never completed the swap of leaf {leaf_to_swap}"
        );
        tokio::time::sleep(POLL).await;
    }

    assert_swap_replaced(&store.get_leaves().await?, &leaf_to_swap, DEPOSIT_SATS);
    Ok(())
}

/// A restart looks a leftover swap up by the id of its reservation, so the leaf
/// optimizer has to swap under that id.
#[tokio::test]
#[test_log::test]
async fn test_leaf_optimizer_swaps_under_its_reservation_id() -> Result<()> {
    // Its optimal leaves are one of each denomination up to 1024, which the stocked
    // pool holds, so one swap is planned.
    const DEPOSIT_SATS: u64 = 2047;

    let fixture = setup_swap_fixture().await?;
    deposit_with_amount(
        &fixture.alice_wallet,
        &fixture.fixtures.bitcoind,
        DEPOSIT_SATS,
    )
    .await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let wallet = restarted_wallet(&fixture, store.clone()).await?;
    wallet.sync().await?;

    // The reservation is stored only while the swap runs.
    let mut reservation_ids = std::collections::HashSet::new();
    let optimization = wallet.optimize_leaves(Some(1));
    tokio::pin!(optimization);
    loop {
        tokio::select! {
            outcome = &mut optimization => {
                outcome?;
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(5)) => {
                reservation_ids.extend(store.reservation_ids(ReservationPurpose::Swap).await?);
            }
        }
    }

    assert_eq!(reservation_ids.len(), 1, "one round makes one swap");
    let transfer_ids: Vec<String> = fixture
        .swaps()
        .await?
        .into_iter()
        .map(|swap| swap.user_transfer_id)
        .collect();
    assert!(
        reservation_ids.iter().all(|id| transfer_ids.contains(id)),
        "the daemon has no swap under the reservation's id {reservation_ids:?}: {transfer_ids:?}"
    );
    Ok(())
}

/// A restart looks the swap of a stopped payment up by the id of its reservation, so a
/// payment has to swap under that id.
#[tokio::test]
#[test_log::test]
async fn test_a_payment_swaps_under_its_reservation_id() -> Result<()> {
    const DEPOSIT_SATS: u64 = 3072;
    const PAYMENT_SATS: u64 = 1000;

    let fixture = setup_swap_fixture().await?;
    deposit_with_amount(
        &fixture.alice_wallet,
        &fixture.fixtures.bitcoind,
        DEPOSIT_SATS,
    )
    .await?;
    let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::default());
    let wallet = restarted_wallet(&fixture, store.clone()).await?;
    wallet.sync().await?;

    let receiver = SparkWallet::connect(
        fixture.fixtures.create_wallet_config().await?,
        Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer_bob()))),
    )
    .await?
    .get_spark_address()?;

    // The reservation is stored only while the payment runs.
    let mut reservation_ids = std::collections::HashSet::new();
    let payment = wallet.transfer(PAYMENT_SATS, &receiver, None);
    tokio::pin!(payment);
    loop {
        tokio::select! {
            outcome = &mut payment => {
                outcome?;
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(5)) => {
                reservation_ids.extend(store.reservation_ids(ReservationPurpose::Payment).await?);
            }
        }
    }

    assert_eq!(reservation_ids.len(), 1, "one payment makes one swap");
    let transfer_ids: Vec<String> = fixture
        .swaps()
        .await?
        .into_iter()
        .map(|swap| swap.user_transfer_id)
        .collect();
    assert!(
        reservation_ids.iter().all(|id| transfer_ids.contains(id)),
        "the daemon has no swap under the reservation's id {reservation_ids:?}: {transfer_ids:?}"
    );
    Ok(())
}
