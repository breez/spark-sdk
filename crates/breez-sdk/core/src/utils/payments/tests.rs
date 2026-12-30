use super::*;
use crate::{
    ConversionInfo, ConversionStatus, SparkHtlcDetails, SparkHtlcStatus,
    models::{
        ConversionDetails, ConversionProvider, Payment, PaymentDetails, PaymentMethod,
        PaymentStatus, PaymentTokenMetadata, PaymentType, TokenTransactionType,
    },
};

#[test]
fn a_transfer_claimed_after_the_balance_was_read_still_counts_as_missing() {
    let account_info = CachedAccountInfo {
        pending_claims: 60,
        ..Default::default()
    };

    assert_eq!(account_info.claims_missing(0), 60);
    assert_eq!(account_info.claims_missing(75), 75);
}

#[test]
fn a_balance_saved_without_a_claim_count_can_be_read() {
    let saved = r#"{"balance_sats":21,"token_balances":{}}"#;

    let account_info: CachedAccountInfo = serde_json::from_str(saved).unwrap();

    assert_eq!(account_info.balance_sats, 21);
    assert_eq!(account_info.pending_claims, 0);
}

fn test_token_metadata() -> PaymentTokenMetadata {
    PaymentTokenMetadata {
        identifier: "token123".to_string(),
        issuer_public_key: "02abcdef".to_string(),
        name: "USD Balance".to_string(),
        ticker: "USDB".to_string(),
        decimals: 6,
        max_supply: 21_000_000,
        is_freezable: false,
    }
}

fn amm_info() -> ConversionInfo {
    ConversionInfo::Amm {
        pool_id: "pool_1".to_string(),
        conversion_id: "conv_1".to_string(),
        status: ConversionStatus::Completed,
        fee: Some(10),
        purpose: None,
        amount_adjustment: None,
        degradation: None,
    }
}

fn test_htlc_details() -> SparkHtlcDetails {
    SparkHtlcDetails {
        payment_hash: "hash123".to_string(),
        preimage: None,
        expiry_time: 0,
        status: SparkHtlcStatus::PreimageShared,
    }
}

fn token_child(id: &str, ptype: PaymentType) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: ptype,
        status: PaymentStatus::Completed,
        amount: 1_500_000,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: test_token_metadata(),
            tx_hash: "tx_1".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: Some(amm_info()),
        }),
        conversion_details: None,
    }
}

fn spark_child(id: &str, ptype: PaymentType) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: ptype,
        status: PaymentStatus::Completed,
        amount: 1_500,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(amm_info()),
        }),
        conversion_details: None,
    }
}

fn boltz_info() -> ConversionInfo {
    ConversionInfo::Boltz {
        swap_id: "swap_1".to_string(),
        chain: "solana".to_string(),
        chain_id: None,
        asset: "USDT".to_string(),
        asset_contract: None,
        recipient_address: "So1ana".to_string(),
        invoice: "lnbc1000n1p".to_string(),
        invoice_amount_sats: 100_000,
        asset_amount_in: Some(1_500_000),
        estimated_out: 1_450_000,
        delivered_amount: None,
        bridge_ref: None,
        status: ConversionStatus::Completed,
        fee_amount: Some(50_000),
        service_fee_amount: Some(1_500),
        service_fee_asset: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
    }
}

fn orchestra_info() -> ConversionInfo {
    ConversionInfo::Orchestra {
        order_id: "ord_1".to_string(),
        quote_id: "q_1".to_string(),
        chain: "base".to_string(),
        chain_id: None,
        asset: "USDC".to_string(),
        asset_contract: None,
        recipient_address: "0x1234".to_string(),
        asset_amount_in: Some(100_000_000),
        estimated_out: 99_500_000,
        delivered_amount: None,
        external_tx_hash: None,
        refund_tx_hash: None,
        status: ConversionStatus::Pending,
        fee_amount: Some(500_000),
        service_fee_amount: Some(500),
        service_fee_asset: Some("USDC".to_string()),
        service_fee_asset_decimals: Some(6),
        read_token: None,
        asset_decimals: 6,
    }
}

fn parent_send_lightning(info: ConversionInfo) -> Payment {
    Payment {
        id: "parent_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 3,
        timestamp: 1000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: None,
            invoice: "lnbc1000n1p".to_string(),
            destination_pubkey: "02abc".to_string(),
            htlc_details: test_htlc_details(),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: Some(info),
        }),
        conversion_details: Some(ConversionDetails {
            status: ConversionStatus::Completed,
            conversions: vec![],
        }),
    }
}

fn parent_send_no_crosschain() -> Payment {
    Payment {
        id: "parent_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1_500,
        fees: 3,
        timestamp: 1000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: None,
            invoice: "lnbc1000n1p".to_string(),
            destination_pubkey: "02abc".to_string(),
            htlc_details: test_htlc_details(),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: Some(ConversionDetails {
            status: ConversionStatus::Completed,
            conversions: vec![],
        }),
    }
}

fn parent_receive_no_crosschain() -> Payment {
    Payment {
        id: "parent_1".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 1_500,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: Some(ConversionDetails {
            status: ConversionStatus::Completed,
            conversions: vec![],
        }),
    }
}

// --- build_conversions ordering tests ---

#[test]
fn send_amm_only() {
    let parent = parent_send_no_crosschain();
    let children = vec![
        token_child("c_send", PaymentType::Send),
        spark_child("c_recv", PaymentType::Receive),
    ];

    let conversions = build_conversions(&parent, Some(&children));
    assert_eq!(conversions.len(), 1);
    assert_eq!(conversions[0].provider, ConversionProvider::Amm);
}

#[test]
fn send_crosschain_only() {
    let parent = parent_send_lightning(orchestra_info());
    let conversions = build_conversions(&parent, None);
    assert_eq!(conversions.len(), 1);
    assert_eq!(conversions[0].provider, ConversionProvider::Orchestra);
}

#[test]
fn send_combined_amm_then_crosschain() {
    let parent = parent_send_lightning(boltz_info());
    let children = vec![
        token_child("c_send", PaymentType::Send),
        spark_child("c_recv", PaymentType::Receive),
    ];

    let conversions = build_conversions(&parent, Some(&children));
    assert_eq!(conversions.len(), 2);
    assert_eq!(
        conversions[0].provider,
        ConversionProvider::Amm,
        "AMM should be first for sends"
    );
    assert_eq!(
        conversions[1].provider,
        ConversionProvider::Boltz,
        "Cross-chain should be second for sends"
    );
}

#[test]
fn receive_amm_only() {
    let parent = parent_receive_no_crosschain();
    let children = vec![
        spark_child("c_send", PaymentType::Send),
        token_child("c_recv", PaymentType::Receive),
    ];

    let conversions = build_conversions(&parent, Some(&children));
    assert_eq!(conversions.len(), 1);
    assert_eq!(conversions[0].provider, ConversionProvider::Amm);
}

#[test]
fn receive_combined_crosschain_then_amm() {
    let mut parent = parent_receive_no_crosschain();
    // Add orchestra info to the receive parent
    parent.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: Some(orchestra_info()),
    });
    let children = vec![
        spark_child("c_send", PaymentType::Send),
        token_child("c_recv", PaymentType::Receive),
    ];

    let conversions = build_conversions(&parent, Some(&children));
    assert_eq!(conversions.len(), 2);
    assert_eq!(
        conversions[0].provider,
        ConversionProvider::Orchestra,
        "Cross-chain should be first for receives"
    );
    assert_eq!(
        conversions[1].provider,
        ConversionProvider::Amm,
        "AMM should be second for receives"
    );
}

#[test]
fn pending_no_children() {
    let mut parent = parent_send_no_crosschain();
    parent.conversion_details = Some(ConversionDetails {
        status: ConversionStatus::Pending,
        conversions: vec![],
    });

    let conversions = build_conversions(&parent, None);
    assert!(conversions.is_empty());
}

/// A receive whose conversion is still running carries only its sent leg,
/// which describes no conversion until the delivery arrives.
#[test]
fn a_lone_sent_leg_still_running_builds_no_conversion() {
    let parent = spark_child("received", PaymentType::Receive);
    let mut deposit = spark_child("deposit", PaymentType::Send);
    if let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = &mut deposit.details
    {
        *conversion_info = Some(with_status(amm_info(), ConversionStatus::Pending));
    }

    assert!(build_conversions(&parent, Some(&[deposit])).is_empty());
}

/// A receive whose own conversion failed carries only its sent leg, which
/// is no conversion of the receive.
#[test]
fn a_lone_failed_sent_leg_under_a_plain_receive_builds_no_conversion() {
    let mut parent = spark_child("received", PaymentType::Receive);
    if let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = &mut parent.details
    {
        *conversion_info = None;
    }
    let mut deposit = spark_child("deposit", PaymentType::Send);
    if let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = &mut deposit.details
    {
        *conversion_info = Some(with_status(amm_info(), ConversionStatus::RefundNeeded));
    }

    assert!(build_conversions(&parent, Some(&[deposit])).is_empty());
}

/// An auto-conversion's received token pairs with its settled sent leg.
#[test]
fn a_lone_settled_sent_leg_pairs_with_its_parent() {
    let parent = token_child("received", PaymentType::Receive);
    let children = vec![spark_child("deposit", PaymentType::Send)];

    assert_eq!(build_conversions(&parent, Some(&children)).len(), 1);
}

// --- apply_conversion_details status roll-up tests ---

fn with_status(mut info: ConversionInfo, status: ConversionStatus) -> ConversionInfo {
    *info.status_mut() = status;
    info
}

fn amm_children() -> Vec<Payment> {
    vec![
        token_child("c_send", PaymentType::Send),
        spark_child("c_recv", PaymentType::Receive),
    ]
}

/// Overall status of an AMM-funded send with a stored status of `stored`
/// and a cross-chain leg at `crosschain`.
fn rolled_up_status(stored: ConversionStatus, crosschain: ConversionStatus) -> ConversionStatus {
    let mut parent = parent_send_lightning(with_status(orchestra_info(), crosschain));
    parent.conversion_details = Some(ConversionDetails {
        status: stored,
        conversions: vec![],
    });
    apply_conversion_details(&mut parent, Some(&amm_children()));
    let details = parent.conversion_details.unwrap();
    assert_eq!(details.conversions.len(), 2);
    details.status
}

#[test]
fn rollup_completed_send_takes_unfinished_crosschain_status() {
    for crosschain in [
        ConversionStatus::Pending,
        ConversionStatus::Failed,
        ConversionStatus::Refunded,
    ] {
        assert_eq!(
            rolled_up_status(ConversionStatus::Completed, crosschain.clone()),
            crosschain
        );
    }
}

#[test]
fn rollup_completed_send_stays_completed_when_crosschain_completes() {
    assert_eq!(
        rolled_up_status(ConversionStatus::Completed, ConversionStatus::Completed),
        ConversionStatus::Completed
    );
}

#[test]
fn rollup_keeps_unfinished_stored_status() {
    assert_eq!(
        rolled_up_status(ConversionStatus::Pending, ConversionStatus::Completed),
        ConversionStatus::Pending
    );
}

#[test]
fn rollup_leaves_receives_unchanged() {
    let mut parent = parent_receive_no_crosschain();
    parent.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: Some(orchestra_info()),
    });
    let children = vec![
        spark_child("c_send", PaymentType::Send),
        token_child("c_recv", PaymentType::Receive),
    ];
    apply_conversion_details(&mut parent, Some(&children));
    assert_eq!(
        parent.conversion_details.unwrap().status,
        ConversionStatus::Completed
    );
}

#[test]
fn rollup_derives_status_without_a_stored_one() {
    let mut payment = parent_send_lightning(orchestra_info());
    payment.conversion_details = None;
    apply_conversion_details(&mut payment, None);
    assert_eq!(
        payment.conversion_details.unwrap().status,
        ConversionStatus::Pending
    );
}

/// Storage is required by the signature but unreachable on this path: with
/// `conversion_details` unset the child lookup is skipped, which is what
/// makes the send and idempotent-replay call sites safe to run inline.
#[cfg(feature = "sqlite")]
fn test_storage() -> Arc<dyn Storage> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("breez-enrich-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(crate::SqliteStorage::new(&dir).unwrap())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn enrich_derives_conversion_details_for_a_crosschain_send() {
    let mut payment = spark_child("p1", PaymentType::Send);
    payment.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: Some(orchestra_info()),
    });
    payment.conversion_details = None;

    enrich_payment_conversions(&mut payment, &test_storage())
        .await
        .unwrap();

    let details = payment
        .conversion_details
        .expect("cross-chain info should derive conversion details");
    assert_eq!(details.conversions.len(), 1);
    assert_eq!(
        details.conversions[0].provider,
        crate::models::ConversionProvider::Orchestra
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn enrich_is_a_noop_without_conversion_info() {
    let mut payment = spark_child("p1", PaymentType::Send);
    payment.conversion_details = None;

    enrich_payment_conversions(&mut payment, &test_storage())
        .await
        .unwrap();

    assert!(payment.conversion_details.is_none());
}

#[test]
fn amm_children_are_looked_up_for_stored_status_or_an_amm_receive() {
    assert!(may_have_amm_children(&parent_send_no_crosschain()));
    assert!(may_have_amm_children(&spark_child(
        "r",
        PaymentType::Receive
    )));
    assert!(!may_have_amm_children(&token_child("s", PaymentType::Send)));

    let mut crosschain_receive = spark_child("x", PaymentType::Receive);
    crosschain_receive.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: Some(orchestra_info()),
    });
    assert!(!may_have_amm_children(&crosschain_receive));
}

/// A self-transfer as `send_payment` stores it: both legs carry AMM info,
/// the received leg has no stored status, and the sent leg is linked to it.
#[cfg(feature = "sqlite")]
async fn store_self_transfer(storage: &Arc<dyn Storage>, link_sent_leg: bool) {
    for payment in [
        spark_child("recv_1", PaymentType::Receive),
        token_child("sent_1", PaymentType::Send),
    ] {
        storage.apply_payment_update(payment).await.unwrap();
    }
    for (id, parent) in [
        ("recv_1", None),
        ("sent_1", link_sent_leg.then(|| "recv_1".to_string())),
    ] {
        storage
            .insert_payment_metadata(
                id.to_string(),
                PaymentMetadata {
                    parent_payment_id: parent,
                    conversion_info: Some(amm_info()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn self_transfer_receive_reports_its_amm_conversion() {
    let storage = test_storage();
    store_self_transfer(&storage, true).await;

    let payment = get_payment_with_conversion_details("recv_1".to_string(), storage)
        .await
        .unwrap();

    let details = payment
        .conversion_details
        .expect("the linked sent leg should give conversion details");
    assert_eq!(details.status, ConversionStatus::Completed);
    assert_eq!(details.conversions.len(), 1);
    let conversion = &details.conversions[0];
    assert_eq!(conversion.provider, ConversionProvider::Amm);
    assert_eq!(
        conversion.from.amount, 1_500_000,
        "from is the sent token leg"
    );
    assert_eq!(conversion.to.amount, 1_500, "to is the received sats leg");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn amm_receive_without_a_linked_leg_has_no_conversion_details() {
    let storage = test_storage();
    store_self_transfer(&storage, false).await;

    let payment = get_payment_with_conversion_details("recv_1".to_string(), storage)
        .await
        .unwrap();

    assert!(payment.conversion_details.is_none());
}

/// An AMM-funded cross-chain send as `complete_conversion_and_send` stores
/// it: AMM children linked to the send, and a stored `Completed` status
/// written once the AMM leg finishes, while the cross-chain leg is still
/// in flight.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn stored_send_reports_the_crosschain_leg_status() {
    let storage = test_storage();
    let mut send = spark_child("send_1", PaymentType::Send);
    send.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: None,
    });
    for payment in [
        send,
        token_child("c_send", PaymentType::Send),
        spark_child("c_recv", PaymentType::Receive),
    ] {
        storage.apply_payment_update(payment).await.unwrap();
    }
    for child in ["c_send", "c_recv"] {
        storage
            .insert_payment_metadata(
                child.to_string(),
                PaymentMetadata {
                    parent_payment_id: Some("send_1".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let set_crosschain_status = |status| {
        let storage = Arc::clone(&storage);
        async move {
            storage
                .insert_payment_metadata(
                    "send_1".to_string(),
                    PaymentMetadata {
                        conversion_info: Some(with_status(orchestra_info(), status)),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
    };
    set_crosschain_status(ConversionStatus::Pending).await;
    storage
        .insert_payment_metadata(
            "send_1".to_string(),
            PaymentMetadata {
                conversion_status: Some(ConversionStatus::Completed),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    for status in [
        ConversionStatus::Pending,
        ConversionStatus::Failed,
        ConversionStatus::Completed,
    ] {
        set_crosschain_status(status.clone()).await;
        let payment =
            get_payment_with_conversion_details("send_1".to_string(), Arc::clone(&storage))
                .await
                .unwrap();
        let details = payment.conversion_details.unwrap();
        assert_eq!(details.conversions.len(), 2, "AMM and cross-chain legs");
        assert_eq!(details.status, status);
    }
}

#[cfg(feature = "sqlite")]
struct CapturingListener {
    events: Arc<std::sync::Mutex<Vec<SdkEvent>>>,
}

#[cfg(feature = "sqlite")]
#[macros::async_trait]
impl crate::events::EventListener for CapturingListener {
    async fn on_event(&self, event: SdkEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[cfg(feature = "sqlite")]
async fn emitter_with_capture() -> (EventEmitter, Arc<std::sync::Mutex<Vec<SdkEvent>>>) {
    let emitter = EventEmitter::new(false);
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    emitter
        .add_external_listener(Box::new(CapturingListener {
            events: Arc::clone(&events),
        }))
        .await;
    (emitter, events)
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn metadata_updated_carries_the_stored_payment() {
    let storage = test_storage();
    let payment = parent_send_no_crosschain();
    storage.apply_payment_update(payment.clone()).await.unwrap();
    let (emitter, events) = emitter_with_capture().await;

    emit_payment_metadata_updated(&storage, &emitter, &payment.id).await;

    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        SdkEvent::PaymentMetadataUpdated { payment: p } if p.id == payment.id
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn metadata_updated_is_silent_for_an_unknown_payment() {
    let storage = test_storage();
    let (emitter, events) = emitter_with_capture().await;

    emit_payment_metadata_updated(&storage, &emitter, "missing").await;

    assert!(events.lock().unwrap().is_empty());
}

/// Preimage the AES fixture is encrypted with, as the hex the payment
/// stores it in.
#[cfg(feature = "sqlite")]
const AES_PREIMAGE: [u8; 32] = [7; 32];

#[cfg(feature = "sqlite")]
fn aes_success_action() -> crate::SuccessAction {
    let iv = [9u8; 16];
    let ciphertext = breez_sdk_common::lnurl::pay::AesSuccessActionData::encrypt(
        &AES_PREIMAGE,
        &iv,
        "your code is 1234",
    )
    .unwrap();
    crate::SuccessAction::Aes {
        data: crate::AesSuccessActionData {
            description: "Voucher".to_string(),
            ciphertext,
            iv: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, iv),
        },
    }
}

/// An LNURL send as a sync finds it after its own send call was lost:
/// the LNURL info saved before sending, and the payment completed with
/// its preimage.
#[cfg(feature = "sqlite")]
async fn store_recovered_lnurl_send(
    storage: &Arc<dyn Storage>,
    status: PaymentStatus,
    raw_success_action: crate::SuccessAction,
) -> Payment {
    storage
        .insert_payment_metadata(
            "recovered".to_string(),
            PaymentMetadata {
                lnurl_pay_info: Some(crate::LnurlPayInfo {
                    ln_address: Some("shop@example.com".to_string()),
                    raw_success_action: Some(raw_success_action),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut payment = parent_send_no_crosschain();
    payment.id = "recovered".to_string();
    payment.status = status;
    if let Some(PaymentDetails::Lightning {
        htlc_details,
        conversion_info,
        ..
    }) = &mut payment.details
    {
        htlc_details.preimage =
            (status == PaymentStatus::Completed).then(|| hex::encode(AES_PREIMAGE));
        *conversion_info = None;
    }
    payment
}

#[cfg(feature = "sqlite")]
fn stored_success_action(payment: &Payment) -> Option<crate::SuccessActionProcessed> {
    match &payment.details {
        Some(PaymentDetails::Lightning {
            lnurl_pay_info: Some(info),
            ..
        }) => info.processed_success_action.clone(),
        _ => None,
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_synced_lnurl_send_gets_its_success_action_decrypted() {
    let storage = test_storage();
    let payment =
        store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action()).await;
    let (emitter, events) = emitter_with_capture().await;

    record_payment_update(&storage, &emitter, payment, true).await;

    let expected = Some(crate::SuccessActionProcessed::Aes {
        result: crate::AesSuccessActionDataResult::Decrypted {
            data: crate::AesSuccessActionDataDecrypted {
                description: "Voucher".to_string(),
                plaintext: "your code is 1234".to_string(),
            },
        },
    });
    let stored = storage
        .get_payment_by_id("recovered".to_string())
        .await
        .unwrap();
    assert_eq!(stored_success_action(&stored), expected);
    let events = events.lock().unwrap();
    assert!(matches!(
        &events[..],
        [SdkEvent::PaymentSucceeded { payment }] if stored_success_action(payment) == expected
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_paid_send_stored_directly_gets_its_success_action_decrypted() {
    let storage = test_storage();
    let payment =
        store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action()).await;

    store_sent_payment(&storage, &payment).await;

    let stored = storage
        .get_payment_by_id("recovered".to_string())
        .await
        .unwrap();
    assert!(matches!(
        stored_success_action(&stored),
        Some(crate::SuccessActionProcessed::Aes {
            result: crate::AesSuccessActionDataResult::Decrypted { .. }
        })
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_pending_lnurl_send_keeps_its_success_action_raw() {
    let storage = test_storage();
    // A message needs no preimage, so only the payment status holds it back.
    let action = crate::SuccessAction::Message {
        data: crate::MessageSuccessActionData {
            message: "thanks".to_string(),
        },
    };
    let payment = store_recovered_lnurl_send(&storage, PaymentStatus::Pending, action).await;
    let (emitter, _events) = emitter_with_capture().await;

    record_payment_update(&storage, &emitter, payment, true).await;

    let stored = storage
        .get_payment_by_id("recovered".to_string())
        .await
        .unwrap();
    assert_eq!(stored_success_action(&stored), None);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn an_already_processed_success_action_is_left_alone() {
    let storage = test_storage();
    let payment =
        store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action()).await;
    let message = crate::SuccessActionProcessed::Message {
        data: crate::MessageSuccessActionData {
            message: "thanks".to_string(),
        },
    };
    storage
        .insert_payment_metadata(
            "recovered".to_string(),
            PaymentMetadata {
                lnurl_pay_info: Some(crate::LnurlPayInfo {
                    raw_success_action: Some(aes_success_action()),
                    processed_success_action: Some(message.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (emitter, _events) = emitter_with_capture().await;

    record_payment_update(&storage, &emitter, payment, true).await;

    let stored = storage
        .get_payment_by_id("recovered".to_string())
        .await
        .unwrap();
    assert_eq!(stored_success_action(&stored), Some(message));
}
