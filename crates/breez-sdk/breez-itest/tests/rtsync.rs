use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rand::RngCore;
use rstest::*;
use tokio::time::Instant;
use tracing::{info, warn};

// ---------------------
// Fixtures
// ---------------------

/// Fixture: DataSync service for RTSync testing
#[fixture]
async fn data_sync_fixture() -> DataSyncFixture {
    DataSyncFixture::new()
        .await
        .expect("Failed to start DataSync service")
}

/// Fixture: Alice seed fixture
#[fixture]
fn alice_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut seed);
    seed
}

// ---------------------
// Helper Functions
// ---------------------

/// A wallet with identity `seed` that syncs through `data_sync`, and registers
/// lightning addresses with `lnurl` when given one.
async fn create_sdk_with_rtsync(
    env: &Environment,
    seed: [u8; 32],
    data_sync: &Arc<DataSyncFixture>,
    lnurl: Option<&Arc<LnurlFixture>>,
) -> Result<SdkInstance> {
    let sync_url = data_sync.grpc_url().to_string();
    let lnurl_domain = lnurl.map(|lnurl| lnurl.http_url().to_string());
    let mut sdk = env
        .create_wallet_from_seed(seed, move |config| {
            config.sync_interval_secs = 1;
            config.real_time_sync_server_url = Some(sync_url);
            config.lnurl_domain = lnurl_domain;
        })
        .await?;
    sdk.data_sync_fixture = Some(Arc::clone(data_sync));
    sdk.lnurl_fixture = lnurl.cloned();
    Ok(sdk)
}

/// Bob's wallet, which registers lightning addresses with `lnurl`.
async fn create_bob_sdk(env: &Environment, lnurl: &Arc<LnurlFixture>) -> Result<SdkInstance> {
    let lnurl_domain = lnurl.http_url().to_string();
    let mut sdk = env
        .create_wallet_with(move |config| {
            config.sync_interval_secs = 1;
            config.lnurl_domain = Some(lnurl_domain);
        })
        .await?;
    sdk.lnurl_fixture = Some(Arc::clone(lnurl));
    Ok(sdk)
}

/// Registers the `bob` lightning address for `bob` and returns it.
async fn register_bob_lightning_address(bob: &SdkInstance, description: &str) -> Result<String> {
    let address = bob
        .sdk
        .register_lightning_address(RegisterLightningAddressRequest {
            username: "bob".to_string(),
            description: Some(description.to_string()),
        })
        .await?
        .lightning_address;
    info!("Bob's Lightning address: {address}");
    Ok(address)
}

/// Funds `alice`, pays `address` from it and returns the payment id.
async fn fund_and_pay_lightning_address(
    alice: &mut SdkInstance,
    address: &str,
    comment: &str,
) -> Result<String> {
    // Another instance of the same wallet may claim the deposit
    receive_and_fund(alice, 50_000, false).await?;
    info!("Alice funded with sats");

    let InputType::LightningAddress(details) = alice.sdk.parse(address).await? else {
        anyhow::bail!("Expected Lightning address");
    };

    let prepare_response = alice
        .sdk
        .prepare_lnurl_pay(PrepareLnurlPayRequest {
            amount: 10_000,
            pay_request: details.pay_request,
            comment: Some(comment.to_string()),
            validate_success_action_url: None,
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    info!(
        "Alice prepared payment for {} sats",
        prepare_response.amount_sats
    );

    let pay_response = alice
        .sdk
        .lnurl_pay(LnurlPayRequest {
            prepare_response,
            idempotency_key: None,
        })
        .await?;
    info!("Alice initiated payment to Bob");

    wait_for_payment_succeeded_event(&mut alice.events, PaymentType::Send, 30).await?;
    info!("Alice's payment completed");
    Ok(pay_response.payment.id)
}

/// The LNURL details of `payment_id`, once `sdk` has both the payment and a
/// contact named `name`.
async fn synced_lnurl_info(sdk: &BreezSdk, name: &str, payment_id: &str) -> Result<LnurlPayInfo> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let contacts = sdk
            .list_contacts(ListContactsRequest {
                offset: None,
                limit: None,
            })
            .await?;
        // Fails until the instance has learned of the payment
        let payment = sdk
            .get_payment(GetPaymentRequest {
                payment_id: payment_id.to_string(),
            })
            .await
            .map(|response| response.payment);
        let has_contact = contacts.iter().any(|contact| contact.name == name);
        if has_contact
            && let Ok(Payment {
                details:
                    Some(PaymentDetails::Lightning {
                        lnurl_pay_info: Some(info),
                        ..
                    }),
                ..
            }) = &payment
        {
            return Ok(info.clone());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("Not synced: contacts {contacts:?}, payment {payment:?}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ---------------------
// Tests
// ---------------------

/// Test real-time synchronization of payment metadata between multiple SDK instances
/// using data-sync service.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_01_rtsync_lnurl_info_sync(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
    #[future] data_sync_fixture: DataSyncFixture,
    alice_seed: [u8; 32],
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_01_rtsync_lnurl_info_sync ===");

    let data_sync = Arc::new(data_sync_fixture.await);
    let mut alice1 = create_sdk_with_rtsync(&env, alice_seed, &data_sync, None).await?;
    let mut alice2 = create_sdk_with_rtsync(&env, alice_seed, &data_sync, None).await?;
    let lnurl = Arc::new(env.lnurl_server().await?);
    let bob = create_bob_sdk(&env, &lnurl).await?;

    let ln_address_description = "Bob's Lightning address description".to_string();
    let ln_address_comment = "Test payment".to_string();

    // Bob creates a Lightning address for receiving payments
    let bob_lightning_address =
        register_bob_lightning_address(&bob, &ln_address_description).await?;
    let payment_id =
        fund_and_pay_lightning_address(&mut alice1, &bob_lightning_address, &ln_address_comment)
            .await?;

    // Wait for data-sync to propagate payment metadata to Alice2
    wait_for_synced_event(&mut alice2.events, 30).await?;
    alice2.sdk.sync_wallet(SyncWalletRequest {}).await?;

    // Alice2 should now see the payment, including LNURL information
    let alice2_payment = alice2
        .sdk
        .get_payment(GetPaymentRequest { payment_id })
        .await?
        .payment;

    let Some(PaymentDetails::Lightning { lnurl_pay_info, .. }) = alice2_payment.details else {
        anyhow::bail!("Expected Lightning payment");
    };

    let Some(lnurl_pay_info) = lnurl_pay_info else {
        anyhow::bail!("Expected Lnurl pay info");
    };

    assert_eq!(lnurl_pay_info.ln_address, Some(bob_lightning_address));
    assert_eq!(lnurl_pay_info.comment, Some(ln_address_comment));
    assert_eq!(
        lnurl_pay_info.extract_description(),
        Some(ln_address_description)
    );

    info!("=== Test test_01_rtsync_lnurl_info_sync PASSED ===");
    Ok(())
}

/// Test real-time synchronization of lightning address changes between SDK instances.
/// Instance 1 registers a lightning address, instance 2 receives the change event.
/// Instance 1 deletes the address, instance 2 receives the deletion event.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_02_rtsync_lightning_address_sync(
    #[future] env: Result<Environment>,
    #[future] data_sync_fixture: DataSyncFixture,
    alice_seed: [u8; 32],
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_02_rtsync_lightning_address_sync ===");

    let data_sync = Arc::new(data_sync_fixture.await);
    let lnurl = Arc::new(env.lnurl_server().await?);

    // Create two instances from the same seed with rtsync + lnurl
    let alice1 = create_sdk_with_rtsync(&env, alice_seed, &data_sync, Some(&lnurl)).await?;
    let mut alice2 = create_sdk_with_rtsync(&env, alice_seed, &data_sync, Some(&lnurl)).await?;

    // Instance 1 registers a lightning address
    let registered = alice1
        .sdk
        .register_lightning_address(RegisterLightningAddressRequest {
            username: "alicesync".to_string(),
            description: Some("Alice's synced address".to_string()),
        })
        .await?;
    info!(
        "Alice1 registered lightning address: {}",
        registered.lightning_address
    );

    // Instance 2 should receive a LightningAddressChanged event
    let changed_addr = wait_for_lightning_address_changed_event(&mut alice2.events, 30).await?;
    let changed_addr = changed_addr.expect("Expected Some(address) after register");
    assert_eq!(changed_addr.lightning_address, registered.lightning_address);
    assert_eq!(changed_addr.username, registered.username);
    info!(
        "Alice2 received LightningAddressChanged: {}",
        changed_addr.lightning_address
    );

    // Verify alice2 can also fetch it via the API
    let alice2_addr = alice2.sdk.get_lightning_address().await?;
    assert_eq!(
        alice2_addr.as_ref().map(|a| &a.lightning_address),
        Some(&registered.lightning_address)
    );
    info!("Alice2 get_lightning_address matches");

    // Instance 1 deletes the lightning address
    alice1.sdk.delete_lightning_address().await?;
    info!("Alice1 deleted lightning address");

    // Instance 2 should receive a LightningAddressChanged event with None
    let deleted_addr = wait_for_lightning_address_changed_event(&mut alice2.events, 30).await?;
    assert!(
        deleted_addr.is_none(),
        "Expected None after delete, got: {deleted_addr:?}"
    );
    info!("Alice2 received LightningAddressChanged: None");

    // Verify alice2's API also returns None
    let alice2_addr = alice2.sdk.get_lightning_address().await?;
    assert!(
        alice2_addr.is_none(),
        "Expected None from get_lightning_address after delete"
    );
    info!("Alice2 get_lightning_address returns None");

    info!("=== Test test_02_rtsync_lightning_address_sync PASSED ===");
    Ok(())
}

/// A wallet that moves to another sync server takes its synced data along: an
/// instance that only knows the new server gets it.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_03_rtsync_switch_server(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
    alice_seed: [u8; 32],
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_03_rtsync_switch_server ===");
    if !env.can_restart_wallets() {
        warn!("Skipping test_03_rtsync_switch_server: restarting a wallet needs SQLite storage");
        return Ok(());
    }

    let first = Arc::new(data_sync_fixture().await);
    let second = Arc::new(data_sync_fixture().await);
    let mut alice = create_sdk_with_rtsync(&env, alice_seed, &first, None).await?;
    let lnurl = Arc::new(env.lnurl_server().await?);
    let bob = create_bob_sdk(&env, &lnurl).await?;

    let bob_lightning_address =
        register_bob_lightning_address(&bob, "Bob's Lightning address").await?;
    let payment_id =
        fund_and_pay_lightning_address(&mut alice, &bob_lightning_address, "Test payment").await?;
    alice
        .sdk
        .add_contact(AddContactRequest {
            name: "Bob".to_string(),
            payment_identifier: bob_lightning_address.clone(),
        })
        .await?;

    // The data has left Alice's queue once another instance has it, so only the
    // move to the second server can take it there
    let observer = create_sdk_with_rtsync(&env, alice_seed, &first, None).await?;
    synced_lnurl_info(&observer.sdk, "Bob", &payment_id).await?;
    observer.sdk.disconnect().await?;

    let second_url = second.grpc_url().to_string();
    let mut restarted = env
        .restart_wallet(alice, alice_seed, move |config| {
            config.sync_interval_secs = 1;
            config.real_time_sync_server_url = Some(second_url);
        })
        .await?;
    restarted.data_sync_fixture = Some(Arc::clone(&second));

    let newcomer = create_sdk_with_rtsync(&env, alice_seed, &second, None).await?;
    let lnurl_pay_info = synced_lnurl_info(&newcomer.sdk, "Bob", &payment_id).await?;
    assert_eq!(lnurl_pay_info.ln_address, Some(bob_lightning_address));

    info!("=== Test test_03_rtsync_switch_server PASSED ===");
    Ok(())
}
