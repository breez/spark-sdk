use std::sync::Arc;

use breez_sdk_common::buy::cashapp::CashAppProvider;
use macros::{async_test_all, test_all};

use super::{
    BridgeAmountSide, BridgeRecipient, BridgeRoutePair, BridgeRoutePairSide, BridgeStatus,
    BridgingClient, CreateBridgeRequest, GetBridgeStatusRequest, LightningFunded, LightningInvoice,
    LightningRefund, SellUsdcRequest, accepted_lightning_refund, amount_side,
    bridge_from_cash_app_response, check_lightning_address_accepts, check_refund_outlives,
    deposit_target, external_pair, is_listed, is_order_id, lightning_funded_bridge_response,
    requested_amount, resolve_amount, route_order, route_pays, route_supports_delivery_method,
    source_units, validate_spark_recipient,
};
use crate::cross_chain::{CrossChainProviderContext, CrossChainSendPrepared};
use crate::{
    BitcoinAddressDetails, BitcoinNetwork, Bolt11Invoice, Bolt11InvoiceDetails,
    CrossChainAddressDetails, CrossChainAddressFamily, CrossChainAmount, CrossChainFeeMode,
    CrossChainProvider, CrossChainRouteLimits, CrossChainRoutePair, DeliveryMethod, FeePolicy,
    InputType, LightningAddressDetails, LnurlPayRequestDetails, PaymentRequestSource, SdkError,
    SparkAddressDetails, SparkAsset,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn orchestra_context() -> CrossChainProviderContext {
    CrossChainProviderContext::Orchestra {
        quote_id: "q1".to_string(),
        deposit_address: "lnbc100u1pxyz".to_string(),
        deposit_amount: 5000,
    }
}

fn route_with_delivery_methods(methods: Vec<DeliveryMethod>) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        contract_address: None,
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: vec![],
        delivery_methods: methods,
        requested_amount: None,
    }
}

#[test_all]
fn route_supports_delivery_method_checks_membership() {
    let lightning_only = route_with_delivery_methods(vec![DeliveryMethod::Lightning]);
    // Cash App (Lightning) is supported; MoonPay (Bitcoin) is not.
    assert!(route_supports_delivery_method(
        &lightning_only,
        DeliveryMethod::Lightning
    ));
    assert!(!route_supports_delivery_method(
        &lightning_only,
        DeliveryMethod::Bitcoin
    ));

    let both =
        route_with_delivery_methods(vec![DeliveryMethod::Lightning, DeliveryMethod::Bitcoin]);
    assert!(route_supports_delivery_method(
        &both,
        DeliveryMethod::Bitcoin
    ));

    // An empty list matches nothing: a route must advertise its rails, so a
    // hand-built route can't slip a bad rail through to `prepare`.
    let empty = route_with_delivery_methods(vec![]);
    assert!(!route_supports_delivery_method(
        &empty,
        DeliveryMethod::Bitcoin
    ));
}

fn prepared(provider_context: CrossChainProviderContext) -> CrossChainSendPrepared {
    CrossChainSendPrepared {
        amount_in: 5000,
        asset_amount_in: 6_500_000,
        estimated_out: 6_450_000,
        fee_amount: 50_000,
        service_fee_amount: 47_684,
        service_fee_asset: Some("USDC".to_string()),
        service_fee_asset_decimals: Some(6),
        source_transfer_fee_sats: 0,
        fee_mode: CrossChainFeeMode::FeesExcluded,
        expires_at: "2026-07-25T08:09:26.770Z".to_string(),
        pair: CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            contract_address: None,
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: vec![],
            delivery_methods: vec![],
            requested_amount: None,
        },
        recipient_address: "0xabc".to_string(),
        token_identifier: None,
        provider_context,
        quote_read_token: None,
    }
}

#[test_all]
fn deposit_target_reads_orchestra_address_and_boltz_invoice() {
    assert_eq!(deposit_target(&orchestra_context()), "lnbc100u1pxyz");
    assert_eq!(
        deposit_target(&CrossChainProviderContext::Boltz {
            swap_id: "s1".to_string(),
            invoice: "lnbc200u1pboltz".to_string(),
            invoice_amount_sats: 5000,
            max_slippage_bps: 100,
        }),
        "lnbc200u1pboltz"
    );
}

#[test_all]
fn cashapp_url_built_from_deposit_target() {
    let url = CashAppProvider::build_url(&deposit_target(&orchestra_context()));
    assert_eq!(url, "https://cash.app/launch/lightning/lnbc100u1pxyz");
}

#[test_all]
fn orchestra_response_maps_stablecoin_fee() {
    let resp =
        bridge_from_cash_app_response(prepared(orchestra_context()), "https://x".to_string(), 5000)
            .unwrap();
    assert_eq!(resp.url, "https://x");
    assert_eq!(resp.expires_at, 1_784_966_966);
    assert_eq!(resp.amount_sats, 5000);
    assert_eq!(resp.estimated_out, 6_450_000);
    assert_eq!(resp.asset, "USDC");
    // Orchestra denominates its service fee in the stablecoin.
    assert_eq!(resp.service_fee_amount, 47_684);
    assert_eq!(resp.service_fee_asset.as_deref(), Some("USDC"));
    assert_eq!(resp.service_fee_asset_decimals, Some(6));
}

#[test_all]
fn boltz_response_reports_native_sats_fee() {
    let mut prepared = prepared(CrossChainProviderContext::Boltz {
        swap_id: "s1".to_string(),
        invoice: "lnbc200u1pboltz".to_string(),
        invoice_amount_sats: 5000,
        max_slippage_bps: 100,
    });
    // Boltz denominates its service fee in sats (service_fee_asset = None).
    prepared.service_fee_amount = 17;
    prepared.service_fee_asset = None;
    prepared.service_fee_asset_decimals = None;
    let resp = bridge_from_cash_app_response(prepared, "https://x".to_string(), 5000).unwrap();
    assert_eq!(resp.asset, "USDC");
    assert_eq!(resp.service_fee_amount, 17);
    assert_eq!(resp.service_fee_asset, None);
    assert_eq!(resp.service_fee_asset_decimals, None);
}

fn spark_address(network: BitcoinNetwork) -> SparkAddressDetails {
    SparkAddressDetails {
        address: "spark1merchant".to_string(),
        identity_public_key: "02".to_string(),
        network,
        source: PaymentRequestSource::default(),
    }
}

fn lightning_address(min_sendable: u64, max_sendable: u64) -> LightningAddressDetails {
    LightningAddressDetails {
        address: "alice@cash.app".to_string(),
        pay_request: LnurlPayRequestDetails {
            callback: "https://cash.app/callback".to_string(),
            min_sendable,
            max_sendable,
            metadata_str: "[]".to_string(),
            comment_allowed: 0,
            domain: "cash.app".to_string(),
            url: "https://cash.app/.well-known/lnurlp/alice".to_string(),
            address: Some("alice@cash.app".to_string()),
            allows_nostr: None,
            nostr_pubkey: None,
        },
    }
}

#[test_all]
fn spark_recipient_must_be_on_mainnet() {
    assert!(validate_spark_recipient(&spark_address(BitcoinNetwork::Bitcoin)).is_ok());
    assert!(matches!(
        validate_spark_recipient(&spark_address(BitcoinNetwork::Regtest)),
        Err(SdkError::InvalidInput(_))
    ));
}

#[test_all]
fn lightning_address_bounds_are_checked_in_msat() {
    let recipient = lightning_address(1_000_000, 100_000_000);
    assert!(check_lightning_address_accepts(&recipient, 1_000).is_ok());
    assert!(check_lightning_address_accepts(&recipient, 100_000).is_ok());
    assert!(check_lightning_address_accepts(&recipient, 999).is_err());
    assert!(check_lightning_address_accepts(&recipient, 100_001).is_err());
}

/// A client whose provider calls would fail, for checks that must reject
/// a request before anything is quoted.
fn offline_client() -> BridgingClient {
    struct Unreachable;

    #[macros::async_trait]
    impl platform_utils::HttpClient for Unreachable {
        async fn get(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected GET {url}")
        }
        async fn post(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected POST {url}")
        }
        async fn delete(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected DELETE {url}")
        }
    }

    struct NoConfig;

    #[macros::async_trait]
    impl flashnet::OrchestraConfigResolver for NoConfig {
        async fn resolve(&self) -> Result<flashnet::OrchestraConfig, flashnet::FlashnetError> {
            panic!("unexpected Orchestra config lookup")
        }
    }

    client_with(Arc::new(Unreachable), Arc::new(NoConfig))
}

fn client_with(
    http: Arc<dyn platform_utils::HttpClient>,
    config: Arc<dyn flashnet::OrchestraConfigResolver>,
) -> BridgingClient {
    struct NoFiat;

    #[macros::async_trait]
    impl breez_sdk_common::fiat::FiatService for NoFiat {
        async fn fetch_fiat_currencies(
            &self,
        ) -> Result<
            Vec<breez_sdk_common::fiat::FiatCurrency>,
            breez_sdk_common::error::ServiceConnectivityError,
        > {
            panic!("unexpected fiat lookup")
        }
        async fn fetch_fiat_rates(
            &self,
        ) -> Result<
            Vec<breez_sdk_common::fiat::Rate>,
            breez_sdk_common::error::ServiceConnectivityError,
        > {
            panic!("unexpected fiat lookup")
        }
    }

    client_with_fiat(http, config, Arc::new(NoFiat))
}

fn client_with_fiat(
    http: Arc<dyn platform_utils::HttpClient>,
    config: Arc<dyn flashnet::OrchestraConfigResolver>,
    fiat: Arc<dyn breez_sdk_common::fiat::FiatService>,
) -> BridgingClient {
    let quoter = Arc::new(crate::cross_chain::OrchestraQuoter::new(
        config,
        None,
        Arc::clone(&fiat),
        Arc::clone(&http),
    ));
    let moonpay = Arc::new(breez_sdk_common::buy::moonpay::MoonpayProvider::new(
        Arc::new(
            breez_sdk_common::breez_server::BreezServer::new(
                breez_sdk_common::breez_server::PRODUCTION_BREEZSERVER_URL,
                None,
                "test",
                None,
            )
            .unwrap(),
        ),
        Arc::clone(&http),
        String::new(),
    ));
    let input_parser = Arc::new(crate::sdk::SdkInputParser::new(
        breez_sdk_common::dns::Resolver::with_proxy(None).unwrap(),
        http,
        None,
    ));
    BridgingClient::new(None, quoter, fiat, input_parser, moonpay)
}

#[test_all]
fn a_lightning_refund_takes_a_lightning_address_cashtag_or_amountless_invoice() {
    let invoice = |amount_msat: Option<u64>, timestamp: u64| {
        InputType::Bolt11Invoice(Bolt11InvoiceDetails {
            amount_msat,
            description: None,
            description_hash: None,
            expiry: 3600,
            invoice: Bolt11Invoice {
                bolt11: "lnbc1refund".to_string(),
                source: PaymentRequestSource::default(),
            },
            min_final_cltv_expiry_delta: 144,
            network: BitcoinNetwork::Bitcoin,
            payee_pubkey: String::new(),
            payment_hash: String::new(),
            payment_secret: String::new(),
            routing_hints: vec![],
            timestamp,
        })
    };
    let now = 1_000_000;
    let accepted = |input: &str, parsed: Option<InputType>| {
        accepted_lightning_refund(input, parsed.as_ref(), now).map(|r| r.address)
    };

    assert_eq!(
        accepted("alice@example.com", None).as_deref(),
        Some("alice@example.com")
    );
    assert_eq!(accepted("$alice", None).as_deref(), Some("alice@cash.app"));
    assert_eq!(accepted("$not-a-tag", None), None);
    assert_eq!(
        accepted("lightning:lnbc1refund", Some(invoice(None, now))).as_deref(),
        Some("lnbc1refund")
    );
    // The refund sets the amount, and an expired invoice can't take it.
    assert_eq!(accepted("lnbc1", Some(invoice(Some(1_000), now))), None);
    assert_eq!(accepted("lnbc1", Some(invoice(None, now - 3600))), None);
    // Bridges run on mainnet, where a refund can't pay a test network.
    let mut testnet = invoice(None, now);
    if let InputType::Bolt11Invoice(details) = &mut testnet {
        details.network = BitcoinNetwork::Testnet3;
    }
    assert_eq!(accepted("lntb1", Some(testnet)), None);
    assert_eq!(accepted("0xabc", None), None);
    assert_eq!(
        accepted_lightning_refund("lnbc1", Some(&invoice(None, now)), now)
            .and_then(|r| r.expires_at),
        Some(now + 3600)
    );
}

#[test_all]
fn a_refund_invoice_must_outlive_the_bridge() {
    let bridge_expires_at = "2026-11-10T12:00:00Z";
    let bridge_secs = super::parse_rfc3339_to_unix_seconds(bridge_expires_at).unwrap();
    let invoice = |expires_at| LightningRefund {
        address: "lnbc1refund".to_string(),
        expires_at: Some(expires_at),
    };
    let address = LightningRefund {
        address: "alice@cash.app".to_string(),
        expires_at: None,
    };
    assert!(check_refund_outlives(None, bridge_expires_at).is_ok());
    assert!(check_refund_outlives(Some(&address), bridge_expires_at).is_ok());
    assert!(check_refund_outlives(Some(&invoice(bridge_secs)), bridge_expires_at).is_ok());
    assert_invalid_input(
        check_refund_outlives(
            Some(&invoice(bridge_secs.checked_sub(1).unwrap())),
            bridge_expires_at,
        ),
        "expires before the bridge",
    );
}

/// A client whose Orchestra knows one Lightning-funded order, `ord_1` of
/// quote `q_1`, with `status`. Its explorer names the source chain and
/// `/status` doesn't. An `unfulfilled` order timed out unpaid.
fn explorer_client(status: &'static str) -> BridgingClient {
    struct Explorer(&'static str);

    #[macros::async_trait]
    impl platform_utils::HttpClient for Explorer {
        async fn get(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            let mut operation = serde_json::json!({
                "id": "ord_1",
                "status": self.0,
                "quoteId": "q_1",
                "destinationChain": "base",
                "createdAt": "2026-11-10T10:00:00Z",
                "updatedAt": "2026-11-10T10:00:00Z",
            });
            if self.0 == "unfulfilled" {
                operation["errorCode"] = "lightning_deposit_timeout".into();
            }
            let body = if url.contains("/v1/orchestration/status?id=ord_1")
                || url.contains("/v1/orchestration/status?quoteId=q_1")
            {
                serde_json::json!({ "order": operation, "stages": [] })
            } else {
                assert!(
                    url.ends_with("/v1/explorer/operations?q=ord_1")
                        || url.ends_with("/v1/explorer/operations?q=q_1"),
                    "{url}"
                );
                operation["sourceChain"] = "lightning".into();
                serde_json::json!({
                    "operations": [{ "operation": operation, "partner": null, "refs": [] }],
                    "nextOffset": null,
                })
            };
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: body.to_string(),
                headers: std::collections::HashMap::new(),
            })
        }
        async fn post(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected POST {url}")
        }
        async fn delete(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected DELETE {url}")
        }
    }

    client_with(Arc::new(Explorer(status)), Arc::new(FixedConfig))
}

struct FixedConfig;

#[macros::async_trait]
impl flashnet::OrchestraConfigResolver for FixedConfig {
    async fn resolve(&self) -> Result<flashnet::OrchestraConfig, flashnet::FlashnetError> {
        Ok(flashnet::OrchestraConfig {
            base_url: "https://orchestra.test".to_string(),
            api_key: "key".to_string(),
        })
    }
}

#[async_test_all]
async fn an_unpaid_lightning_bridge_is_created_until_its_order_expires() {
    // The order was last updated in 2026-11, so an `unfulfilled` one is
    // past the late-payment window.
    for (order_status, expected) in [
        ("processing", BridgeStatus::Created),
        ("expired", BridgeStatus::Expired),
        ("unfulfilled", BridgeStatus::Expired),
        ("swapping", BridgeStatus::Pending),
    ] {
        for status_token in [None, Some("rt_order".to_string())] {
            let response = explorer_client(order_status)
                .get_bridge_status(GetBridgeStatusRequest {
                    bridge_id: "ord_1".to_string(),
                    status_token: status_token.clone(),
                })
                .await
                .unwrap();
            assert_eq!(response.status, expected, "{order_status} {status_token:?}");
        }
    }
}

#[async_test_all]
async fn a_completed_lightning_bridge_reports_its_payment_hash_without_a_token() {
    /// Orchestra with one completed Lightning delivery, `ord_1` under
    /// `q_1`. Only `/status` with the token `/submit` issues gives its hash.
    struct Delivered;

    #[macros::async_trait]
    impl platform_utils::HttpClient for Delivered {
        async fn get(
            &self,
            url: String,
            headers: Option<std::collections::HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            let mut order = serde_json::json!({
                "id": "ord_1",
                "status": "completed",
                "quoteId": "q_1",
                "destinationChain": "lightning",
                "createdAt": "2026-11-10T10:00:00Z",
                "updatedAt": "2026-11-10T10:00:00Z",
            });
            let body = if url.ends_with("/v1/explorer/operations?q=q_1") {
                serde_json::json!({
                    "operations": [{ "operation": order, "partner": null, "refs": [] }],
                    "nextOffset": null,
                })
            } else {
                assert!(url.ends_with("/v1/orchestration/status?id=ord_1"), "{url}");
                let token = headers.unwrap_or_default().remove("X-Read-Token");
                assert_eq!(token.as_deref(), Some("rt_renewed"));
                order["lightningPaymentHash"] = "hash".into();
                serde_json::json!({ "order": order, "stages": [] })
            };
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: body.to_string(),
                headers: std::collections::HashMap::new(),
            })
        }
        async fn post(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            assert!(url.ends_with("/v1/orchestration/submit"), "{url}");
            let body = serde_json::json!({
                "orderId": "ord_1",
                "status": "completed",
                "readToken": "rt_renewed",
            });
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: body.to_string(),
                headers: std::collections::HashMap::new(),
            })
        }
        async fn delete(
            &self,
            url: String,
            _: Option<std::collections::HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            panic!("unexpected DELETE {url}")
        }
    }

    let response = client_with(Arc::new(Delivered), Arc::new(FixedConfig))
        .get_bridge_status(GetBridgeStatusRequest {
            bridge_id: "q_1".to_string(),
            status_token: None,
        })
        .await
        .unwrap();
    assert_eq!(response.status, BridgeStatus::Completed);
    assert_eq!(response.delivery_payment_hash.as_deref(), Some("hash"));
}

#[async_test_all]
async fn a_lightning_quote_whose_failed_submit_created_its_order_reads_as_unpaid() {
    // `/status` names no source chain, so only the timed-out order is
    // known to be funded over Lightning there.
    for (order_status, status_token, expected) in [
        ("processing", None, BridgeStatus::Created),
        ("unfulfilled", None, BridgeStatus::Expired),
        ("unfulfilled", Some("rt_quote"), BridgeStatus::Expired),
        ("expired", None, BridgeStatus::Expired),
        ("swapping", None, BridgeStatus::Pending),
    ] {
        let response = explorer_client(order_status)
            .get_bridge_status(GetBridgeStatusRequest {
                bridge_id: "q_1".to_string(),
                status_token: status_token.map(str::to_string),
            })
            .await
            .unwrap();
        assert_eq!(response.status, expected, "{order_status} {status_token:?}");
    }
}

/// Orchestra serving one Lightning to Base USDC route. Its quotes charge
/// what was asked, with a mainnet BOLT11 for that amount. `/submit`
/// answers `submit`, `/status` by quote id answers `quote_status`, and
/// each POST is recorded.
struct LightningQuoting {
    submit: (u16, serde_json::Value),
    quote_status: (u16, serde_json::Value),
    posts: std::sync::Mutex<Vec<String>>,
}

impl LightningQuoting {
    fn new(submit: (u16, serde_json::Value)) -> Arc<Self> {
        Self::with_quote_status(
            submit,
            (
                404,
                serde_json::json!({ "error": { "code": "not_found", "message": "Order not found" } }),
            ),
        )
    }

    fn with_quote_status(
        submit: (u16, serde_json::Value),
        quote_status: (u16, serde_json::Value),
    ) -> Arc<Self> {
        Arc::new(Self {
            submit,
            quote_status,
            posts: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn posts(&self) -> Vec<String> {
        self.posts.lock().unwrap().clone()
    }

    fn respond(status: u16, body: &serde_json::Value) -> platform_utils::HttpResponse {
        platform_utils::HttpResponse {
            status,
            body: body.to_string(),
            headers: std::collections::HashMap::new(),
        }
    }
}

fn mainnet_invoice(amount_sats: u64) -> String {
    use bitcoin::hashes::{Hash, sha256};
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};

    let secp = Secp256k1::new();
    let key = SecretKey::from_slice(&[42u8; 32]).unwrap();
    InvoiceBuilder::new(Currency::Bitcoin)
        .description("bridge".to_string())
        .payment_hash(sha256::Hash::hash(&[1u8; 32]))
        .payment_secret(PaymentSecret([0u8; 32]))
        .duration_since_epoch(std::time::Duration::from_secs(1_796_720_000))
        .min_final_cltv_expiry_delta(144)
        .amount_milli_satoshis(amount_sats.checked_mul(1000).unwrap())
        .build_signed(|hash| secp.sign_ecdsa_recoverable(hash, &key))
        .unwrap()
        .to_string()
}

#[macros::async_trait]
impl platform_utils::HttpClient for LightningQuoting {
    async fn get(
        &self,
        url: String,
        _: Option<std::collections::HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        if url.contains("/v1/orchestration/status?quoteId=q_ln") {
            return Ok(Self::respond(self.quote_status.0, &self.quote_status.1));
        }
        assert!(
            url.contains("/v1/orchestration/limits"),
            "unexpected GET {url}"
        );
        let routes = serde_json::json!({ "routes": [{
            "sourceChain": "lightning", "sourceAsset": "BTC",
            "destinationChain": "base", "destinationAsset": "USDC",
            "source": {
                "chain": "lightning", "asset": "BTC", "contractAddress": null,
                "decimals": 8, "chainId": null,
            },
            "destination": {
                "chain": "base", "asset": "USDC",
                "contractAddress": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
                "decimals": 6, "chainId": "8453",
            },
            "limits": {},
        }]});
        Ok(Self::respond(200, &routes))
    }

    async fn post(
        &self,
        url: String,
        _: Option<std::collections::HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        let body = body.unwrap_or_default();
        let path = url.rsplit('/').next().unwrap_or_default();
        self.posts.lock().unwrap().push(format!("{path} {body}"));
        if path == "submit" {
            return Ok(Self::respond(self.submit.0, &self.submit.1));
        }
        assert_eq!(path, "quote", "unexpected POST {url}");
        let request: serde_json::Value = serde_json::from_str(&body).unwrap();
        let amount_sats: u64 = request["amount"].as_str().unwrap().parse().unwrap();
        let quote = serde_json::json!({
            "quoteId": "q_ln", "depositAddress": mainnet_invoice(amount_sats),
            "amountIn": request["amount"], "estimatedOut": "4950000",
            "feeAmount": "50000", "totalFeeAmount": "50000", "feeAsset": "USDC",
            "feeBps": 100, "expiresAt": "2026-12-08T10:02:00Z", "readToken": "rt_quote",
        });
        Ok(Self::respond(200, &quote))
    }

    async fn delete(
        &self,
        url: String,
        _: Option<std::collections::HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        panic!("unexpected DELETE {url}")
    }
}

/// A `FiatService` quoting BTC at $100,000.
struct FixedFiat;

#[macros::async_trait]
impl breez_sdk_common::fiat::FiatService for FixedFiat {
    async fn fetch_fiat_currencies(
        &self,
    ) -> Result<
        Vec<breez_sdk_common::fiat::FiatCurrency>,
        breez_sdk_common::error::ServiceConnectivityError,
    > {
        Ok(Vec::new())
    }
    async fn fetch_fiat_rates(
        &self,
    ) -> Result<Vec<breez_sdk_common::fiat::Rate>, breez_sdk_common::error::ServiceConnectivityError>
    {
        Ok(vec![breez_sdk_common::fiat::Rate {
            coin: "USD".to_string(),
            value: 100_000.0,
        }])
    }
}

/// Creates a bridge paying 5 USDC on Base over Lightning, against an
/// Orchestra whose `/submit` answers `submit`.
async fn create_lightning_bridge(
    submit: (u16, serde_json::Value),
) -> (super::CreateBridgeResponse, Vec<String>) {
    create_lightning_bridge_with(LightningQuoting::new(submit)).await
}

async fn create_lightning_bridge_with(
    http: Arc<LightningQuoting>,
) -> (super::CreateBridgeResponse, Vec<String>) {
    let client = client_with_fiat(
        Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
        Arc::new(FixedConfig),
        Arc::new(FixedFiat),
    );
    let recipient = "0x0000000000000000000000000000000000000001";
    let route = client
        .get_routes(super::GetBridgeRoutesRequest {
            recipient: recipient.to_string(),
        })
        .await
        .unwrap()
        .routes
        .into_iter()
        .find(|route| route.source.chain == "lightning")
        .unwrap();
    let response = client
        .create_bridge(CreateBridgeRequest {
            amount: Some(5_000_000),
            fee_policy: Some(crate::FeePolicy::FeesIncluded),
            ..create_request(recipient, route)
        })
        .await
        .unwrap();
    (response, http.posts())
}

#[async_test_all]
async fn a_lightning_bridge_is_its_order_once_the_quote_is_submitted() {
    let (response, posts) = create_lightning_bridge((
        200,
        serde_json::json!({
            "orderId": "ord_ln", "status": "processing", "readToken": "rt_order",
        }),
    ))
    .await;
    assert_eq!(response.bridge_id, "ord_ln");
    assert_eq!(response.status_token.as_deref(), Some("rt_order"));
    assert_eq!(response.info.quote_id, "q_ln");
    assert_eq!(response.info.deposit_amount, 5000);
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert!(posts[0].starts_with("quote "), "{posts:?}");
    assert_eq!(posts[1], r#"submit {"quoteId":"q_ln"}"#);
}

#[async_test_all]
async fn a_lightning_bridge_stays_the_quote_when_the_submit_fails() {
    let (response, posts) = create_lightning_bridge((
        409,
        serde_json::json!({ "error": { "code": "conflict", "message": "Conflict" } }),
    ))
    .await;
    assert_eq!(response.bridge_id, "q_ln");
    assert_eq!(response.status_token, None);
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert_eq!(posts[1], r#"submit {"quoteId":"q_ln"}"#);
}

#[async_test_all]
async fn a_lightning_bridge_is_the_order_a_failed_submit_created() {
    let http = LightningQuoting::with_quote_status(
        (
            409,
            serde_json::json!({ "error": { "code": "conflict", "message": "Conflict" } }),
        ),
        (
            200,
            serde_json::json!({
                "order": {
                    "id": "ord_ln", "status": "processing", "quoteId": "q_ln",
                    "createdAt": "2026-12-08T10:00:00Z", "updatedAt": "2026-12-08T10:00:00Z",
                },
                "stages": [],
            }),
        ),
    );
    let (response, _) = create_lightning_bridge_with(http).await;
    assert_eq!(response.bridge_id, "ord_ln");
    assert_eq!(response.status_token, None);
}

fn create_request(recipient: &str, route: BridgeRoutePair) -> CreateBridgeRequest {
    CreateBridgeRequest {
        recipient: recipient.to_string(),
        route,
        amount: Some(10_000_000),
        refund_address: None,
        fee_policy: None,
        max_slippage_bps: None,
    }
}

fn assert_invalid_input<T: std::fmt::Debug>(result: Result<T, SdkError>, contains: &str) {
    match result {
        Err(SdkError::InvalidInput(message)) => {
            assert!(message.contains(contains), "{message}");
        }
        other => panic!("expected InvalidInput containing {contains:?}, got {other:?}"),
    }
}

fn base_address() -> CrossChainAddressDetails {
    CrossChainAddressDetails {
        address: "0x0000000000000000000000000000000000000001".to_string(),
        address_family: CrossChainAddressFamily::Evm,
        contract_address: None,
        chain_id: None,
        amount: None,
    }
}

const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";

fn side(chain: &str, asset: &str, contract: Option<&str>, decimals: u8) -> BridgeRoutePairSide {
    BridgeRoutePairSide {
        chain: chain.to_string(),
        chain_id: None,
        asset: asset.to_string(),
        contract_address: contract.map(str::to_string),
        decimals,
    }
}

fn base_usdc() -> BridgeRoutePairSide {
    BridgeRoutePairSide {
        chain_id: Some("8453".to_string()),
        ..side("base", "USDC", Some(BASE_USDC), 6)
    }
}

fn base_usdt() -> BridgeRoutePairSide {
    BridgeRoutePairSide {
        chain_id: Some("8453".to_string()),
        ..side(
            "base",
            "USDT",
            Some("0xfde4C96c8593536E31F229EA8f37b2ADa2699bb2"),
            6,
        )
    }
}

fn tron_usdt() -> BridgeRoutePairSide {
    side(
        "tron",
        "USDT",
        Some("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t"),
        6,
    )
}

fn solana_usdc() -> BridgeRoutePairSide {
    side(
        "solana",
        "USDC",
        Some("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
        6,
    )
}

fn base_weth() -> BridgeRoutePairSide {
    side(
        "base",
        "WETH",
        Some("0x4200000000000000000000000000000000000006"),
        18,
    )
}

fn spark_btc() -> BridgeRoutePairSide {
    side("spark", "BTC", None, 8)
}

fn spark_usdb() -> BridgeRoutePairSide {
    side("spark", "USDB", Some("btkn1usdb"), 6)
}

fn lightning_btc() -> BridgeRoutePairSide {
    side("lightning", "BTC", None, 8)
}

fn native(chain: &str, chain_id: Option<&str>, asset: &str, decimals: u8) -> BridgeRoutePairSide {
    BridgeRoutePairSide {
        chain_id: chain_id.map(str::to_string),
        ..side(chain, asset, None, decimals)
    }
}

fn base_eth() -> BridgeRoutePairSide {
    native("base", Some("8453"), "ETH", 18)
}

fn ethereum_eth() -> BridgeRoutePairSide {
    native("ethereum", Some("1"), "ETH", 18)
}

fn bsc_bnb() -> BridgeRoutePairSide {
    native("bsc", Some("56"), "BNB", 18)
}

fn tron_trx() -> BridgeRoutePairSide {
    native("tron", Some("728126428"), "TRX", 6)
}

fn solana_sol() -> BridgeRoutePairSide {
    native(
        "solana",
        Some("solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp"),
        "SOL",
        9,
    )
}

fn xrp_xrp() -> BridgeRoutePairSide {
    native("xrp", Some("xrp:mainnet"), "XRP", 6)
}

fn zcash_zec() -> BridgeRoutePairSide {
    native("zcash", Some("zcash:mainnet"), "ZEC", 8)
}

fn bitcoin_btc() -> BridgeRoutePairSide {
    native("bitcoin", None, "BTC", 8)
}

fn pair(source: BridgeRoutePairSide, destination: BridgeRoutePairSide) -> BridgeRoutePair {
    BridgeRoutePair {
        provider: CrossChainProvider::Orchestra,
        amount_side: amount_side(&destination.asset),
        source,
        destination,
        limits: None,
        requested_amount: None,
    }
}

fn spark_recipient() -> BridgeRecipient {
    BridgeRecipient::Spark(spark_address(BitcoinNetwork::Bitcoin))
}

fn lightning_recipient() -> BridgeRecipient {
    BridgeRecipient::Lightning(lightning_address(1_000, 1_000_000))
}

fn base_recipient() -> BridgeRecipient {
    BridgeRecipient::CrossChain(base_address())
}

fn other_chain_recipient(address: &str, family: CrossChainAddressFamily) -> BridgeRecipient {
    BridgeRecipient::CrossChain(CrossChainAddressDetails {
        address: address.to_string(),
        address_family: family,
        ..base_address()
    })
}

fn bitcoin_recipient() -> BridgeRecipient {
    BridgeRecipient::Bitcoin(BitcoinAddressDetails {
        address: "bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj".to_string(),
        network: BitcoinNetwork::Bitcoin,
        source: PaymentRequestSource::default(),
    })
}

#[test_all]
fn route_pays_each_kind_of_recipient() {
    let (spark, lightning, base) = (spark_recipient(), lightning_recipient(), base_recipient());

    assert!(route_pays(&spark, &pair(base_usdc(), spark_btc())));
    assert!(route_pays(&spark, &pair(tron_usdt(), spark_usdb())));
    assert!(!route_pays(&spark, &pair(base_usdc(), lightning_btc())));
    assert!(!route_pays(&spark, &pair(lightning_btc(), spark_btc())));

    assert!(route_pays(&lightning, &pair(base_usdc(), lightning_btc())));
    assert!(!route_pays(&lightning, &pair(base_usdc(), spark_btc())));

    assert!(route_pays(&base, &pair(lightning_btc(), base_usdc())));
    assert!(route_pays(&base, &pair(tron_usdt(), base_usdc())));
    assert!(route_pays(&base, &pair(base_usdt(), base_usdc())));
    // A payer on Spark sends from their wallet instead.
    assert!(!route_pays(&base, &pair(spark_btc(), base_usdc())));
    assert!(!route_pays(&base, &pair(tron_usdt(), solana_usdc())));
}

#[test_all]
fn route_pays_no_other_tokens_or_sources() {
    let (spark, base) = (spark_recipient(), base_recipient());
    assert!(!route_pays(&spark, &pair(base_weth(), spark_btc())));
    assert!(!route_pays(&base, &pair(tron_usdt(), base_weth())));
    assert!(!route_pays(
        &spark,
        &pair(side("bitcoin", "BTC", None, 8), spark_btc())
    ));
    // A deposit whose chain can't be told from its token takes no refund
    // address that could be checked.
    assert!(!route_pays(
        &spark,
        &pair(side("ton", "USDT", None, 6), spark_btc())
    ));
}

#[test_all]
fn route_pays_the_token_and_chain_the_address_names() {
    let usdc = BridgeRecipient::CrossChain(CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_lowercase()),
        ..base_address()
    });
    assert!(route_pays(&usdc, &pair(tron_usdt(), base_usdc())));
    assert!(!route_pays(&usdc, &pair(tron_usdt(), base_usdt())));

    let on_base = BridgeRecipient::CrossChain(CrossChainAddressDetails {
        chain_id: Some(8453),
        ..base_address()
    });
    assert!(route_pays(&on_base, &pair(tron_usdt(), base_usdc())));
    let on_arbitrum = BridgeRecipient::CrossChain(CrossChainAddressDetails {
        chain_id: Some(42161),
        ..base_address()
    });
    assert!(!route_pays(&on_arbitrum, &pair(tron_usdt(), base_usdc())));
}

fn solana_uri(
    contract: Option<&str>,
    amount: Option<CrossChainAmount>,
) -> CrossChainAddressDetails {
    CrossChainAddressDetails {
        address: "DGSmPaqHiXo1urAjzRnENxVTymUPmocafcnJZMxybw9v".to_string(),
        address_family: CrossChainAddressFamily::Solana,
        contract_address: contract.map(str::to_string),
        chain_id: None,
        amount,
    }
}

#[test_all]
fn requested_amount_is_in_the_destination_stablecoins_units() {
    let usdc = solana_usdc().contract_address;
    let details = solana_uri(
        usdc.as_deref(),
        Some(CrossChainAmount::Decimal {
            amount: "5.50".to_string(),
        }),
    );
    assert_eq!(
        requested_amount(&pair(lightning_btc(), solana_usdc()), &details),
        Some(5_500_000)
    );
    assert_eq!(
        requested_amount(&pair(tron_usdt(), solana_usdc()), &details),
        Some(5_500_000)
    );

    let eip681 = CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_lowercase()),
        chain_id: Some(8453),
        amount: Some(CrossChainAmount::BaseUnits { amount: 5_000_000 }),
        ..base_address()
    };
    assert_eq!(
        requested_amount(&pair(lightning_btc(), base_usdc()), &eip681),
        Some(5_000_000)
    );
}

#[test_all]
fn an_unset_amount_pays_the_requested_amount_with_fees_on_top() {
    let usdc = solana_usdc().contract_address;
    let uri = |amount: &str| {
        BridgeRecipient::CrossChain(solana_uri(
            usdc.as_deref(),
            Some(CrossChainAmount::Decimal {
                amount: amount.to_string(),
            }),
        ))
    };
    let route = pair(lightning_btc(), solana_usdc());

    assert_eq!(
        resolve_amount(&uri("5.50"), &route, None, None).unwrap(),
        5_500_000
    );
    assert_eq!(
        resolve_amount(&uri("5.50"), &route, Some(1_000_000), None).unwrap(),
        1_000_000
    );
    assert_invalid_input(
        resolve_amount(&uri("5.50"), &route, None, Some(FeePolicy::FeesIncluded)),
        "FeesIncluded",
    );
    assert_invalid_input(
        resolve_amount(&uri("0"), &route, None, None),
        "greater than 0",
    );
    let no_amount = BridgeRecipient::CrossChain(solana_uri(usdc.as_deref(), None));
    assert_invalid_input(
        resolve_amount(&no_amount, &route, None, None),
        "Amount is required",
    );
    assert_invalid_input(
        resolve_amount(
            &lightning_recipient(),
            &pair(base_usdc(), lightning_btc()),
            None,
            None,
        ),
        "Amount is required",
    );
}

#[test_all]
fn requested_amount_needs_the_named_stablecoin() {
    let decimal = || {
        Some(CrossChainAmount::Decimal {
            amount: "5.50".to_string(),
        })
    };
    let usdc = solana_usdc().contract_address;
    // A native SOL amount: SOL is paid in sats, not SOL.
    assert_eq!(
        requested_amount(
            &pair(lightning_btc(), solana_sol()),
            &solana_uri(None, decimal())
        ),
        None
    );
    // Another token, and a URI requesting no amount.
    assert_eq!(
        requested_amount(
            &pair(lightning_btc(), solana_usdc()),
            &solana_uri(
                Some("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB"),
                decimal()
            )
        ),
        None
    );
    assert_eq!(
        requested_amount(
            &pair(lightning_btc(), solana_usdc()),
            &solana_uri(usdc.as_deref(), None)
        ),
        None
    );
}

#[test_all]
fn route_pays_usdc_on_hypercore_to_an_evm_address() {
    // HyperCore names a token by index, not by an EVM address.
    let hypercore_usdc = BridgeRoutePairSide {
        chain_id: Some("1337".to_string()),
        ..side(
            "hypercore",
            "USDC",
            Some("0x00000000000000000000000000000000"),
            8,
        )
    };
    let base = base_recipient();
    assert!(route_pays(
        &base,
        &pair(lightning_btc(), hypercore_usdc.clone())
    ));
    assert!(route_pays(&base, &pair(tron_usdt(), hypercore_usdc)));
}

#[test_all]
fn route_pays_a_native_coin_from_lightning_on_the_recipients_chain() {
    let base = base_recipient();
    assert!(route_pays(&base, &pair(lightning_btc(), base_eth())));
    assert!(route_pays(&base, &pair(lightning_btc(), bsc_bnb())));
    assert!(route_pays(&base, &pair(lightning_btc(), ethereum_eth())));
    assert!(!route_pays(&base, &pair(lightning_btc(), tron_trx())));
    assert!(!route_pays(&base, &pair(lightning_btc(), solana_sol())));
    // Only Lightning pays a native coin.
    assert!(!route_pays(&base, &pair(base_usdc(), base_eth())));
    assert!(!route_pays(&base, &pair(tron_usdt(), bsc_bnb())));
    // A token that isn't a stablecoin stays out.
    assert!(!route_pays(&base, &pair(lightning_btc(), base_weth())));

    let on_ethereum = BridgeRecipient::CrossChain(CrossChainAddressDetails {
        chain_id: Some(1),
        ..base_address()
    });
    assert!(route_pays(
        &on_ethereum,
        &pair(lightning_btc(), ethereum_eth())
    ));
    assert!(!route_pays(
        &on_ethereum,
        &pair(lightning_btc(), base_eth())
    ));
    let usdc = BridgeRecipient::CrossChain(CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_string()),
        ..base_address()
    });
    assert!(!route_pays(&usdc, &pair(lightning_btc(), base_eth())));

    let tron = other_chain_recipient(
        "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t",
        CrossChainAddressFamily::Tron,
    );
    assert!(route_pays(&tron, &pair(lightning_btc(), tron_trx())));
    assert!(!route_pays(&tron, &pair(lightning_btc(), base_eth())));
    let xrp = other_chain_recipient(
        "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
        CrossChainAddressFamily::Xrp,
    );
    assert!(route_pays(&xrp, &pair(lightning_btc(), xrp_xrp())));
    assert!(!route_pays(&xrp, &pair(lightning_btc(), zcash_zec())));
    let zcash = other_chain_recipient(
        "t1KRqwQhktLV4BjbNLiuH6pb3AMoszZKcQB",
        CrossChainAddressFamily::Zcash,
    );
    assert!(route_pays(&zcash, &pair(lightning_btc(), zcash_zec())));
}

#[test_all]
fn route_pays_bitcoin_on_chain_only_from_lightning() {
    let bitcoin = bitcoin_recipient();
    assert!(route_pays(&bitcoin, &pair(lightning_btc(), bitcoin_btc())));
    assert!(!route_pays(&bitcoin, &pair(base_usdc(), bitcoin_btc())));
    assert!(!route_pays(&bitcoin, &pair(lightning_btc(), base_usdc())));
    assert!(!route_pays(&bitcoin, &pair(lightning_btc(), spark_btc())));
    assert!(!route_pays(
        &base_recipient(),
        &pair(lightning_btc(), bitcoin_btc())
    ));
    assert!(!route_pays(
        &spark_recipient(),
        &pair(lightning_btc(), bitcoin_btc())
    ));
}

#[test_all]
fn routes_list_stablecoins_ahead_of_native_coins_for_each_source() {
    let mut routes = [
        pair(lightning_btc(), base_eth()),
        pair(tron_usdt(), base_usdc()),
        pair(lightning_btc(), bsc_bnb()),
        pair(lightning_btc(), base_usdt()),
        pair(lightning_btc(), base_usdc()),
    ];
    routes.sort_by(|a, b| route_order(a).cmp(&route_order(b)));
    let listed: Vec<_> = routes
        .iter()
        .map(|r| (r.source.asset.as_str(), r.destination.asset.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("BTC", "USDC"),
            ("BTC", "USDT"),
            ("BTC", "BNB"),
            ("BTC", "ETH"),
            ("USDT", "USDC"),
        ]
    );
}

#[test_all]
fn amount_side_is_the_recipients_stablecoin_or_what_the_payer_pays() {
    for (route, side) in [
        (
            pair(lightning_btc(), base_usdc()),
            BridgeAmountSide::Destination,
        ),
        (
            pair(tron_usdt(), spark_usdb()),
            BridgeAmountSide::Destination,
        ),
        (pair(base_usdc(), spark_btc()), BridgeAmountSide::Source),
        (pair(base_usdc(), lightning_btc()), BridgeAmountSide::Source),
        (pair(lightning_btc(), base_eth()), BridgeAmountSide::Source),
        (
            pair(lightning_btc(), bitcoin_btc()),
            BridgeAmountSide::Source,
        ),
    ] {
        assert_eq!(amount_side(&route.destination.asset), side, "{route:?}");
    }
    assert_eq!(
        source_units(&pair(lightning_btc(), base_eth()), 50_000).unwrap(),
        50_000
    );
}

#[async_test_all]
async fn parse_recipient_takes_a_mainnet_bitcoin_address() {
    let client = offline_client();
    for input in [
        "bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj",
        "bitcoin:bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj?amount=0.001",
    ] {
        let recipient = client.parse_recipient(input).await;
        assert!(
            matches!(&recipient, Ok(BridgeRecipient::Bitcoin(details))
                if details.address == "bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj"),
            "{input}: {recipient:?}"
        );
    }
    assert_invalid_input(
        client
            .parse_recipient("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx")
            .await,
        "not a mainnet address",
    );
}

#[test_all]
fn is_listed_matches_both_sides_exactly() {
    let listed = vec![pair(tron_usdt(), base_usdc())];
    assert!(is_listed(&listed, &pair(tron_usdt(), base_usdc())));
    let wrong_chain = BridgeRoutePairSide {
        chain_id: Some("1".to_string()),
        ..base_usdc()
    };
    assert!(!is_listed(&listed, &pair(tron_usdt(), wrong_chain)));
    let wrong_token = BridgeRoutePairSide {
        contract_address: Some("TOther".to_string()),
        ..tron_usdt()
    };
    assert!(!is_listed(&listed, &pair(wrong_token, base_usdc())));
}

#[test_all]
fn source_units_rescales_a_stablecoin_destination() {
    let bsc_usdt = side(
        "bsc",
        "USDT",
        Some("0x55d398326f99059fF775485246999027B3197955"),
        18,
    );
    assert_eq!(
        source_units(&pair(bsc_usdt.clone(), base_usdc()), 10_000_000).unwrap(),
        10_000_000_000_000_000_000
    );
    assert_eq!(
        source_units(&pair(bsc_usdt, lightning_btc()), 10_000_000_000_000_000_000).unwrap(),
        10_000_000_000_000_000_000
    );
}

#[test_all]
fn external_pair_moves_the_local_asset_within_the_route_limits() {
    let usdb = SparkAsset::Token {
        token_identifier: "btkn1usdb".to_string(),
    };
    let route = BridgeRoutePair {
        limits: Some(CrossChainRouteLimits {
            min_amount: None,
            max_amount: None,
            min_usd_cents: Some(200),
            max_usd_cents: None,
        }),
        ..pair(tron_usdt(), spark_usdb())
    };
    let external = external_pair(
        &route,
        &route.source,
        Some((usdb.clone(), DeliveryMethod::Spark)),
    );
    assert_eq!(external.chain, "tron");
    assert_eq!(
        external.contract_address.as_deref(),
        Some("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")
    );
    assert_eq!(
        external.limits_for(&usdb).and_then(|l| l.min_usd_cents),
        Some(200)
    );
    assert_eq!(external.delivery_methods, vec![DeliveryMethod::Spark]);

    let bare = external_pair(&route, &route.source, None);
    assert!(bare.accepted_assets.is_empty() && bare.delivery_methods.is_empty());
}

#[async_test_all]
async fn create_bridge_rejects_a_route_that_does_not_pay_the_recipient() {
    let client = offline_client();
    for (recipient, route) in [
        (spark_recipient(), pair(base_usdc(), lightning_btc())),
        (lightning_recipient(), pair(base_usdc(), spark_btc())),
        (base_recipient(), pair(spark_btc(), base_usdc())),
        (base_recipient(), pair(tron_usdt(), base_weth())),
        (base_recipient(), pair(base_usdc(), base_eth())),
        (bitcoin_recipient(), pair(base_usdc(), bitcoin_btc())),
    ] {
        assert_invalid_input(
            client
                .create_bridge_for(
                    &recipient,
                    create_request("", route),
                    LightningInvoice::Quote,
                )
                .await,
            "doesn't pay this recipient",
        );
    }
    // An address on another chain parses without a lookup.
    assert_invalid_input(
        client
            .create_bridge(create_request(
                "0x0000000000000000000000000000000000000001",
                pair(spark_btc(), base_usdc()),
            ))
            .await,
        "doesn't pay this recipient",
    );
}

#[async_test_all]
async fn create_bridge_requires_a_refund_address_to_pay_a_lightning_address() {
    let result = offline_client()
        .create_bridge_for(
            &lightning_recipient(),
            create_request("", pair(base_usdc(), lightning_btc())),
            LightningInvoice::Quote,
        )
        .await;
    assert_invalid_input(result, "refund address is required");
}

#[async_test_all]
async fn a_refund_address_is_optional_otherwise() {
    let client = offline_client();
    let route = external_pair(&pair(tron_usdt(), base_usdc()), &tron_usdt(), None);
    assert_eq!(
        client.validate_refund_address(None, &route).await.unwrap(),
        None
    );
}

#[async_test_all]
async fn create_bridge_rejects_a_non_mainnet_spark_recipient() {
    let result = offline_client()
        .create_bridge_for(
            &BridgeRecipient::Spark(spark_address(BitcoinNetwork::Regtest)),
            create_request("", pair(base_usdc(), spark_btc())),
            LightningInvoice::Quote,
        )
        .await;
    assert_invalid_input(result, "not a mainnet address");
}

#[async_test_all]
async fn create_bridge_rejects_a_zero_amount_and_other_providers_before_any_lookup() {
    // The offline client fails the test on a lookup of the address.
    let client = offline_client();
    let route = pair(base_usdc(), lightning_btc());

    let mut request = create_request("alice@example.com", route.clone());
    request.amount = Some(0);
    assert_invalid_input(client.create_bridge(request).await, "greater than 0");

    let mut route = route;
    route.provider = CrossChainProvider::Boltz;
    assert_invalid_input(
        client
            .create_bridge(create_request("alice@example.com", route))
            .await,
        "only supported on Orchestra",
    );
}

#[async_test_all]
async fn cash_app_bridges_take_only_cash_app_routes_and_recipients() {
    let client = offline_client();
    assert_invalid_input(
        client
            .bridge_from_cash_app(create_request(
                "0x0000000000000000000000000000000000000001",
                pair(tron_usdt(), base_usdc()),
            ))
            .await,
        "over Lightning",
    );

    for recipient in [
        "alice@example.com",
        "sp1pgss8s9wq7kafdwppyynpr0xzx7v9x8nyx0",
    ] {
        assert_invalid_input(
            client
                .bridge_to_cash_app(create_request(
                    recipient,
                    pair(base_usdc(), lightning_btc()),
                ))
                .await,
            "not a Cash App username",
        );
    }
    // A Cash App user, however written, is bridged as any other recipient.
    for recipient in ["alice", "$alice", "alice@cash.app"] {
        let mut request = create_request(recipient, pair(base_usdc(), lightning_btc()));
        request.amount = Some(0);
        assert_invalid_input(client.bridge_to_cash_app(request).await, "greater than 0");
    }
}

#[async_test_all]
async fn a_lightning_bridge_rejects_a_refund_address_it_cannot_refund() {
    let client = offline_client();
    assert_eq!(client.lightning_refund_address(None).await.unwrap(), None);
    assert_eq!(
        client.lightning_refund_address(Some("  ")).await.unwrap(),
        None
    );
    assert_eq!(
        client
            .lightning_refund_address(Some(" $alice "))
            .await
            .unwrap()
            .map(|r| r.address)
            .as_deref(),
        Some("alice@cash.app")
    );
    assert_invalid_input(
        client
            .lightning_refund_address(Some("0x0000000000000000000000000000000000000001"))
            .await,
        "Lightning refund address",
    );
}

#[async_test_all]
async fn sell_usdc_rejects_bad_input_before_any_lookup() {
    // The offline client fails the test on the IP address lookup.
    let client = offline_client();
    let request = |chain: &str| SellUsdcRequest {
        chain: chain.to_string(),
        redirect_url: "https://example.com/sold".to_string(),
        amount: None,
        refund_address: None,
        fiat_currency: None,
        client_ip: None,
    };
    let solana_address = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
    for (request, contains) in [
        (request("optimism"), "doesn't sell USDC on optimism"),
        (
            SellUsdcRequest {
                redirect_url: "myapp://sold".to_string(),
                ..request("base")
            },
            "https redirect URL",
        ),
        (
            SellUsdcRequest {
                amount: Some(0),
                ..request("base")
            },
            "non-zero amount",
        ),
        (
            SellUsdcRequest {
                refund_address: Some(solana_address.to_string()),
                ..request("Base")
            },
            "not an address on Base",
        ),
        (
            SellUsdcRequest {
                fiat_currency: Some("euro".to_string()),
                ..request("solana")
            },
            "not a currency code",
        ),
        (
            SellUsdcRequest {
                client_ip: Some("localhost".to_string()),
                ..request("solana")
            },
            "not an IP address",
        ),
    ] {
        assert_invalid_input(client.sell_usdc(request).await, contains);
    }
}

#[test_all]
fn lightning_funded_response_describes_the_invoice_and_the_stablecoin() {
    let response = lightning_funded_bridge_response(LightningFunded {
        prepared: prepared(orchestra_context()),
        deposit_target: "lnbc100u1pxyz".to_string(),
        amount_sats: 5000,
        order_id: None,
    })
    .unwrap();
    assert_eq!(response.bridge_id, "q1");
    assert_eq!(response.payment_request, "lnbc100u1pxyz");
    assert_eq!(response.info.deposit_address, "lnbc100u1pxyz");
    assert_eq!(response.info.deposit_amount, 5000);
    assert_eq!(response.info.expected_received_amount, 6_450_000);
    assert_eq!(response.info.destination_asset, "USDC");
    assert_eq!(response.info.token_identifier, None);
    assert_eq!(response.info.service_fee_asset.as_deref(), Some("USDC"));
    assert_eq!(response.info.expires_at, 1_784_966_966);
}

#[test_all]
fn an_onramp_bridge_is_identified_by_its_order() {
    let response = lightning_funded_bridge_response(LightningFunded {
        prepared: prepared(orchestra_context()),
        deposit_target: "lnbc100u1pxyz".to_string(),
        amount_sats: 5000,
        order_id: Some("ord_1".to_string()),
    })
    .unwrap();
    assert_eq!(response.bridge_id, "ord_1");
    assert_eq!(response.info.quote_id, "q1");
    assert!(is_order_id(&response.bridge_id));
    assert!(!is_order_id("q1"));
}
