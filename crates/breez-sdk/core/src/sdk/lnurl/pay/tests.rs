use super::validate_request;
use crate::{
    BitcoinNetwork, Bolt11Invoice, Bolt11InvoiceDetails, ConversionOptions, ConversionType,
    FeePolicy, LnurlPayRequestDetails, PaymentRequestSource, PrepareLnurlPayRequest,
    error::SdkError,
};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn pay_request_details() -> LnurlPayRequestDetails {
    LnurlPayRequestDetails {
        callback: "https://example.com/callback".to_string(),
        min_sendable: 1_000,
        max_sendable: 100_000_000_000,
        metadata_str: "[]".to_string(),
        comment_allowed: 0,
        domain: "example.com".to_string(),
        url: "https://example.com".to_string(),
        address: None,
        allows_nostr: None,
        nostr_pubkey: None,
    }
}

const BOLT11: &str = "lnbc_test";

fn invoice_details() -> Bolt11InvoiceDetails {
    Bolt11InvoiceDetails {
        amount_msat: Some(9_970_000),
        description: None,
        description_hash: None,
        expiry: 3_600,
        invoice: Bolt11Invoice {
            bolt11: BOLT11.to_string(),
            source: PaymentRequestSource {
                bip_21_uri: None,
                bip_353_address: None,
            },
        },
        min_final_cltv_expiry_delta: 18,
        network: BitcoinNetwork::Signet,
        payee_pubkey: "02aa".to_string(),
        payment_hash: "11".repeat(32),
        payment_secret: "33".repeat(32),
        routing_hints: Vec::new(),
        timestamp: 1_700_000_000,
    }
}

fn request_with(
    amount: u128,
    token_identifier: Option<&str>,
    fee_policy: Option<FeePolicy>,
) -> PrepareLnurlPayRequest {
    PrepareLnurlPayRequest {
        amount,
        pay_request: pay_request_details(),
        comment: None,
        validate_success_action_url: None,
        token_identifier: token_identifier.map(String::from),
        conversion_options: None,
        fee_policy,
    }
}

fn to_bitcoin_options() -> ConversionOptions {
    ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    }
}

fn from_bitcoin_options() -> ConversionOptions {
    ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    }
}

// ---- Amount ----

#[test_all]
fn test_validate_lnurl_pay_amount_zero_rejected() {
    let request = request_with(0, None, None);
    let result = validate_request(&request);
    assert!(result.is_err());
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(msg.contains("must be greater than 0"));
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_lnurl_pay_positive_amount_ok() {
    assert!(validate_request(&request_with(1_000, None, None)).is_ok());
}

// ---- FeesIncluded + FromBitcoin (shared rule) ----

#[test_all]
fn test_validate_lnurl_pay_fees_included_with_from_bitcoin_rejected() {
    let mut request = request_with(1_000, None, Some(FeePolicy::FeesIncluded));
    request.conversion_options = Some(from_bitcoin_options());
    let result = validate_request(&request);
    assert!(result.is_err());
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(msg.contains("FeesIncluded cannot be combined with FromBitcoin"));
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_lnurl_pay_fees_included_with_to_bitcoin_ok() {
    let mut request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
    request.conversion_options = Some(to_bitcoin_options());
    assert!(validate_request(&request).is_ok());
}

// ---- Token-denominated requires FeesIncluded ----

#[test_all]
fn test_validate_lnurl_pay_token_identifier_with_fees_excluded_rejected() {
    let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesExcluded));
    let result = validate_request(&request);
    assert!(result.is_err());
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(msg.contains("requires FeesIncluded"));
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_lnurl_pay_token_identifier_with_default_fee_policy_rejected() {
    // None defaults to FeesExcluded, which is rejected for token-denominated.
    let request = request_with(1_000, Some("token123"), None);
    let result = validate_request(&request);
    assert!(result.is_err());
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(msg.contains("requires FeesIncluded"));
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_lnurl_pay_token_identifier_with_fees_included_ok() {
    let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
    assert!(validate_request(&request).is_ok());
}

#[test_all]
fn test_validate_lnurl_pay_no_token_identifier_no_fee_policy_ok() {
    // Plain LNURL pay (no token, no fee policy): must work.
    assert!(validate_request(&request_with(1_000, None, None)).is_ok());
}

#[test_all]
fn test_metadata_payment_id() {
    use super::metadata_payment_id;
    use spark_wallet::TransferId;

    let key = TransferId::generate().to_string();
    let quoted = TransferId::generate();

    // The caller's key is the id and is sent, quoted or not.
    for quote in [None, Some(quoted.clone())] {
        assert_eq!(
            metadata_payment_id(Some(key.clone()), quote, false).unwrap(),
            (Some(key.clone()), Some(key.clone()))
        );
    }
    // An unkeyed quoted send stays unkeyed, under its quote's transfer.
    assert_eq!(
        metadata_payment_id(None, Some(quoted.clone()), false).unwrap(),
        (Some(quoted.to_string()), None)
    );
    // Any other unkeyed send gets a generated key.
    let (id, sent_key) = metadata_payment_id(None, None, false).unwrap();
    assert!(id.is_some());
    assert_eq!(id, sent_key);
    // A conversion saves after the send, and passes the key on as is.
    assert_eq!(
        metadata_payment_id(Some(key.clone()), Some(quoted), true).unwrap(),
        (None, Some(key))
    );
    assert!(metadata_payment_id(Some("not a uuid".to_string()), None, false).is_err());
}

#[test_all]
fn test_lnurl_send_amount_table() {
    use super::lnurl_send_amount;
    use crate::{ConversionEstimate, LightningFeeQuote, PrepareLnurlPayResponse};

    let prepared =
        |amount_sats: u64, amount_out: Option<u128>, quoted: bool| PrepareLnurlPayResponse {
            amount_sats,
            comment: None,
            pay_request: pay_request_details(),
            fee_sats: 30,
            invoice_details: invoice_details(),
            success_action: None,
            conversion_estimate: amount_out.map(|amount_out| ConversionEstimate {
                options: to_bitcoin_options(),
                amount_in: 1_000,
                amount_out,
                fee: 0,
                amount_adjustment: None,
            }),
            fee_policy: FeePolicy::FeesIncluded,
            fee_quote: quoted.then(|| LightningFeeQuote {
                serialized_manifest: String::new(),
                issuer_signature: String::new(),
                expires_at: 0,
                payment_msats: 0,
            }),
        };
    // (case, prepared_amount_sats, conversion_amount_out, quoted, receiver_amount_sats, expected)
    let cases = [
        ("no conversion", 10_000, None, false, 9_970, 9_970),
        // The quote's total is the prepared amount, the fee included.
        ("quoted, no conversion", 10_000, None, true, 9_970, 10_000),
        // The send adds the fee to the invoice amount, so 9_970 + 30 is
        // converted, not 10_030.
        (
            "min amount out with slack",
            10_000,
            Some(10_005),
            false,
            9_970,
            9_970,
        ),
        (
            "min amount out, one sat of slack",
            10_000,
            Some(10_001),
            false,
            9_970,
            9_970,
        ),
        // A quoted conversion's quote prices the invoice, and the send
        // adds its fee once, as unquoted.
        (
            "quoted, min amount out",
            10_000,
            Some(10_005),
            true,
            9_970,
            9_970,
        ),
        // Quoted exactly, as a token amount always is: the send takes
        // the fee out of what the conversion delivers.
        (
            "output equals prepared",
            10_000,
            Some(10_000),
            false,
            9_970,
            10_000,
        ),
        (
            "quoted, output equals prepared",
            10_000,
            Some(10_000),
            true,
            9_970,
            10_000,
        ),
        // Send all: the prepared amount adds the sat balance.
        ("send all", 12_000, Some(10_000), false, 11_970, 12_000),
    ];
    for (case, amount_sats, amount_out, quoted, receiver, expected) in cases {
        assert_eq!(
            lnurl_send_amount(&prepared(amount_sats, amount_out, quoted), receiver),
            expected,
            "{case}"
        );
    }
}

/// A retry of a sent payment, on an SDK whose operators and SSP are
/// unreachable, so anything that re-estimates the fee fails it.
#[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
mod replay {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use std::str::FromStr;

    use bitcoin::hashes::{Hash, sha256};
    use platform_utils::time::SystemTime;
    use spark_wallet::{
        LightningSendRoute, PayLightningInvoiceResult, PreimageRequest, PreimageRequestStatus,
        PublicKey, Transfer, TransferId, TransferStatus, TransferType, WalletTransfer,
    };

    use super::{BOLT11, invoice_details, pay_request_details};
    use crate::{
        EventListener, FeePolicy, LnurlPayRequest, Network, Payment, PaymentDetails, PaymentMethod,
        PaymentStatus, PaymentType, PrepareLnurlPayResponse, SdkEvent, SparkHtlcDetails,
        SparkHtlcStatus,
        persist::ObjectCacheRepository,
        sdk::{BreezSdk, PendingLightningSend, test_sdk::offline_sdk_in},
    };

    const PAYMENT_ID: &str = "019b1f8e-5e0b-7b5c-9d43-2a1f3c4d5e6f";

    struct PaymentEvents(Arc<AtomicUsize>);

    #[macros::async_trait]
    impl EventListener for PaymentEvents {
        async fn on_event(&self, event: SdkEvent) {
            if matches!(
                event,
                SdkEvent::PaymentSucceeded { .. }
                    | SdkEvent::PaymentPending { .. }
                    | SdkEvent::PaymentFailed { .. }
            ) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    async fn offline_sdk() -> BreezSdk {
        offline_sdk_in(temp_storage_dir()).await
    }

    fn temp_storage_dir() -> String {
        std::env::temp_dir()
            .join(format!(
                "breez-sdk-test-lnurl-replay-{}",
                uuid::Uuid::new_v4()
            ))
            .to_string_lossy()
            .into_owned()
    }

    fn sent_payment() -> Payment {
        Payment {
            id: PAYMENT_ID.to_string(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 9_970,
            fees: 30,
            timestamp: 1_700_000_000,
            method: PaymentMethod::Lightning,
            details: Some(PaymentDetails::Lightning {
                description: None,
                invoice: BOLT11.to_string(),
                destination_pubkey: "02aa".to_string(),
                htlc_details: SparkHtlcDetails {
                    payment_hash: "11".repeat(32),
                    preimage: Some("22".repeat(32)),
                    expiry_time: 0,
                    status: SparkHtlcStatus::PreimageShared,
                },
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: None,
            }),
            conversion_details: None,
        }
    }

    fn retry_request() -> LnurlPayRequest {
        LnurlPayRequest {
            prepare_response: PrepareLnurlPayResponse {
                amount_sats: 10_000,
                comment: Some("thanks".to_string()),
                pay_request: pay_request_details(),
                fee_sats: 30,
                invoice_details: invoice_details(),
                success_action: None,
                conversion_estimate: None,
                fee_policy: FeePolicy::FeesIncluded,
                fee_quote: None,
            },
            idempotency_key: Some(PAYMENT_ID.to_string()),
        }
    }

    #[tokio::test]
    async fn retry_of_a_sent_payment_returns_it_without_reaching_the_network() {
        let sdk = offline_sdk().await;
        sdk.storage
            .apply_payment_update(sent_payment())
            .await
            .unwrap();
        let events = Arc::new(AtomicUsize::new(0));
        sdk.add_event_listener(Box::new(PaymentEvents(events.clone())))
            .await;

        let response = super::super::send(&sdk, retry_request()).await.unwrap();

        assert_eq!(response.payment.id, PAYMENT_ID);
        assert_eq!(response.payment.amount, 9_970);
        let Some(PaymentDetails::Lightning { lnurl_pay_info, .. }) = response.payment.details
        else {
            panic!("expected lightning details");
        };
        let lnurl_pay_info = lnurl_pay_info.expect("lnurl pay info attached");
        assert_eq!(lnurl_pay_info.comment.as_deref(), Some("thanks"));
        assert_eq!(lnurl_pay_info.domain.as_deref(), Some("example.com"));
        assert_eq!(events.load(Ordering::SeqCst), 0, "a replay emits no event");
        sdk.disconnect().await.unwrap();
    }

    const SENT_BOLT11: &str = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";

    /// Records a send under `PAYMENT_ID` and hands its result to the sender,
    /// as a send does once the wallet returns. Returns the payment and the
    /// records left for the next sync.
    async fn finish_send(
        sdk: &BreezSdk,
        transfer_type: TransferType,
        route: LightningSendRoute,
    ) -> (Payment, Vec<PendingLightningSend>) {
        let ours = sdk.spark_wallet.get_identity_public_key();
        let ssp = PublicKey::from_slice(&[2; 33]).unwrap();
        let transfer = Transfer {
            id: TransferId::from_str(PAYMENT_ID).unwrap(),
            sender_identity_public_key: ours,
            receiver_identity_public_key: ssp,
            status: TransferStatus::SenderKeyTweakPending,
            total_value: 10_000,
            expiry_time: None,
            leaves: Vec::new(),
            created_time: Some(1_700_000_000),
            updated_time: None,
            transfer_type,
            spark_invoice: None,
            receivers: Vec::new(),
        };
        let preimage_request = PreimageRequest {
            payment_hash: sha256::Hash::hash(b"preimage"),
            status: PreimageRequestStatus::WaitingForPreimage,
            created_time: SystemTime::now(),
            expiry_time: SystemTime::now(),
            preimage: None,
        };
        drop(
            sdk.lightning_sender
                .record_pending_send(&PendingLightningSend {
                    transfer_id: PAYMENT_ID.to_string(),
                    invoice: SENT_BOLT11.to_string(),
                    amount_sats: Some(9_970),
                    displayed_amount: 9_970,
                    fee_quote: None,
                })
                .await,
        );

        let payment = sdk
            .lightning_sender
            .payment_from_pay_result(
                PayLightningInvoiceResult {
                    transfer: WalletTransfer::from_transfer(
                        transfer,
                        None,
                        Some(preimage_request),
                        ours,
                        ssp,
                    ),
                    route,
                },
                SENT_BOLT11,
                9_970,
                0,
            )
            .await
            .unwrap();

        let records = ObjectCacheRepository::new(sdk.storage.clone())
            .fetch_pending_lightning_sends()
            .await
            .unwrap();
        (payment, records)
    }

    /// The operators hold the leaves of this send, so sending again would pay
    /// twice or find the wallet short. Offline, returning the stored payment
    /// is the only way the retry succeeds.
    #[tokio::test]
    async fn retry_of_a_send_whose_ssp_request_failed_returns_it_pending() {
        let sdk = offline_sdk().await;
        let (sent, records) = finish_send(
            &sdk,
            TransferType::PreimageSwap,
            LightningSendRoute::SspRequestFailed,
        )
        .await;
        assert_eq!(sent.status, PaymentStatus::Pending);
        assert_eq!((sent.amount, sent.fees), (9_970, 30));
        assert_eq!(records.len(), 1, "the next sync asks the SSP again");

        let response = super::super::send(&sdk, retry_request()).await.unwrap();

        assert_eq!(response.payment.id, PAYMENT_ID);
        assert_eq!(response.payment.status, PaymentStatus::Pending);
        let Some(PaymentDetails::Lightning { lnurl_pay_info, .. }) = response.payment.details
        else {
            panic!("expected lightning details");
        };
        assert!(lnurl_pay_info.is_some());
        let records = ObjectCacheRepository::new(sdk.storage.clone())
            .fetch_pending_lightning_sends()
            .await
            .unwrap();
        assert_eq!(records.len(), 1, "a resume that fails keeps the record");
        sdk.disconnect().await.unwrap();
    }

    #[tokio::test]
    async fn a_send_that_needs_no_more_from_the_ssp_is_forgotten() {
        let sdk = offline_sdk().await;

        let (_, records) =
            finish_send(&sdk, TransferType::Transfer, LightningSendRoute::Spark).await;

        assert!(records.is_empty());
        sdk.disconnect().await.unwrap();
    }

    /// The payment has gone out by the time its LNURL metadata is written,
    /// so a failed write still returns it and emits its event, and leaves
    /// the metadata cached for the next sync.
    #[tokio::test]
    async fn failed_metadata_write_still_returns_the_payment() {
        let storage_dir = temp_storage_dir();
        let sdk = offline_sdk_in(storage_dir.clone()).await;
        let db_path = crate::default_storage_path(
            &storage_dir,
            &Network::Signet,
            &sdk.spark_wallet.get_identity_public_key(),
        )
        .unwrap()
        .join("storage.sql");
        rusqlite::Connection::open(db_path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_metadata BEFORE INSERT ON payment_metadata
                     BEGIN SELECT RAISE(ABORT, 'database is busy'); END;",
            )
            .unwrap();
        sdk.storage
            .apply_payment_update(sent_payment())
            .await
            .unwrap();
        let events = Arc::new(AtomicUsize::new(0));
        sdk.add_event_listener(Box::new(PaymentEvents(events.clone())))
            .await;

        let response = super::super::finalize_lnurl_pay(
            &sdk,
            sent_payment(),
            pay_request_details(),
            Some("thanks".to_string()),
            None,
            true,
        )
        .await
        .unwrap();

        assert_eq!(response.payment.id, PAYMENT_ID);
        assert_eq!(events.load(Ordering::SeqCst), 1, "a fresh send emits");
        let cached = ObjectCacheRepository::new(sdk.storage.clone())
            .fetch_payment_metadata(BOLT11)
            .await
            .unwrap()
            .expect("metadata cached under the invoice");
        let lnurl_pay_info = cached.lnurl_pay_info.expect("lnurl pay info cached");
        assert_eq!(lnurl_pay_info.comment.as_deref(), Some("thanks"));
        sdk.disconnect().await.unwrap();
    }

    /// Offline, the stored-payment return is the only way a send succeeds,
    /// so an error shows the new key went on to send.
    #[tokio::test]
    async fn send_under_a_new_key_does_not_return_the_stored_payment() {
        let sdk = offline_sdk().await;
        sdk.storage
            .apply_payment_update(sent_payment())
            .await
            .unwrap();
        let mut request = retry_request();
        request.idempotency_key = Some("019b1f8e-5e0b-7b5c-9d43-ffffffffffff".to_string());

        let result = super::super::send(&sdk, request).await;

        assert!(result.is_err(), "{result:?}");
        sdk.disconnect().await.unwrap();
    }
}
