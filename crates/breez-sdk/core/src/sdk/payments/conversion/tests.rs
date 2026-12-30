use super::{
    check_conversion_delivery, compute_amount_override, conversion_purpose_for_identity,
    ensure_held_sats_remain, held_sats, is_to_bitcoin, is_token_denominated, pre_send_conversion,
    response_token_identifier, uses_amount_in,
};
use crate::token_conversion::ConversionAmount;
use crate::{
    ConversionEstimate, ConversionOptions, ConversionPurpose, ConversionType, Payment,
    PaymentDetails, PaymentMethod, PaymentStatus, PaymentTokenMetadata, PaymentType,
    SparkInvoicePaymentDetails, TokenTransactionType, error::SdkError,
};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn estimate_with_amount_out(amount_out: u128) -> ConversionEstimate {
    ConversionEstimate {
        options: ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "token123".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        },
        amount_in: 0,
        amount_out,
        fee: 0,
        amount_adjustment: None,
    }
}

fn from_bitcoin_estimate() -> ConversionEstimate {
    ConversionEstimate {
        options: ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        },
        amount_in: 0,
        amount_out: 0,
        fee: 0,
        amount_adjustment: None,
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

// ============ is_to_bitcoin ============

#[test_all]
fn test_is_to_bitcoin_yes() {
    assert!(is_to_bitcoin(Some(&to_bitcoin_options())));
}

#[test_all]
fn test_is_to_bitcoin_from_bitcoin() {
    assert!(!is_to_bitcoin(Some(&from_bitcoin_options())));
}

#[test_all]
fn test_is_to_bitcoin_no_options() {
    assert!(!is_to_bitcoin(None));
}

// ============ is_token_denominated ============

// ---- Happy path ----

#[test_all]
fn test_is_token_denominated_all_set() {
    // amount + token_id + ToBitcoin → token-denominated.
    let token_id = "token123".to_string();
    assert!(is_token_denominated(
        Some(1000),
        Some(&to_bitcoin_options()),
        Some(&token_id)
    ));
}

// ---- Missing inputs ----

#[test_all]
fn test_is_token_denominated_no_amount() {
    // No amount → never token-denominated (the user can't have given token units).
    let token_id = "token123".to_string();
    assert!(!is_token_denominated(
        None,
        Some(&to_bitcoin_options()),
        Some(&token_id)
    ));
}

#[test_all]
fn test_is_token_denominated_no_token_identifier() {
    // Without `token_identifier` the user's `amount` is in sats, not tokens:
    // the conversion (if any) just sources the sats. That's the sats-denominated
    // path, even with `ToBitcoin` options set.
    assert!(!is_token_denominated(
        Some(1000),
        Some(&to_bitcoin_options()),
        None
    ));
}

#[test_all]
fn test_is_token_denominated_no_conversion_options() {
    let token_id = "token123".to_string();
    assert!(!is_token_denominated(Some(1000), None, Some(&token_id)));
}

// ---- Wrong conversion direction ----

#[test_all]
fn test_is_token_denominated_from_bitcoin_is_sats_denominated() {
    // FromBitcoin (sats → tokens) is the sats-denominated path.
    let token_id = "token123".to_string();
    assert!(!is_token_denominated(
        Some(1000),
        Some(&from_bitcoin_options()),
        Some(&token_id)
    ));
}

// ============ uses_amount_in ============

#[test_all]
fn test_uses_amount_in_none_estimate() {
    assert!(!uses_amount_in(1000, None));
}

#[test_all]
fn test_uses_amount_in_amount_ge_output() {
    // amount >= amount_out → AmountIn path.
    let estimate = estimate_with_amount_out(800);
    assert!(uses_amount_in(800, Some(&estimate)));
    assert!(uses_amount_in(1000, Some(&estimate)));
}

#[test_all]
fn test_uses_amount_in_amount_lt_output() {
    // amount < amount_out → MinAmountOut path.
    let estimate = estimate_with_amount_out(800);
    assert!(!uses_amount_in(799, Some(&estimate)));
}

#[test_all]
fn test_uses_amount_in_whole_cent_from_bitcoin_send() {
    // A 1 USDB send whose estimate rounds to exactly 1 USDB still has to
    // deliver at least the amount.
    let estimate = ConversionEstimate {
        amount_out: 1_000_000,
        ..from_bitcoin_estimate()
    };
    assert!(!uses_amount_in(1_000_000, Some(&estimate)));
}

// ============ held_sats ============

#[test_all]
fn test_held_sats_must_remain_table() {
    // (case, prepared_amount, balance_sats, held, accepted) for a 9,990 sat estimate
    let cases = [
        ("not send-all", 9_990, 0, 0, true),
        ("estimate exceeds prepared", 9_980, 0, 0, true),
        ("held sats remain", 10_490, 500, 500, true),
        ("balance grew", 10_490, 700, 500, true),
        ("held sats partly gone", 10_490, 499, 500, false),
        ("held sats gone", 10_490, 0, 500, false),
    ];
    let estimate = estimate_with_amount_out(9_990);
    for (case, prepared, balance, held, accepted) in cases {
        assert_eq!(held_sats(prepared, Some(&estimate)), held, "{case}");
        match ensure_held_sats_remain(held, balance) {
            Ok(()) => assert!(accepted, "{case}"),
            Err(SdkError::InsufficientFunds {
                token_identifier: None,
            }) => assert!(!accepted, "{case}"),
            Err(e) => panic!("{case}: {e:?}"),
        }
    }
    assert_eq!(held_sats(10_490, None), 0);
}

// ============ compute_amount_override ============

// ---- Caller override takes precedence ----

#[test_all]
fn test_compute_amount_override_caller_override_wins() {
    // Caller override takes precedence regardless of the other inputs.
    assert_eq!(
        compute_amount_override(Some(1234), true, 5000, 4000, 4200),
        Some(1234)
    );
    assert_eq!(
        compute_amount_override(Some(1234), false, 0, 0, 0),
        Some(1234)
    );
}

// ---- MinAmountOut: no override needed ----

#[test_all]
fn test_compute_amount_override_min_amount_out_no_override() {
    // MinAmountOut conversion (uses_amount_in = false) → no override.
    assert_eq!(compute_amount_override(None, false, 1000, 800, 900), None);
}

// ---- AmountIn: actual sats + sats_change ----

#[test_all]
fn test_compute_amount_override_amount_in_no_change() {
    // AmountIn, non-send-all: prepared_amount == estimated_out → sats_change 0,
    // override is the actual converted sats.
    assert_eq!(
        compute_amount_override(None, true, 800, 800, 790),
        Some(790)
    );
}

#[test_all]
fn test_compute_amount_override_amount_in_send_all() {
    // AmountIn, send-all: prepared_amount (1200) > estimated_out (800) →
    // sats_change 400 added to actual converted sats (810) → 1210.
    assert_eq!(
        compute_amount_override(None, true, 1200, 800, 810),
        Some(1210)
    );
}

// ---- Defensive: saturation/overflow paths ----

#[test_all]
fn test_compute_amount_override_estimated_out_exceeds_prepared() {
    // Defensive: if the estimate somehow exceeds the prepared amount,
    // sats_change saturates to 0 (no underflow) → override is the converted sats.
    assert_eq!(
        compute_amount_override(None, true, 700, 800, 790),
        Some(790)
    );
}

#[test_all]
fn test_compute_amount_override_prepared_amount_exceeds_u64() {
    // prepared_amount > u64::MAX → the u64 conversion fails and sats_change
    // defaults to 0, so the override is just the converted sats.
    let prepared = u128::from(u64::MAX) + 1;
    assert_eq!(
        compute_amount_override(None, true, prepared, 0, 500),
        Some(500)
    );
}

// ============ pre_send_conversion ============

#[test_all]
fn test_pre_send_conversion_amount_in_runs_the_prepared_input() {
    let estimate = ConversionEstimate {
        amount_in: 5_000,
        ..estimate_with_amount_out(800)
    };
    let (amount, approved, uses_amount_in) = pre_send_conversion(800, Some(&estimate)).unwrap();
    assert!(matches!(amount, ConversionAmount::AmountIn(5_000)));
    assert_eq!(approved, None);
    assert!(uses_amount_in);
}

#[test_all]
fn test_pre_send_conversion_min_amount_out_is_held_to_the_prepared_input() {
    // The input is derived again at send, so the prepared one bounds it.
    let estimate = ConversionEstimate {
        amount_in: 5_000,
        ..estimate_with_amount_out(1_010)
    };
    let (amount, approved, uses_amount_in) = pre_send_conversion(1_000, Some(&estimate)).unwrap();
    assert!(matches!(amount, ConversionAmount::MinAmountOut(1_000)));
    assert_eq!(approved, Some(5_000));
    assert!(!uses_amount_in);
}

#[test_all]
fn test_pre_send_conversion_requires_an_estimate() {
    assert!(pre_send_conversion(1_000, None).is_err());
}

// ============ check_conversion_delivery ============

const DELIVERY_INVOICE: &str = "invoice_1";

fn to_bitcoin() -> ConversionType {
    ConversionType::ToBitcoin {
        from_token_identifier: "token123".to_string(),
    }
}

/// A completed receive of sats that paid `invoice`.
fn sats_delivery(invoice: Option<&str>) -> Payment {
    Payment {
        id: "delivery".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 0,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: invoice.map(invoice_details),
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    }
}

fn token_delivery(invoice: Option<&str>) -> Payment {
    Payment {
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: PaymentTokenMetadata {
                identifier: "token123".to_string(),
                issuer_public_key: "02abcdef".to_string(),
                name: "USD Balance".to_string(),
                ticker: "USDB".to_string(),
                decimals: 6,
                max_supply: 21_000_000,
                is_freezable: false,
            },
            tx_hash: "tx_1".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: invoice.map(invoice_details),
            conversion_info: None,
        }),
        ..sats_delivery(None)
    }
}

fn invoice_details(invoice: &str) -> SparkInvoicePaymentDetails {
    SparkInvoicePaymentDetails {
        description: None,
        invoice: invoice.to_string(),
    }
}

#[test_all]
fn test_check_conversion_delivery_accepts_the_payment_of_its_invoice() {
    for (payment, conversion_type) in [
        (sats_delivery(Some(DELIVERY_INVOICE)), to_bitcoin()),
        (
            token_delivery(Some(DELIVERY_INVOICE)),
            ConversionType::FromBitcoin,
        ),
    ] {
        assert!(
            check_conversion_delivery(&payment, Some(DELIVERY_INVOICE), &conversion_type).is_ok(),
            "{payment:?}"
        );
    }
}

#[test_all]
fn test_check_conversion_delivery_refuses_any_other_payment() {
    let delivery = || sats_delivery(Some(DELIVERY_INVOICE));
    let cases = [
        (
            "an earlier conversion's delivery",
            sats_delivery(Some("invoice_0")),
        ),
        ("a payment without an invoice", sats_delivery(None)),
        (
            "tokens for a conversion to sats",
            token_delivery(Some(DELIVERY_INVOICE)),
        ),
        (
            "a payment we sent",
            Payment {
                payment_type: PaymentType::Send,
                ..delivery()
            },
        ),
        (
            "a failed receive",
            Payment {
                status: PaymentStatus::Failed,
                ..delivery()
            },
        ),
    ];
    for (case, payment) in cases {
        assert!(
            check_conversion_delivery(&payment, Some(DELIVERY_INVOICE), &to_bitcoin()).is_err(),
            "{case}"
        );
    }
    assert!(
        check_conversion_delivery(&sats_delivery(None), None, &to_bitcoin()).is_err(),
        "no invoice on either side"
    );
}

// ============ response_token_identifier ============

#[test_all]
fn test_response_token_identifier_to_bitcoin_clears() {
    // ToBitcoin conversion outputs sats, so the response token_identifier
    // is cleared regardless of the input token identifier.
    let estimate = estimate_with_amount_out(1000);
    assert_eq!(
        response_token_identifier(Some(&estimate), Some("token123".to_string())),
        None
    );
}

#[test_all]
fn test_response_token_identifier_from_bitcoin_preserves() {
    // FromBitcoin conversion outputs tokens: preserve the input token identifier.
    let estimate = from_bitcoin_estimate();
    assert_eq!(
        response_token_identifier(Some(&estimate), Some("token123".to_string())),
        Some("token123".to_string())
    );
}

#[test_all]
fn test_response_token_identifier_no_estimate_preserves() {
    // No conversion: pass through the input token identifier.
    assert_eq!(
        response_token_identifier(None, Some("token123".to_string())),
        Some("token123".to_string())
    );
    assert_eq!(response_token_identifier(None, None), None);
}

// ============ conversion_purpose_for_identity ============

#[test_all]
fn test_conversion_purpose_self_transfer() {
    // Target == own → SelfTransfer.
    let purpose = conversion_purpose_for_identity("pubkey_a", "pubkey_a", "dest".to_string());
    assert!(matches!(purpose, ConversionPurpose::SelfTransfer));
}

#[test_all]
fn test_conversion_purpose_ongoing_payment() {
    // Target != own → OngoingPayment with the destination payment_request.
    let purpose =
        conversion_purpose_for_identity("pubkey_a", "pubkey_b", "destination".to_string());
    match purpose {
        ConversionPurpose::OngoingPayment { payment_request } => {
            assert_eq!(payment_request, "destination");
        }
        _ => panic!("Expected OngoingPayment"),
    }
}

// ============ record_conversion_send ============

#[cfg(feature = "sqlite")]
mod recording {
    use std::sync::Arc;

    use super::super::record_conversion_send;
    use crate::{
        ConversionInfo, ConversionProvider, ConversionStatus, Payment, PaymentDetails,
        PaymentMethod, PaymentStatus, PaymentTokenMetadata, PaymentType, SendPaymentResponse,
        Storage, TokenTransactionType, token_conversion::TokenConversionResponse,
    };

    fn sqlite_storage() -> crate::SqliteStorage {
        let dir = std::env::temp_dir().join(format!("breez-conv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::SqliteStorage::new(&dir).unwrap()
    }

    fn test_storage() -> Arc<dyn Storage> {
        Arc::new(sqlite_storage())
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

    fn spark_payment(id: &str, payment_type: PaymentType, amm: bool) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type,
            status: PaymentStatus::Completed,
            amount: 1_500,
            fees: 0,
            timestamp: 1000,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: amm.then(amm_info),
            }),
            conversion_details: None,
        }
    }

    fn token_sent_leg(id: &str) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 1_500_000,
            fees: 0,
            timestamp: 1000,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: PaymentTokenMetadata {
                    identifier: "token123".to_string(),
                    issuer_public_key: "02abcdef".to_string(),
                    name: "USD Balance".to_string(),
                    ticker: "USDB".to_string(),
                    decimals: 6,
                    max_supply: 21_000_000,
                    is_freezable: false,
                },
                tx_hash: "tx_1".to_string(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: Some(amm_info()),
            }),
            conversion_details: None,
        }
    }

    fn conversion() -> TokenConversionResponse {
        TokenConversionResponse {
            sent_payment_id: "c_send".to_string(),
            received_payment_id: "c_recv".to_string(),
            delivery_invoice: None,
        }
    }

    #[tokio::test]
    async fn returns_the_given_payment_when_the_send_is_not_stored() {
        let storage = test_storage();
        let send = spark_payment("send_1", PaymentType::Send, false);

        let response = record_conversion_send(
            &storage,
            &conversion(),
            SendPaymentResponse { payment: send },
        )
        .await;

        assert_eq!(response.payment.id, "send_1");
        assert_eq!(response.payment.amount, 1_500);
        assert!(response.payment.conversion_details.is_none());
    }

    #[tokio::test]
    async fn links_both_legs_into_one_completed_conversion() {
        let storage = test_storage();
        let send = spark_payment("send_1", PaymentType::Send, false);
        for payment in [
            send.clone(),
            token_sent_leg("c_send"),
            spark_payment("c_recv", PaymentType::Receive, true),
        ] {
            storage.apply_payment_update(payment).await.unwrap();
        }

        let response = record_conversion_send(
            &storage,
            &conversion(),
            SendPaymentResponse { payment: send },
        )
        .await;

        let details = response
            .payment
            .conversion_details
            .expect("the linked legs should give conversion details");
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

    #[tokio::test]
    async fn a_failed_link_leaves_the_send_without_a_conversion() {
        let sqlite = sqlite_storage();
        let db_path = sqlite.get_db_path();
        let storage: Arc<dyn Storage> = Arc::new(sqlite);
        let send = spark_payment("send_1", PaymentType::Send, false);
        for payment in [
            send.clone(),
            token_sent_leg("c_send"),
            spark_payment("c_recv", PaymentType::Receive, true),
        ] {
            storage.apply_payment_update(payment).await.unwrap();
        }
        rusqlite::Connection::open(db_path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_sent_leg BEFORE INSERT ON payment_metadata
                     WHEN NEW.payment_id = 'c_send'
                     BEGIN SELECT RAISE(ABORT, 'database is busy'); END;",
            )
            .unwrap();

        let response = record_conversion_send(
            &storage,
            &conversion(),
            SendPaymentResponse { payment: send },
        )
        .await;

        assert_eq!(response.payment.id, "send_1");
        assert!(
            response.payment.conversion_details.is_none(),
            "a send with one leg linked must not report a conversion"
        );
        let children = storage
            .get_payments_by_parent_ids(vec!["send_1".to_string()])
            .await
            .unwrap();
        assert!(children.is_empty(), "no leg is linked after the failure");
    }
}

// ============ convert_token_send_payment_internal ============

#[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
mod sending {
    use std::{
        str::FromStr,
        sync::{Arc, Mutex},
    };

    use spark_wallet::{PublicKey, SparkAddress, TransferId};

    use super::super::convert_token_send_payment_internal;
    use super::{DELIVERY_INVOICE, estimate_with_amount_out, sats_delivery};
    use crate::{
        ConversionEstimate, ConversionOptions, ConversionPurpose, EventEmitter, FeePolicy,
        FetchConversionLimitsRequest, FetchConversionLimitsResponse, PrepareSendPaymentResponse,
        RefundPendingConversionsResponse, SdkError, SendPaymentMethod, SendPaymentRequest,
        SendPaymentResponse,
        sdk::{BreezSdk, test_sdk::offline_sdk_in},
        token_conversion::{
            ConversionAmount, ConversionError, TokenConversionResponse, TokenConverter,
        },
    };

    /// Converts nothing. Records the approved input, and names the payment
    /// `delivery` as what the conversion delivered.
    #[derive(Default)]
    struct FakeConverter {
        approved_amount_in: Mutex<Option<u128>>,
    }

    #[macros::async_trait]
    impl TokenConverter for FakeConverter {
        async fn convert(
            &self,
            _: Arc<EventEmitter>,
            _: &ConversionOptions,
            _: &ConversionPurpose,
            _: Option<&String>,
            _: ConversionAmount,
            approved_amount_in: Option<u128>,
            _: Option<TransferId>,
        ) -> Result<TokenConversionResponse, ConversionError> {
            *self.approved_amount_in.lock().unwrap() = approved_amount_in;
            Ok(TokenConversionResponse {
                sent_payment_id: "deposit".to_string(),
                received_payment_id: "delivery".to_string(),
                delivery_invoice: Some(DELIVERY_INVOICE.to_string()),
            })
        }

        async fn find_completed_conversion(
            &self,
            _: &TransferId,
            _: &ConversionPurpose,
        ) -> Result<Option<TokenConversionResponse>, ConversionError> {
            unreachable!("a send does not look up conversions")
        }

        async fn validate(
            &self,
            _: Option<&ConversionOptions>,
            _: &ConversionPurpose,
            _: Option<&String>,
            _: ConversionAmount,
        ) -> Result<Option<ConversionEstimate>, ConversionError> {
            unreachable!("a send does not estimate")
        }

        async fn fetch_limits(
            &self,
            _: &FetchConversionLimitsRequest,
        ) -> Result<FetchConversionLimitsResponse, ConversionError> {
            unreachable!("a send does not fetch limits")
        }

        async fn refund_pending(
            &self,
            _: &EventEmitter,
        ) -> Result<RefundPendingConversionsResponse, ConversionError> {
            Ok(RefundPendingConversionsResponse::default())
        }

        async fn refund_local_pending(
            &self,
            _: &EventEmitter,
        ) -> Result<RefundPendingConversionsResponse, ConversionError> {
            Ok(RefundPendingConversionsResponse::default())
        }
    }

    /// Sends `amount` sats to another wallet's Spark address, paid by the
    /// conversion `estimate` prepared, whose delivery paid `invoice`.
    async fn send(
        converter: &Arc<FakeConverter>,
        amount: u128,
        estimate: ConversionEstimate,
        invoice: &str,
    ) -> Result<SendPaymentResponse, SdkError> {
        let dir = std::env::temp_dir().join(format!("breez-send-{}", uuid::Uuid::new_v4()));
        let mut sdk: BreezSdk = offline_sdk_in(dir.to_string_lossy().into_owned()).await;
        sdk.token_converter = Arc::<FakeConverter>::clone(converter);
        sdk.storage
            .apply_payment_update(sats_delivery(Some(invoice)))
            .await
            .unwrap();
        let payee = PublicKey::from_str(
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        )
        .unwrap();
        let request = SendPaymentRequest {
            prepare_response: PrepareSendPaymentResponse {
                payment_method: SendPaymentMethod::SparkAddress {
                    address: SparkAddress::new(payee, spark_wallet::Network::Signet, None)
                        .to_address_string()
                        .unwrap(),
                    fee: 0,
                    token_identifier: None,
                },
                amount,
                token_identifier: None,
                conversion_estimate: Some(estimate.clone()),
                fee_policy: FeePolicy::FeesExcluded,
            },
            options: None,
            idempotency_key: None,
        };
        Box::pin(convert_token_send_payment_internal(
            &sdk,
            &estimate.options,
            &request,
            None,
            &mut false,
        ))
        .await
    }

    fn refused_the_delivery(result: &Result<SendPaymentResponse, SdkError>) -> bool {
        matches!(result, Err(SdkError::Generic(message))
            if message.contains("is not its completed delivery"))
    }

    /// The send stops at the delivery. With the conversion's own delivery it
    /// goes on to pay, which the empty offline wallet fails.
    #[tokio::test]
    async fn an_earlier_delivery_is_refused_before_paying() {
        let converter = Arc::new(FakeConverter::default());
        let estimate = estimate_with_amount_out(1_000);

        let earlier = send(&converter, 1_000, estimate.clone(), "invoice_0").await;
        assert!(refused_the_delivery(&earlier), "{:?}", earlier.err());

        let own = send(&converter, 1_000, estimate, DELIVERY_INVOICE).await;
        assert!(own.is_err() && !refused_the_delivery(&own));
    }

    #[tokio::test]
    async fn a_sats_amount_converts_within_the_prepared_input() {
        let converter = Arc::new(FakeConverter::default());
        let estimate = ConversionEstimate {
            amount_in: 5_000,
            ..estimate_with_amount_out(1_010)
        };

        drop(send(&converter, 1_000, estimate, DELIVERY_INVOICE).await);

        assert_eq!(*converter.approved_amount_in.lock().unwrap(), Some(5_000));
    }
}
