#![allow(
    clippy::arithmetic_side_effects,
    reason = "test amounts are small fixed values"
)]

use std::collections::HashMap;

use breez_sdk_common::error::ServiceConnectivityError;
use breez_sdk_common::fiat::{FiatCurrency, FiatService, Rate};
use flashnet::{OrchestraConfig, OrchestraConfigResolver};
use serde_json::{Value, json};
use spark_wallet::TokenOutputStore;

use super::*;
use crate::token_conversion::DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS;
use crate::{PaymentMethod, PaymentStatus, SparkInvoicePaymentDetails};

const USDB: &str = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";
/// A well-formed mainnet token Orchestra has no route for.
const OTHER: &str = "btkn1qurswpc8qurswpc8qurswpc8qurswpc8qurswpc8qurswpc8qursl0k3cf";
/// USDB base units per sat: USD 44,500 per BTC.
const RATE: u128 = 445;
const SENT: &str = "01a27903-e124-7a51-a36a-4ae549475537";
const DELIVERY: &str = "01a27903-f68e-710c-95d3-c1322256f6a3";
const REFUND: &str = "01a27904-00d5-7332-acf0-e7fc27c2c2aa";

/// Orchestra's API over a fixed price, with one order every status read
/// returns. Fees follow the live routes: a cent minimum, 10 bps of app
/// fee, and USDB output rounded down to the cent.
struct FakeOrchestra {
    order: std::sync::Mutex<Option<Value>>,
    routes_down: bool,
    requests: std::sync::Mutex<Vec<String>>,
    /// How far under its estimate a quote's unrounded output comes in.
    quote_shortfall: std::sync::Mutex<u128>,
    /// How much of an estimated sats output is reported as a rounding fee.
    sats_rounding_fee: std::sync::Mutex<u128>,
}

impl FakeOrchestra {
    fn query(url: &str, key: &str) -> Option<String> {
        url.split_once('?')?.1.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == key).then(|| v.to_string())
        })
    }

    fn estimate(&self, url: &str) -> Value {
        let amount: u128 = Self::query(url, "amount").unwrap().parse().unwrap();
        let from_bitcoin = Self::query(url, "sourceAsset").as_deref() == Some("BTC");
        let rounding = *self.sats_rounding_fee.lock().unwrap();
        if from_bitcoin || rounding == 0 {
            return Self::priced(amount, from_bitcoin, 0);
        }
        let mut estimate = Self::priced(amount, from_bitcoin, rounding);
        estimate["roundingFeeAmount"] = json!(rounding.to_string());
        estimate
    }

    fn quote(&self, body: &str) -> Value {
        let request: Value = serde_json::from_str(body).unwrap();
        let amount: u128 = request["amount"].as_str().unwrap().parse().unwrap();
        let from_bitcoin = request["sourceAsset"] == "BTC";
        let shortfall = *self.quote_shortfall.lock().unwrap();
        let mut quote = Self::priced(amount, from_bitcoin, shortfall);
        quote["quoteId"] = json!("q_1");
        quote["depositAddress"] = json!("spark1deposit");
        quote["amountIn"] = json!(amount.to_string());
        quote["expiresAt"] = json!("2026-12-15T09:28:48.215Z");
        quote
    }

    fn priced(amount: u128, from_bitcoin: bool, shortfall: u128) -> Value {
        let (estimated_out, total_fee, rounding) = if from_bitcoin {
            let gross = amount * RATE;
            let fees = (gross / 1000).max(10_000) + gross / 1000;
            let net = gross - fees - shortfall;
            let rounded = net / 10_000 * 10_000;
            (rounded, fees + (net - rounded), Some(net - rounded))
        } else {
            let fees = (amount / 1000).max(10_000) + amount / 1000;
            ((amount - fees) / RATE - shortfall, fees, None)
        };
        json!({
            "estimatedOut": estimated_out.to_string(),
            "feeAmount": "10000",
            "roundingFeeAmount": rounding.map(|r: u128| r.to_string()),
            "feeBps": 10,
            "totalFeeAmount": total_fee.to_string(),
            "feeAsset": "USDB",
            "feeAssetDetails": { "decimals": 6 },
        })
    }

    fn routes() -> Value {
        let btc =
            json!({ "chain": "spark", "asset": "BTC", "contractAddress": null, "decimals": 8 });
        let usdb =
            json!({ "chain": "spark", "asset": "USDB", "contractAddress": USDB, "decimals": 6 });
        let limits = |min_smallest: Option<&str>| {
            json!({
                "orderNotionalUsd": { "minCents": "80", "maxCents": "6530000" },
                "exactIn": { "supported": true, "requestAmount": {
                    "minAmountSmallest": min_smallest, "minUsdCents": "80"
                } },
                "constraints": [],
            })
        };
        let route = |source: &Value, destination: &Value, limits: Value| {
            json!({
                "sourceChain": "spark",
                "sourceAsset": source["asset"],
                "destinationChain": "spark",
                "destinationAsset": destination["asset"],
                "source": source,
                "destination": destination,
                "limits": limits,
            })
        };
        json!({ "routes": [
            route(&btc, &usdb, limits(Some("1200"))),
            route(&usdb, &btc, limits(None)),
        ] })
    }

    fn respond(&self, url: &str, request: Option<&str>) -> platform_utils::HttpResponse {
        self.requests.lock().unwrap().push(url.to_string());
        let order = self.order.lock().unwrap().clone();
        let (status, body) = if url.contains("/v1/orchestration/limits") {
            if self.routes_down {
                (
                    503,
                    json!({ "error": { "code": "service_unavailable", "message": "down" } }),
                )
            } else {
                (200, Self::routes())
            }
        } else if url.contains("/v1/orchestration/estimate") {
            (200, self.estimate(url))
        } else if url.contains("/v1/orchestration/quote") {
            (200, self.quote(request.unwrap()))
        } else if url.contains("/v1/orchestration/submit") {
            match order.as_ref() {
                Some(order) => (
                    200,
                    json!({ "orderId": order["id"], "status": order["status"], "readToken": "token" }),
                ),
                None => (
                    404,
                    json!({ "error": { "code": "not_found", "message": "No deposit found" } }),
                ),
            }
        } else if url.contains("/v1/orchestration/status") {
            match &order {
                Some(order) => (200, json!({ "order": order })),
                None => (
                    404,
                    json!({ "error": { "code": "not_found", "message": "none" } }),
                ),
            }
        } else if url.contains("/v1/explorer/operations") {
            match &order {
                Some(order) => (200, json!({ "operations": [{ "operation": order }] })),
                None => (
                    404,
                    json!({ "error": { "code": "not_found", "message": "Operation not found" } }),
                ),
            }
        } else {
            panic!("unexpected Orchestra request: {url}");
        };
        platform_utils::HttpResponse {
            status,
            body: body.to_string(),
            headers: HashMap::new(),
        }
    }

    fn requested(&self, path: &str) -> bool {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .any(|url| url.contains(path))
    }
}

#[macros::async_trait]
impl platform_utils::HttpClient for FakeOrchestra {
    async fn get(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Ok(self.respond(&url, None))
    }

    async fn post(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Ok(self.respond(&url, body.as_deref()))
    }

    async fn delete(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Ok(self.respond(&url, None))
    }
}

struct FixedConfig;

#[macros::async_trait]
impl OrchestraConfigResolver for FixedConfig {
    async fn resolve(&self) -> Result<OrchestraConfig, FlashnetError> {
        Ok(OrchestraConfig {
            base_url: "https://orchestra.test".to_string(),
            api_key: "key".to_string(),
        })
    }
}

struct NoFiat;

#[macros::async_trait]
impl FiatService for NoFiat {
    async fn fetch_fiat_currencies(&self) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
        Ok(Vec::new())
    }
    async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
        Ok(Vec::new())
    }
}

struct Fixture {
    converter: OrchestraTokenConverter,
    storage: Arc<dyn Storage>,
    http: Arc<FakeOrchestra>,
    /// The storage's database directory.
    dir: std::path::PathBuf,
}

async fn fixture(order: Option<Value>, routes_down: bool, usdb_decimals: u32) -> Fixture {
    fixture_with_partner(order, routes_down, usdb_decimals, None).await
}

async fn fixture_with_partner(
    order: Option<Value>,
    routes_down: bool,
    usdb_decimals: u32,
    partner_id: Option<&str>,
) -> Fixture {
    fixture_with_balance(order, routes_down, usdb_decimals, partner_id, 0).await
}

async fn fixture_with_balance(
    order: Option<Value>,
    routes_down: bool,
    usdb_decimals: u32,
    partner_id: Option<&str>,
    usdb_balance: u128,
) -> Fixture {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "breez-test-orchestra-conversion-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let storage: Arc<dyn Storage> = Arc::new(crate::SqliteStorage::new(&dir).unwrap());
    let cache = ObjectCacheRepository::new(Arc::clone(&storage));
    for (identifier, decimals) in [(USDB, usdb_decimals), (OTHER, 6)] {
        cache
            .save_token_metadata(&crate::TokenMetadata {
                identifier: identifier.to_string(),
                issuer_public_key: "issuer".to_string(),
                name: "Token".to_string(),
                ticker: "TKN".to_string(),
                decimals,
                max_supply: 0,
                is_freezable: false,
                extra_metadata: None,
            })
            .await
            .unwrap();
    }

    let signer = Arc::new(spark_wallet::SparkSignerAdapter::new(Arc::new(
        spark_wallet::DefaultSigner::new(&[7u8; 32], spark_wallet::Network::Regtest).unwrap(),
    )));
    let token_store = spark_wallet::InMemoryTokenOutputStore::default();
    if usdb_balance > 0 {
        token_store
            .update_token_outputs(&[], &usdb_outputs(usdb_balance))
            .await
            .unwrap();
    }
    let spark_wallet = Arc::new(
        spark_wallet::WalletBuilder::new(
            spark_wallet::SparkWalletConfig::default_config(spark_wallet::Network::Regtest),
            signer,
        )
        .with_token_output_store(Arc::new(token_store))
        .build()
        .await
        .unwrap(),
    );
    let http = Arc::new(FakeOrchestra {
        order: std::sync::Mutex::new(order),
        routes_down,
        requests: std::sync::Mutex::new(Vec::new()),
        quote_shortfall: std::sync::Mutex::new(0),
        sats_rounding_fee: std::sync::Mutex::new(0),
    });
    let http_client: Arc<dyn platform_utils::HttpClient> = Arc::<FakeOrchestra>::clone(&http);
    let quoter = OrchestraQuoter::new(
        Arc::new(FixedConfig),
        partner_id.map(str::to_string),
        Arc::new(NoFiat),
        http_client,
    );
    Fixture {
        converter: OrchestraTokenConverter::new(
            Arc::new(quoter),
            Arc::clone(&storage),
            spark_wallet,
            Network::Mainnet,
        ),
        storage,
        http,
        dir,
    }
}

/// One spendable output holding `amount` of USDB.
fn usdb_outputs(amount: u128) -> spark_wallet::TokenOutputs {
    let key =
        PublicKey::from_str("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")
            .unwrap();
    spark_wallet::TokenOutputs::single(
        spark_wallet::TokenMetadata {
            identifier: USDB.to_string(),
            issuer_public_key: key,
            name: "USDB".to_string(),
            ticker: "USDB".to_string(),
            decimals: 6,
            max_supply: 0,
            is_freezable: false,
            creation_entity_public_key: None,
            extra_metadata: None,
        },
        vec![spark_wallet::TokenOutputWithPrevOut {
            output: spark_wallet::TokenOutput {
                owner_public_key: key,
                revocation_commitment: "commitment".to_string(),
                withdraw_bond_sats: 0,
                withdraw_relative_block_locktime: 0,
                token_public_key: None,
                token_identifier: USDB.to_string(),
                token_amount: amount,
            },
            prev_tx_hash: "tx".to_string(),
            prev_tx_vout: 0,
        }],
    )
}

/// An estimate is priced with the affiliates of the conversion it is for.
#[tokio::test]
async fn an_estimate_is_priced_with_the_affiliates_of_its_purpose() {
    for (purpose, ids) in [
        (ConversionPurpose::AutoConversion, "breez_sdk_stable"),
        (
            ConversionPurpose::OngoingPayment {
                payment_request: "spark1recipient".to_string(),
            },
            "breez_sdk,breez_p1",
        ),
    ] {
        let Fixture {
            converter, http, ..
        } = fixture_with_partner(None, false, 6, Some("p1")).await;
        converter
            .validate(
                Some(&options(ConversionType::FromBitcoin)),
                &purpose,
                Some(&USDB.to_string()),
                ConversionAmount::AmountIn(3_000),
            )
            .await
            .unwrap();
        let estimates: Vec<String> = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/v1/orchestration/estimate"))
            .cloned()
            .collect();
        assert!(!estimates.is_empty(), "{purpose:?}");
        for url in estimates {
            assert_eq!(
                FakeOrchestra::query(&url, "affiliateIds")
                    .map(|v| v.replace("%2C", ","))
                    .as_deref(),
                Some(ids),
                "{url}"
            );
        }
    }
}

/// Stable balance's own conversions are priced with its affiliate alone,
/// and a payment conversion with `breez_sdk` and the partner's.
#[tokio::test]
async fn a_conversion_is_priced_with_the_affiliates_of_its_purpose() {
    for (purpose, ids) in [
        (ConversionPurpose::AutoConversion, "breez_sdk_stable"),
        (
            ConversionPurpose::OngoingPayment {
                payment_request: "spark1recipient".to_string(),
            },
            "breez_sdk,breez_p1",
        ),
    ] {
        let Fixture {
            converter, http, ..
        } = fixture_with_partner(None, false, 6, Some("p1")).await;
        let err = converter
            .convert(
                Arc::new(EventEmitter::new(false)),
                &options(ConversionType::FromBitcoin),
                &purpose,
                Some(&USDB.to_string()),
                ConversionAmount::AmountIn(3_000),
                None,
                None,
            )
            .await
            .err();
        // The test wallet holds nothing, so the conversion stops before
        // its quote.
        assert!(
            matches!(
                err,
                Some(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
            ),
            "{purpose:?}: {err:?}"
        );
        let estimates: Vec<String> = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/v1/orchestration/estimate"))
            .cloned()
            .collect();
        assert!(!estimates.is_empty(), "{purpose:?}");
        for url in estimates {
            assert_eq!(
                FakeOrchestra::query(&url, "affiliateIds")
                    .map(|v| v.replace("%2C", ","))
                    .as_deref(),
                Some(ids),
                "{url}"
            );
        }
    }
}

fn order(status: &str, delivery: Option<&str>, refund: Option<&str>) -> Value {
    json!({
        "id": "ord_1",
        "status": status,
        "quoteId": "q_1",
        "sourceAsset": "BTC",
        "sparkTxHash": delivery,
        "refundTxHash": refund,
        "totalFeeAmount": "12848",
        "createdAt": "2026-12-15T09:23:48.215Z",
        "updatedAt": "2026-12-15T09:23:54.127Z",
    })
}

fn options(conversion_type: ConversionType) -> ConversionOptions {
    ConversionOptions {
        conversion_type,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    }
}

fn to_bitcoin(token: &str) -> ConversionType {
    ConversionType::ToBitcoin {
        from_token_identifier: token.to_string(),
    }
}

fn payment(id: &str, payment_type: PaymentType, invoice: Option<&str>) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type,
        status: PaymentStatus::Completed,
        amount: 2269,
        fees: 0,
        timestamp: now_secs(),
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: invoice.map(|invoice| SparkInvoicePaymentDetails {
                description: None,
                invoice: invoice.to_string(),
            }),
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    }
}

/// Stores an in-flight sent leg whose record names `pool_id`.
async fn store_sent_leg(storage: &Arc<dyn Storage>, pool_id: &str) {
    storage
        .apply_payment_update(payment(SENT, PaymentType::Send, None))
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            SENT.to_string(),
            PaymentMetadata {
                conversion_info: Some(ConversionInfo::Amm {
                    pool_id: pool_id.to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::RefundNeeded,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// A sent leg this device does not track, as another device's or a
/// restored wallet's is, nested under a receive.
async fn store_untracked_leg(storage: &Arc<dyn Storage>, status: ConversionStatus, age: u64) {
    storage
        .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
        .await
        .unwrap();
    storage
        .apply_payment_update(Payment {
            timestamp: now_secs() - age,
            ..payment(SENT, PaymentType::Send, None)
        })
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            SENT.to_string(),
            PaymentMetadata {
                parent_payment_id: Some(DELIVERY.to_string()),
                conversion_info: Some(ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "conversion".to_string(),
                    status,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// Another device's pending leg is settled once the device that placed
/// it has had time to, though this device never tracked it.
#[tokio::test]
async fn an_untracked_pending_leg_is_settled_after_the_grace() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("refunded", None, Some(REFUND))), false, 6).await;
    store_untracked_leg(
        &storage,
        ConversionStatus::Pending,
        STORED_LEG_GRACE_SECS + 1,
    )
    .await;
    storage
        .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
        .await
        .unwrap();

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Refunded)
    );
}

#[tokio::test]
async fn an_untracked_pending_leg_within_the_grace_is_left_to_its_device() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_untracked_leg(&storage, ConversionStatus::Pending, 0).await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
    assert!(http.requests.lock().unwrap().is_empty());
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Pending)
    );
}

/// An untracked leg whose order never settles is given up after a day,
/// so it does not stay pending on every device for good.
#[tokio::test]
async fn an_untracked_pending_leg_unsettled_after_a_day_needs_a_refund() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("processing", None, None)), false, 6).await;
    store_untracked_leg(
        &storage,
        ConversionStatus::Pending,
        IN_FLIGHT_ABANDONED_SECS + 1,
    )
    .await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::RefundNeeded)
    );
}

/// A refund needed for over a day is no longer asked about.
#[tokio::test]
async fn a_refund_needed_for_over_a_day_is_left_alone() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(Some(order("failed", None, None)), false, 6).await;
    store_untracked_leg(
        &storage,
        ConversionStatus::RefundNeeded,
        IN_FLIGHT_ABANDONED_SECS + 1,
    )
    .await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 0));
    assert!(http.requests.lock().unwrap().is_empty());
}

/// A delivery carries its conversion's pending record too, and is never
/// settled as a sent leg of its own, which would hide it from the list.
#[tokio::test]
async fn a_pending_delivery_is_not_settled_as_its_own_sent_leg() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_untracked_leg(
        &storage,
        ConversionStatus::Pending,
        STORED_LEG_GRACE_SECS + 1,
    )
    .await;
    storage
        .apply_payment_update(Payment {
            timestamp: now_secs() - STORED_LEG_GRACE_SECS - 1,
            ..payment(DELIVERY, PaymentType::Receive, None)
        })
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            DELIVERY.to_string(),
            PaymentMetadata {
                conversion_info: Some(ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::Pending,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    let listed: Vec<String> = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(
        listed,
        vec![DELIVERY.to_string()],
        "the send nests under its delivery, which stays listed"
    );
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Completed)
    );
}

/// A deposit whose call failed, and that no order ever named, is dropped
/// after a day with its delivery record.
#[tokio::test]
async fn a_deposit_never_funded_is_dropped_after_a_day() {
    let Fixture {
        converter, storage, ..
    } = fixture(None, false, 6).await;
    converter
        .track(InFlightConversion {
            quote_id: "q_1".to_string(),
            from_bitcoin: true,
            info: ConversionInfo::Amm {
                pool_id: "orchestra:q_1".to_string(),
                conversion_id: "conversion".to_string(),
                status: ConversionStatus::Pending,
                fee: None,
                purpose: Some(ConversionPurpose::AutoConversion),
                amount_adjustment: None,
                degradation: None,
            },
            deposit_id: Some(SENT.to_string()),
            sent_payment_id: None,
            created_at: now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
        })
        .await
        .unwrap();

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!(report.failed, 0, "nothing to mark");
    assert!(converter.in_flight().await.unwrap().is_empty());
    assert!(storage.get_payment_by_id(SENT.to_string()).await.is_err());
}

async fn status_of(storage: &Arc<dyn Storage>, id: &str) -> Option<ConversionStatus> {
    let payment = storage.get_payment_by_id(id.to_string()).await.unwrap();
    crate::utils::conversions::extract_conversion_info(payment.details)
        .map(|info| info.status().clone())
}

#[tokio::test]
async fn a_token_is_matched_by_its_decoded_identifier() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let from = converter
        .resolve_route(&ConversionType::FromBitcoin, Some(&USDB.to_string()))
        .await
        .unwrap();
    let to = converter
        .resolve_route(&to_bitcoin(USDB), None)
        .await
        .unwrap();

    assert_eq!(
        (from.source_asset.as_str(), from.destination_asset.as_str()),
        ("BTC", "USDB")
    );
    assert_eq!(
        (to.source_asset.as_str(), to.destination_asset.as_str()),
        ("USDB", "BTC")
    );
    assert!(converter.supports_token(USDB).await.unwrap());
}

#[tokio::test]
async fn a_token_without_a_route_is_invalid_input() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let unrouted = converter.resolve_route(&to_bitcoin(OTHER), None).await;
    let malformed = converter
        .resolve_route(&to_bitcoin("not-a-token"), None)
        .await;

    let Err(ConversionError::Sdk(SdkError::InvalidInput(reason))) = unrouted else {
        panic!("expected invalid input, got {unrouted:?}");
    };
    assert!(reason.contains("Convertible tokens: USDB"), "{reason}");
    assert!(matches!(
        malformed,
        Err(ConversionError::Sdk(SdkError::InvalidInput(_)))
    ));
    assert!(!converter.supports_token(OTHER).await.unwrap());
    assert!(!converter.supports_token("not-a-token").await.unwrap());
}

#[tokio::test]
async fn a_token_whose_decimals_disagree_is_unsupported() {
    let Fixture { converter, .. } = fixture(None, false, 8).await;

    assert!(!converter.supports_token(USDB).await.unwrap());
}

#[tokio::test]
async fn a_route_outage_is_a_network_error_not_an_unsupported_token() {
    let Fixture { converter, .. } = fixture(None, true, 6).await;

    let result = converter.resolve_route(&to_bitcoin(USDB), None).await;

    assert!(
        matches!(result, Err(ConversionError::Sdk(SdkError::NetworkError(_)))),
        "{result:?}"
    );
    assert!(converter.supports_token(USDB).await.is_err());
}

#[tokio::test]
async fn slippage_below_what_orchestra_fills_is_refused_before_quoting() {
    let Fixture {
        converter, http, ..
    } = fixture(None, false, 6).await;

    let result = converter
        .validate(
            Some(&ConversionOptions {
                max_slippage_bps: Some(1),
                ..options(ConversionType::FromBitcoin)
            }),
            &ConversionPurpose::SelfTransfer,
            Some(&USDB.to_string()),
            ConversionAmount::MinAmountOut(1_000_000),
        )
        .await;

    assert!(
        matches!(result, Err(ConversionError::Sdk(SdkError::InvalidInput(_)))),
        "{result:?}"
    );
    assert!(!http.requested("/v1/orchestration/estimate"));
}

#[tokio::test]
async fn a_set_input_conversion_is_refused_on_slippage_before_estimating() {
    let Fixture {
        converter, http, ..
    } = fixture(None, false, 6).await;

    let err = converter
        .convert(
            Arc::new(EventEmitter::new(false)),
            &ConversionOptions {
                max_slippage_bps: Some(1),
                ..options(ConversionType::FromBitcoin)
            },
            &ConversionPurpose::SelfTransfer,
            Some(&USDB.to_string()),
            ConversionAmount::AmountIn(3_000),
            None,
            None,
        )
        .await
        .err();

    assert!(
        matches!(err, Some(ConversionError::Sdk(SdkError::InvalidInput(_)))),
        "{err:?}"
    );
    assert!(!http.requested("/v1/orchestration/estimate"));
}

#[test]
fn an_input_within_the_slippage_of_the_approved_one_is_allowed() {
    // 1% slippage on 10_000 approved allows up to 10_100.
    assert!(check_amount_in_within_approved(10_000, 10_000, 100).is_ok());
    assert!(check_amount_in_within_approved(10_100, 10_000, 100).is_ok());
    assert!(check_amount_in_within_approved(5_000, 10_000, 100).is_ok());
}

#[test]
fn an_input_above_the_approved_one_and_its_slippage_is_refused() {
    assert!(check_amount_in_within_approved(10_101, 10_000, 100).is_err());
    // The whole balance a raised minimum sweeps in.
    assert!(check_amount_in_within_approved(1_000_000, 10_000, 100).is_err());
    assert!(check_amount_in_within_approved(10_001, 10_000, 0).is_err());
}

#[test]
fn an_approved_input_too_large_to_scale_is_its_own_ceiling() {
    assert!(check_amount_in_within_approved(u128::MAX, u128::MAX, 100).is_ok());
    assert!(check_amount_in_within_approved(u128::MAX, u128::MAX - 1, 100).is_err());
}

/// A required output is sized again at send from Orchestra's current
/// rate, so its input is held to the one approved at prepare.
#[tokio::test]
async fn an_input_sized_past_the_approved_one_is_refused_before_quoting() {
    let Fixture {
        converter, http, ..
    } = fixture(None, false, 6).await;
    let options = options(ConversionType::FromBitcoin);
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: "spark1recipient".to_string(),
    };
    let usdb = USDB.to_string();
    let approved = converter
        .validate(
            Some(&options),
            &purpose,
            Some(&usdb),
            ConversionAmount::MinAmountOut(1_000_000),
        )
        .await
        .unwrap()
        .unwrap()
        .amount_in;
    let convert = |approved_amount_in| {
        converter.convert(
            Arc::new(EventEmitter::new(false)),
            &options,
            &purpose,
            Some(&usdb),
            ConversionAmount::MinAmountOut(1_000_000),
            Some(approved_amount_in),
            None,
        )
    };

    // Within the approved input, the conversion goes on to the balance
    // check, which the empty test wallet fails.
    let within = convert(approved).await.err();
    assert!(
        matches!(
            within,
            Some(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
        ),
        "{within:?}"
    );

    // Against half that, the input sized now is twice what was approved.
    let past = convert(approved / 2).await.err();
    assert!(
        matches!(
            &past,
            Some(ConversionError::Sdk(SdkError::InvalidInput(message)))
                if message.contains("re-prepare")
        ),
        "{past:?}"
    );
    assert!(!http.requested("/v1/orchestration/quote"));
}

/// A token input raised to the minimum is refused when the balance can't
/// cover it, rather than estimated past what the wallet holds.
#[tokio::test]
async fn a_token_input_raised_past_the_balance_is_below_the_minimum() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let result = converter
        .validate(
            Some(&options(to_bitcoin(USDB))),
            &ConversionPurpose::SelfTransfer,
            None,
            ConversionAmount::MinAmountOut(100),
        )
        .await;

    let Err(ConversionError::Sdk(
        error @ SdkError::ConversionAmountOutOfRange {
            too_small: true,
            bound_amount: Some(_),
            ..
        },
    )) = &result
    else {
        panic!("{result:?}");
    };
    assert!(
        error
            .to_string()
            .starts_with("Conversion amount is below the minimum"),
        "{error}"
    );
}

/// Orchestra rounds USDB output down to the cent, so an exact-out
/// conversion is sized to still round to the request after slippage.
#[tokio::test]
async fn an_exact_out_conversion_covers_the_request_after_rounding() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let estimate = converter
        .validate(
            Some(&options(ConversionType::FromBitcoin)),
            &ConversionPurpose::SelfTransfer,
            Some(&USDB.to_string()),
            ConversionAmount::MinAmountOut(1_000_000),
        )
        .await
        .unwrap()
        .unwrap();

    assert!(estimate.amount_out >= 1_000_000, "{estimate:?}");
    assert_eq!(estimate.amount_out % 10_000, 0, "delivered in whole cents");
    // The unrounded output clears the request by the slippage tolerance.
    let gross = estimate.amount_in * RATE;
    let fees = (gross / 1000).max(10_000) + gross / 1000;
    assert!((gross - fees) * 9990 / 10_000 >= 1_000_000, "{estimate:?}");
}

/// A send reads an estimate at or under its amount in sats as one for an
/// amount in tokens, and pays the difference from the sats already held.
#[tokio::test]
async fn a_rounding_fee_does_not_hide_an_estimate_under_the_request() {
    let Fixture {
        converter, http, ..
    } = fixture_with_balance(None, false, 6, None, 1_000_000_000).await;
    *http.sats_rounding_fee.lock().unwrap() = 60_000;

    let estimate = converter
        .validate(
            Some(&options(to_bitcoin(USDB))),
            &ConversionPurpose::SelfTransfer,
            None,
            ConversionAmount::MinAmountOut(100_000),
        )
        .await
        .unwrap()
        .unwrap();

    assert!(estimate.amount_out > 100_000, "{estimate:?}");
}

/// A quote 2 sats under the 5,038 its input was sized to delivers at
/// least 5,030 against a 5,032 request. The input re-sized from the
/// quote's rate clears the request at that rate.
#[test]
fn a_short_quote_is_resized_from_its_own_rate() {
    let keep_bps = 9_990;
    let target = min_out_target(5_032, 1, keep_bps);
    assert_eq!(worst_case_out(5_036, keep_bps, 1), 5_030);

    let resized = requote_input(2_269_022, 5_036, target, keep_bps)
        .unwrap()
        .unwrap();

    let out = scale_floor(resized, 5_036, 2_269_022);
    assert!(worst_case_out(out, keep_bps, 1) >= 5_032, "{resized}");
}

/// A quote even slightly under the target can lose a whole cent of USDB to
/// the rounding. The re-sized input rounds to the request again.
#[test]
fn a_quote_a_cent_short_is_resized_to_round_to_the_request() {
    let keep_bps = 9_990;
    let target = min_out_target(1_000_000, 10_000, keep_bps);
    assert_eq!(worst_case_out(1_001_000, keep_bps, 10_000), 990_000);

    let resized = requote_input(2_252, 1_001_000, target, keep_bps)
        .unwrap()
        .unwrap();

    let out = scale_floor(resized, 1_001_000, 2_252);
    assert_eq!(
        worst_case_out(out, keep_bps, 10_000),
        1_000_000,
        "{resized}"
    );
}

/// Meeting the request at the rate of a quote that far under would cost
/// more than the slippage tolerance over the input.
#[test]
fn a_quote_short_past_the_slippage_is_not_resized() {
    let keep_bps = 9_990;
    let target = min_out_target(5_032, 1, keep_bps);

    assert_eq!(
        requote_input(2_269_022, 5_020, target, keep_bps).unwrap(),
        None
    );
}

/// Prices a 1 USDB conversion from bitcoin and quotes it, every quote
/// `shortfall` under its estimate. Returns the priced input, the input
/// quoted and how many quotes were asked for.
async fn quote_short_by(shortfall: u128) -> (u128, Result<u128, ConversionError>, usize) {
    let Fixture {
        converter, http, ..
    } = fixture(None, false, 6).await;
    *http.quote_shortfall.lock().unwrap() = shortfall;
    let options = options(ConversionType::FromBitcoin);
    let amount = ConversionAmount::MinAmountOut(1_000_000);
    let route = converter
        .resolve_route(&options.conversion_type, Some(&USDB.to_string()))
        .await
        .unwrap();
    let priced = converter
        .price(&route, &options, &amount, AffiliatePlan::Sdk)
        .await
        .unwrap();
    let priced_in = priced.amount_in;

    let quoted_in = converter
        .quote_conversion(
            &route,
            &options,
            &amount,
            priced,
            None,
            "spark1delivery",
            AffiliatePlan::Sdk,
        )
        .await
        .map(|(_, priced)| priced.amount_in);

    let quotes = http
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|url| url.contains("/v1/orchestration/quote"))
        .count();
    (priced_in, quoted_in, quotes)
}

#[tokio::test]
async fn a_quote_that_meets_the_request_is_kept() {
    let (priced_in, quoted_in, quotes) = quote_short_by(0).await;

    assert_eq!(quoted_in.unwrap(), priced_in);
    assert_eq!(quotes, 1);
}

/// The re-sized input is checked against the balance before it is quoted,
/// and the test wallet holds nothing.
#[tokio::test]
async fn a_short_quote_is_quoted_again_with_a_larger_input() {
    let (_, quoted_in, quotes) = quote_short_by(1_000).await;

    assert!(
        matches!(
            quoted_in,
            Err(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
        ),
        "{quoted_in:?}"
    );
    assert_eq!(quotes, 1);
}

/// Converts USDB to 5,032 sats for a wallet holding `balance`, with every
/// quote 2 sats short and the input `approve` returns for the estimated one
/// approved. Returns the approved input, why the conversion failed and how
/// many quotes were asked for. One that gets as far as the deposit fails
/// there, as its address is made up.
async fn convert_quoted_short(
    balance: u128,
    approve: impl Fn(u128) -> u128,
) -> (u128, ConversionError, usize) {
    let Fixture {
        converter, http, ..
    } = fixture_with_balance(None, false, 6, None, balance).await;
    *http.quote_shortfall.lock().unwrap() = 2;
    let options = options(to_bitcoin(USDB));
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: "spark1recipient".to_string(),
    };
    let estimate = converter
        .validate(
            Some(&options),
            &purpose,
            None,
            ConversionAmount::MinAmountOut(5_032),
        )
        .await
        .unwrap()
        .unwrap();
    let approved = approve(estimate.amount_in);

    let result = converter
        .convert(
            Arc::new(EventEmitter::new(false)),
            &options,
            &purpose,
            None,
            ConversionAmount::MinAmountOut(5_032),
            Some(approved),
            None,
        )
        .await;

    let quotes = http
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|url| url.contains("/v1/orchestration/quote"))
        .count();
    (approved, result.err().unwrap(), quotes)
}

/// The re-sized input alone is within the approved one. It leaves less than
/// the minimum behind, which raises it to the whole balance.
#[tokio::test]
async fn a_larger_input_raised_to_the_whole_balance_is_not_quoted_again() {
    let ample = 100_000_000;
    let (approved, err, quotes) = convert_quoted_short(ample, |estimated| estimated).await;
    assert!(
        matches!(&err, ConversionError::ConversionFailed(message)
            if message.starts_with("Deposit failed")),
        "{err:?}"
    );
    assert_eq!(quotes, 2);
    let min_from_amount = fixture(None, false, 6)
        .await
        .converter
        .fetch_limits(&FetchConversionLimitsRequest {
            conversion_type: to_bitcoin(USDB),
            token_identifier: None,
        })
        .await
        .unwrap()
        .min_from_amount
        .unwrap();

    let (_, err, quotes) =
        convert_quoted_short(approved + min_from_amount, |estimated| estimated).await;

    assert!(
        matches!(err, ConversionError::Sdk(SdkError::InvalidInput(_))),
        "{err:?}"
    );
    assert_eq!(quotes, 1);
}

/// With the price already at the approved limit, the first quote is allowed
/// and the slightly larger input that makes up for it is not.
#[tokio::test]
async fn a_larger_input_just_past_the_limit_is_not_quoted_again() {
    let slippage_bps = u128::from(DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS);
    let at_the_limit = |estimated: u128| (estimated * 10_000).div_ceil(10_000 + slippage_bps);

    let (_, err, quotes) = convert_quoted_short(100_000_000, at_the_limit).await;

    assert!(
        matches!(err, ConversionError::Sdk(SdkError::InvalidInput(_))),
        "{err:?}"
    );
    assert_eq!(quotes, 1);
}

#[tokio::test]
async fn a_quote_short_past_the_slippage_is_not_quoted_again() {
    let (_, quoted_in, quotes) = quote_short_by(5_000).await;

    assert!(
        matches!(
            &quoted_in,
            Err(ConversionError::ConversionFailed(message))
                if message.starts_with("The price moved")
        ),
        "{quoted_in:?}"
    );
    assert_eq!(quotes, 1);
}

/// Quotes 10 USDB to bitcoin as `amount`, every quote `shortfall` sats
/// under its estimate. Returns the input quoted and how many quotes were
/// asked for.
async fn quote_exact_in_short_by(
    amount: impl FnOnce(u128) -> ConversionAmount,
    shortfall: u128,
) -> (Result<u128, ConversionError>, usize) {
    let Fixture {
        converter, http, ..
    } = fixture(None, false, 6).await;
    *http.quote_shortfall.lock().unwrap() = shortfall;
    let options = options(to_bitcoin(USDB));
    let floor = converter
        .validate(
            Some(&options),
            &ConversionPurpose::SelfTransfer,
            None,
            ConversionAmount::AmountIn(10_000_000),
        )
        .await
        .unwrap()
        .unwrap()
        .amount_out;
    assert_eq!(floor, 22_403);
    let amount = amount(floor);
    let route = converter
        .resolve_route(&options.conversion_type, None)
        .await
        .unwrap();
    let priced = converter
        .price(&route, &options, &amount, AffiliatePlan::Sdk)
        .await
        .unwrap();

    let quoted_in = converter
        .quote_conversion(
            &route,
            &options,
            &amount,
            priced,
            None,
            "spark1delivery",
            AffiliatePlan::Sdk,
        )
        .await
        .map(|(_, priced)| priced.amount_in);

    let quotes = http
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|url| url.contains("/v1/orchestration/quote"))
        .count();
    (quoted_in, quotes)
}

/// 10 USDB estimates 22426 sats and the floor from `validate` is 22403
/// (net of slippage), so a quote 23 under its estimate still expects the floor.
#[tokio::test]
async fn an_exact_in_quote_expected_to_meet_its_floor_is_kept() {
    let (quoted_in, quotes) = quote_exact_in_short_by(
        |floor| ConversionAmount::AmountInWithMinOut {
            amount_in: 10_000_000,
            min_amount_out: floor,
        },
        23,
    )
    .await;

    assert_eq!(quoted_in.unwrap(), 10_000_000);
    assert_eq!(quotes, 1);
}

#[tokio::test]
async fn an_exact_in_quote_expected_under_its_floor_is_refused() {
    let (quoted_in, quotes) = quote_exact_in_short_by(
        |floor| ConversionAmount::AmountInWithMinOut {
            amount_in: 10_000_000,
            min_amount_out: floor,
        },
        24,
    )
    .await;

    assert!(
        matches!(
            &quoted_in,
            Err(ConversionError::ConversionFailed(message))
                if message.starts_with("The price moved")
        ),
        "{quoted_in:?}"
    );
    assert_eq!(quotes, 1);
}

#[tokio::test]
async fn an_exact_in_without_a_floor_takes_a_short_quote() {
    let (quoted_in, quotes) =
        quote_exact_in_short_by(|_| ConversionAmount::AmountIn(10_000_000), 1_000).await;

    assert_eq!(quoted_in.unwrap(), 10_000_000);
    assert_eq!(quotes, 1);
}

#[tokio::test]
async fn an_exact_in_estimate_is_less_slippage_with_the_fee_in_input_units() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let estimate = converter
        .validate(
            Some(&options(to_bitcoin(USDB))),
            &ConversionPurpose::SelfTransfer,
            None,
            ConversionAmount::AmountIn(10_000_000),
        )
        .await
        .unwrap()
        .unwrap();

    let net_sats = (10_000_000 - 20_000) / RATE;
    assert_eq!(estimate.amount_in, 10_000_000);
    assert_eq!(estimate.amount_out, net_sats * 9990 / 10_000);
    assert_eq!(estimate.fee, 20_000, "a token input's fee is in the token");
}

#[tokio::test]
async fn limits_come_from_the_route_with_a_margin() {
    let Fixture { converter, .. } = fixture(None, false, 6).await;

    let from_bitcoin = converter
        .fetch_limits(&FetchConversionLimitsRequest {
            conversion_type: ConversionType::FromBitcoin,
            token_identifier: Some(USDB.to_string()),
        })
        .await
        .unwrap();
    let to_bitcoin = converter
        .fetch_limits(&FetchConversionLimitsRequest {
            conversion_type: to_bitcoin(USDB),
            token_identifier: None,
        })
        .await
        .unwrap();

    // USD 0.80 plus 2%, in USDB and in sats at the probe's gross rate.
    assert_eq!(from_bitcoin.min_to_amount, Some(816_000));
    assert_eq!(
        from_bitcoin.min_from_amount,
        Some(816_000_u128.div_ceil(RATE))
    );
    assert_eq!(to_bitcoin.min_from_amount, Some(816_000));
    assert!(
        to_bitcoin
            .min_to_amount
            .is_some_and(|sats| sats < 816_000 / RATE)
    );
}

#[tokio::test]
async fn a_completed_order_completes_both_legs() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_sent_leg(&storage, "orchestra:q_1").await;
    storage
        .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
        .await
        .unwrap();

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Completed)
    );
    assert_eq!(
        status_of(&storage, DELIVERY).await,
        Some(ConversionStatus::Completed)
    );
    let delivery = storage
        .get_payment_by_id(DELIVERY.to_string())
        .await
        .unwrap();
    let Some(ConversionInfo::Amm { fee, pool_id, .. }) =
        crate::utils::conversions::extract_conversion_info(delivery.details)
    else {
        panic!("the delivery carries the conversion");
    };
    assert_eq!(pool_id, "orchestra:q_1");
    assert_eq!(fee, Some(12_848), "a BTC input's fee sits on the token leg");
}

#[tokio::test]
async fn a_refunded_order_nests_the_sent_leg_under_its_refund() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("refunded", None, Some(REFUND))), false, 6).await;
    store_sent_leg(&storage, "orchestra:q_1").await;
    storage
        .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
        .await
        .unwrap();

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Refunded)
    );
    assert_eq!(
        status_of(&storage, REFUND).await,
        Some(ConversionStatus::Refunded)
    );
    let listed: Vec<String> = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(
        listed,
        vec![REFUND.to_string()],
        "the send nests under its refund"
    );
}

#[tokio::test]
async fn an_order_in_flight_or_failed_is_left_for_the_next_pass() {
    for (status, expected) in [("swapping", (0, 1, 0)), ("failed", (0, 0, 1))] {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order(status, None, None)), false, 6).await;
        store_sent_leg(&storage, "orchestra:q_1").await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!(
            (report.refunded, report.skipped, report.failed),
            expected,
            "{status}"
        );
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded),
            "{status}"
        );
    }
}

#[tokio::test]
async fn an_amm_conversion_from_before_orchestra_is_skipped_without_a_request() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(None, false, 6).await;
    store_sent_leg(
        &storage,
        "037579aee81891fc3a28cbe7b13e565031d46248b420fb39dcb308598f472b4513",
    )
    .await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 0));
    assert!(http.requests.lock().unwrap().is_empty());
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::RefundNeeded)
    );
}

/// Stores a sent leg as the converter leaves it while its order runs, and
/// tracks it the way `convert` does.
async fn store_in_flight_leg(
    converter: &OrchestraTokenConverter,
    storage: &Arc<dyn Storage>,
    created_at: u64,
    deposited: bool,
) {
    let info = ConversionInfo::Amm {
        pool_id: "orchestra:q_1".to_string(),
        conversion_id: "conversion".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: Some(ConversionPurpose::AutoConversion),
        amount_adjustment: None,
        degradation: None,
    };
    if deposited {
        storage
            .apply_payment_update(payment(SENT, PaymentType::Send, None))
            .await
            .unwrap();
        storage
            .insert_payment_metadata(
                SENT.to_string(),
                PaymentMetadata {
                    conversion_info: Some(info.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    converter
        .track(InFlightConversion {
            quote_id: "q_1".to_string(),
            from_bitcoin: true,
            info,
            deposit_id: deposited.then(|| SENT.to_string()),
            sent_payment_id: deposited.then(|| SENT.to_string()),
            created_at,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_conversion_in_flight_is_pending_and_left_tracked() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("swapping", None, None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Pending)
    );
    assert_eq!(converter.in_flight().await.unwrap().len(), 1);
    let refund_needed = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: Some(ConversionFilter::AmmRefundNeeded),
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        refund_needed.is_empty(),
        "an order in flight needs no refund"
    );
}

#[tokio::test]
async fn a_tracked_conversion_is_settled_and_untracked() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;
    storage
        .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
        .await
        .unwrap();

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Completed)
    );
    assert_eq!(
        status_of(&storage, DELIVERY).await,
        Some(ConversionStatus::Completed)
    );
    assert!(converter.in_flight().await.unwrap().is_empty());
    let listed: Vec<String> = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(
        listed,
        vec![DELIVERY.to_string()],
        "the send nests under its delivery"
    );
}

#[tokio::test]
async fn a_conversion_found_by_lookup_is_untracked() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;
    storage
        .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
        .await
        .unwrap();

    let found = converter
        .find_completed_conversion(&SENT.parse().unwrap(), &ConversionPurpose::AutoConversion)
        .await
        .unwrap();

    assert_eq!(
        found.map(|r| r.received_payment_id),
        Some(DELIVERY.to_string())
    );
    assert!(converter.in_flight().await.unwrap().is_empty());
}

#[test]
fn a_deposit_is_matched_to_its_quote_by_receiver() {
    let key = |byte: u8| {
        let secp = bitcoin::secp256k1::Secp256k1::new();
        let secret = bitcoin::secp256k1::SecretKey::from_slice(&[byte; 32]).unwrap();
        PublicKey::from_secret_key(&secp, &secret)
    };
    let address = SparkAddress::new(key(1), spark_wallet::Network::Mainnet, None)
        .to_address_string()
        .unwrap();

    assert!(paid_to(&key(1), &address));
    assert!(!paid_to(&key(2), &address), "another quote's deposit");
}

#[tokio::test]
async fn an_expired_order_with_a_deposit_needs_a_refund() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("expired", None, None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::RefundNeeded)
    );
    assert_eq!(
        converter.in_flight().await.unwrap().len(),
        1,
        "kept for a late refund"
    );
}

/// An order that never settles is given up after a day, its deposit
/// marked as needing a refund, rather than asked about forever.
#[tokio::test]
async fn an_order_unsettled_after_a_day_is_given_up() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("unfulfilled", None, None)), false, 6).await;
    store_in_flight_leg(
        &converter,
        &storage,
        now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
        true,
    )
    .await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::RefundNeeded)
    );
    assert!(converter.in_flight().await.unwrap().is_empty());
}

/// An order that completed without naming its delivery is given up after
/// a day, its sent leg completed, rather than asked about forever. The
/// delivery's cached record stays, to tag a late delivery.
#[tokio::test]
async fn a_completed_order_naming_no_delivery_is_given_up_after_a_day() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", None, None)), false, 6).await;
    converter
        .cache_pending_delivery(
            "q_1",
            "invoice-1",
            ConversionInfo::Amm {
                pool_id: "orchestra:q_1".to_string(),
                conversion_id: "conversion".to_string(),
                status: ConversionStatus::Pending,
                fee: None,
                purpose: Some(ConversionPurpose::AutoConversion),
                amount_adjustment: None,
                degradation: None,
            },
        )
        .await
        .unwrap();
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert_eq!(
        converter.in_flight().await.unwrap().len(),
        1,
        "kept within the day"
    );

    store_in_flight_leg(
        &converter,
        &storage,
        now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
        true,
    )
    .await;
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert!(converter.in_flight().await.unwrap().is_empty());
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Completed)
    );
    assert!(
        ObjectCacheRepository::new(Arc::clone(&storage))
            .fetch_conversion_delivery_metadata("invoice-1")
            .await
            .unwrap()
            .is_some()
    );
}

/// The same cutoff applies to a leg this device does not track.
#[tokio::test]
async fn an_untracked_leg_whose_order_names_no_delivery_is_completed_after_a_day() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(Some(order("completed", None, None)), false, 6).await;
    store_untracked_leg(
        &storage,
        ConversionStatus::Pending,
        IN_FLIGHT_ABANDONED_SECS + 1,
    )
    .await;

    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Completed)
    );

    http.requests.lock().unwrap().clear();
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert!(
        http.requests.lock().unwrap().is_empty(),
        "no longer asked about"
    );
}

/// A failed order found by lookup stays tracked, like one found by a
/// pass, so a refund Orchestra makes later is still recorded.
#[tokio::test]
async fn a_failed_order_found_by_lookup_stays_tracked() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("failed", None, None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    let found = converter
        .find_completed_conversion(&SENT.parse().unwrap(), &ConversionPurpose::AutoConversion)
        .await
        .unwrap();

    assert!(found.is_none());
    assert_eq!(converter.in_flight().await.unwrap().len(), 1);
}

/// A conversion a live call is still finishing is left to that call.
#[tokio::test]
async fn a_conversion_held_by_a_live_call_is_left_to_it() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    let held = converter.hold("q_1");
    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Pending)
    );
    assert_eq!(converter.in_flight().await.unwrap().len(), 1);

    drop(held);
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert!(
        converter.in_flight().await.unwrap().is_empty(),
        "released to the refunder"
    );
}

struct Recorder(Arc<std::sync::Mutex<Vec<crate::SdkEvent>>>);

#[macros::async_trait]
impl crate::EventListener for Recorder {
    async fn on_event(&self, event: crate::SdkEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[tokio::test]
async fn a_self_transfer_finished_in_the_background_is_announced() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    let info = ConversionInfo::Amm {
        pool_id: "orchestra:q_1".to_string(),
        conversion_id: "conversion".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: Some(ConversionPurpose::SelfTransfer),
        amount_adjustment: None,
        degradation: None,
    };
    storage
        .apply_payment_update(payment(SENT, PaymentType::Send, None))
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            SENT.to_string(),
            PaymentMetadata {
                conversion_info: Some(info.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    storage
        .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
        .await
        .unwrap();
    converter
        .track(InFlightConversion {
            quote_id: "q_1".to_string(),
            from_bitcoin: true,
            info,
            deposit_id: Some(SENT.to_string()),
            sent_payment_id: Some(SENT.to_string()),
            created_at: now_secs(),
        })
        .await
        .unwrap();
    let emitter = EventEmitter::new(false);
    emitter
        .add_middleware(Box::new(super::super::TokenConversionMiddleware))
        .await;
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    emitter
        .add_external_listener(Box::new(Recorder(Arc::clone(&events))))
        .await;

    converter.refund_local_pending(&emitter).await.unwrap();

    let announced = events.lock().unwrap().iter().any(|event| {
        matches!(
            event,
            crate::SdkEvent::PaymentMetadataUpdated { payment } if payment.id == DELIVERY
        )
    });
    assert!(announced, "the received leg reaches listeners");
}

#[tokio::test]
async fn a_failed_order_marks_its_sent_leg_refund_needed() {
    let Fixture {
        converter, storage, ..
    } = fixture(Some(order("failed", None, None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::RefundNeeded)
    );
    assert_eq!(
        converter.in_flight().await.unwrap().len(),
        1,
        "kept for a late refund"
    );

    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert_eq!(
        (report.refunded, report.skipped, report.failed),
        (0, 0, 1),
        "settled once a pass"
    );

    store_in_flight_leg(
        &converter,
        &storage,
        now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
        true,
    )
    .await;
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert!(converter.in_flight().await.unwrap().is_empty());
}

/// A tracked conversion whose sent leg was not recorded is tracked with
/// it once a pass finds it stored, and not before.
#[tokio::test]
async fn a_sent_leg_found_by_a_pass_is_tracked_once_stored() {
    for stored in [true, false] {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("failed", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), stored).await;
        converter
            .track(InFlightConversion {
                deposit_id: Some(SENT.to_string()),
                sent_payment_id: None,
                ..converter.in_flight().await.unwrap().remove(0)
            })
            .await
            .unwrap();

        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        let tracked = converter.in_flight().await.unwrap();
        assert_eq!(tracked.len(), 1, "kept for a late refund");
        assert_eq!(
            tracked[0].sent_payment_id.as_deref(),
            stored.then_some(SENT),
            "stored: {stored}"
        );
    }
}

/// A failed per-receive conversion nests its sent leg under the receive,
/// where the scan of top-level payments can't see it, so a refund
/// Orchestra makes later is found through the tracked list.
#[tokio::test]
async fn a_nested_failed_conversion_refunded_later_is_recorded() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(Some(order("failed", None, None)), false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), true).await;
    storage
        .insert_payment_metadata(
            SENT.to_string(),
            PaymentMetadata {
                parent_payment_id: Some(DELIVERY.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    *http.order.lock().unwrap() = Some(order("refunded", None, Some(REFUND)));
    storage
        .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
        .await
        .unwrap();
    let report = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
    assert_eq!(
        status_of(&storage, SENT).await,
        Some(ConversionStatus::Refunded)
    );
    assert!(converter.in_flight().await.unwrap().is_empty());
}

/// A pending delivery record that could not be read or dropped does not
/// hold the conversion up, and never replaces the final record when the
/// delivery is synced again.
#[tokio::test]
async fn a_delivery_record_not_dropped_never_replaces_the_final_one() {
    let breaks = [
        (
            "UPDATE settings SET value = CAST(value AS BLOB) WHERE key = 'conversion_delivery_invoice-q_1'",
            "UPDATE settings SET value = CAST(value AS TEXT) WHERE key = 'conversion_delivery_invoice-q_1'",
        ),
        (
            "CREATE TRIGGER keep_record BEFORE DELETE ON settings \
             WHEN old.key LIKE 'conversion_delivery_metadata-%' \
             BEGIN SELECT RAISE(ABORT, 'kept'); END",
            "DROP TRIGGER keep_record",
        ),
    ];
    for (break_sql, restore_sql) in breaks {
        let Fixture {
            converter,
            storage,
            dir,
            ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        converter
            .cache_pending_delivery(
                "q_1",
                "invoice-1",
                ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::Pending,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                },
            )
            .await
            .unwrap();
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;
        let delivery = payment(DELIVERY, PaymentType::Receive, Some("invoice-1"));
        storage
            .apply_payment_update(delivery.clone())
            .await
            .unwrap();
        let db = rusqlite::Connection::open(dir.join("storage.sql")).unwrap();
        db.execute(break_sql, []).unwrap();

        let resumed = converter
            .convert(
                Arc::new(EventEmitter::new(false)),
                &options(ConversionType::FromBitcoin),
                &ConversionPurpose::AutoConversion,
                Some(&USDB.to_string()),
                ConversionAmount::AmountIn(2269),
                None,
                Some(SENT.parse().unwrap()),
            )
            .await
            .unwrap_or_else(|e| panic!("{break_sql}: {e}"));

        assert_eq!(resumed.received_payment_id, DELIVERY, "{break_sql}");
        assert!(converter.in_flight().await.unwrap().is_empty());
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );

        db.execute(restore_sql, []).unwrap();
        assert!(
            !apply_cached_delivery_metadata(&storage, &delivery)
                .await
                .unwrap(),
            "{break_sql}"
        );
        assert_eq!(
            status_of(&storage, DELIVERY).await,
            Some(ConversionStatus::Completed),
            "{break_sql}"
        );
        assert!(
            ObjectCacheRepository::new(Arc::clone(&storage))
                .fetch_conversion_delivery_metadata("invoice-1")
                .await
                .unwrap()
                .is_none(),
            "{break_sql}"
        );
    }
}

/// A failed read of the tracked list fails tracking, rather than saving
/// a list holding only the new entry.
#[tokio::test]
async fn a_failed_read_of_the_in_flight_list_fails_tracking() {
    let Fixture {
        converter,
        storage,
        dir,
        ..
    } = fixture(None, false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), false).await;
    // A blob where text is expected fails the read, and only the read.
    let db = rusqlite::Connection::open(dir.join("storage.sql")).unwrap();
    let set_type = |sql_type: &str| {
        db.execute(
            &format!(
                "UPDATE settings SET value = CAST(value AS {sql_type}) WHERE key = 'conversions_in_flight'"
            ),
            [],
        )
        .unwrap();
    };
    set_type("BLOB");

    let tracked = converter
        .track(InFlightConversion {
            quote_id: "q_2".to_string(),
            from_bitcoin: true,
            info: ConversionInfo::Amm {
                pool_id: "orchestra:q_2".to_string(),
                conversion_id: "conversion".to_string(),
                status: ConversionStatus::Pending,
                fee: None,
                purpose: Some(ConversionPurpose::AutoConversion),
                amount_adjustment: None,
                degradation: None,
            },
            deposit_id: None,
            sent_payment_id: None,
            created_at: now_secs(),
        })
        .await;
    let pass = converter
        .refund_local_pending(&EventEmitter::new(false))
        .await;

    set_type("TEXT");
    assert!(tracked.is_err());
    assert!(pass.is_err());
    let kept: Vec<String> = converter
        .in_flight()
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.quote_id)
        .collect();
    assert_eq!(kept, vec!["q_1".to_string()]);
}

#[tokio::test]
async fn a_quote_never_funded_is_dropped_after_a_day() {
    let Fixture {
        converter, storage, ..
    } = fixture(None, false, 6).await;
    store_in_flight_leg(&converter, &storage, now_secs(), false).await;

    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert_eq!(
        converter.in_flight().await.unwrap().len(),
        1,
        "kept within the day"
    );

    store_in_flight_leg(
        &converter,
        &storage,
        now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
        false,
    )
    .await;
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert!(converter.in_flight().await.unwrap().is_empty());
}

/// A delivery's lock holds back only that delivery: another one, or a
/// payment with no cached record, is applied without waiting.
#[tokio::test]
async fn a_held_delivery_lock_holds_back_no_other_payment() {
    let Fixture {
        converter, storage, ..
    } = fixture(None, false, 6).await;
    let pending = ConversionInfo::Amm {
        pool_id: "orchestra:q_2".to_string(),
        conversion_id: "conversion".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: Some(ConversionPurpose::AutoConversion),
        amount_adjustment: None,
        degradation: None,
    };
    converter
        .cache_pending_delivery("q_2", "other-invoice", pending)
        .await
        .unwrap();
    let other = payment(DELIVERY, PaymentType::Receive, Some("other-invoice"));
    storage.apply_payment_update(other.clone()).await.unwrap();
    let uncached = payment(REFUND, PaymentType::Receive, Some("uncached-invoice"));

    let held = lock_delivery("held-invoice").await;
    let applied = tokio::time::timeout(Duration::from_secs(5), async {
        (
            apply_cached_delivery_metadata(&storage, &other)
                .await
                .unwrap(),
            apply_cached_delivery_metadata(&storage, &uncached)
                .await
                .unwrap(),
        )
    })
    .await
    .expect("waited on another delivery's lock");
    drop(held);

    assert_eq!(applied, (true, false));
}

/// The pending record cached under the recipient invoice tags a delivery
/// that arrives first, and stops applying once the order has settled.
#[tokio::test]
async fn the_recipient_invoice_tags_the_delivery_until_the_order_settles() {
    let Fixture {
        converter,
        storage,
        http,
        ..
    } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
    let pending = ConversionInfo::Amm {
        pool_id: "orchestra:q_1".to_string(),
        conversion_id: "conversion".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: Some(ConversionPurpose::AutoConversion),
        amount_adjustment: None,
        degradation: None,
    };
    converter
        .cache_pending_delivery("q_1", "invoice-1", pending.clone())
        .await
        .unwrap();
    let delivery = payment(DELIVERY, PaymentType::Receive, Some("invoice-1"));
    storage
        .apply_payment_update(delivery.clone())
        .await
        .unwrap();

    assert!(
        apply_cached_delivery_metadata(&storage, &delivery)
            .await
            .unwrap()
    );
    let stored = storage
        .get_payment_by_id(DELIVERY.to_string())
        .await
        .unwrap();
    assert!(
        stored.is_conversion_child(),
        "tagged before its first event"
    );

    // A second delivery to the same invoice after the order settled.
    converter
        .cache_pending_delivery("q_1", "invoice-1", pending)
        .await
        .unwrap();
    store_sent_leg(&storage, "orchestra:q_1").await;
    converter
        .refund_local_pending(&EventEmitter::new(false))
        .await
        .unwrap();
    assert!(http.requested("/v1/orchestration/submit"));
    assert!(
        !apply_cached_delivery_metadata(&storage, &delivery)
            .await
            .unwrap()
    );
    assert_eq!(
        status_of(&storage, DELIVERY).await,
        Some(ConversionStatus::Completed)
    );
}
