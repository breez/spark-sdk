use std::collections::{HashMap, HashSet};

use syn::visit::Visit;
use tsify_next::Tsify;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::wasm_bindgen_test;

use super::{
    BridgeAmountSide, BridgeRoutePair, BridgeRoutePairSide, CheckRecoverFundsRequest,
    CrossChainAcceptedAsset, CrossChainAddressDetails, CrossChainAddressFamily, CrossChainAmount,
    CrossChainProvider, CrossChainRouteFilter, CrossChainRouteLimits, CrossChainRoutePair,
    DeliveryMethod, DepositInfo, MaxFee, MaxOnchainFee, PaymentRequest, ReceivePaymentMethod,
    RecoverFundsLeaf, RecoverFundsResponse, RecoveryMethod, SparkAsset,
};

// Values the SDK returns must be accepted back, BigInts included, inside the
// tagged enums the models macro generates.

fn route_with_limits() -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "solana".to_string(),
        chain_id: None,
        asset: "USDC".to_string(),
        contract_address: None,
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: vec![CrossChainAcceptedAsset {
            asset: SparkAsset::Bitcoin,
            limits: Some(CrossChainRouteLimits {
                min_amount: Some(1_200),
                max_amount: Some(u128::MAX),
                min_usd_cents: Some(80),
                max_usd_cents: None,
            }),
        }],
        delivery_methods: vec![DeliveryMethod::Spark],
        requested_amount: None,
    }
}

#[wasm_bindgen_test]
fn payment_request_accepts_a_route_with_amount_limits() {
    let request = PaymentRequest::CrossChain {
        address: "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM".to_string(),
        route: route_with_limits(),
        max_slippage_bps: None,
        target_overpay_bps: None,
    };
    let js = request.into_js().unwrap();
    let PaymentRequest::CrossChain { route, .. } = PaymentRequest::from_js(js).unwrap() else {
        panic!("expected a cross-chain request");
    };
    let limits = route.accepted_assets[0].limits.as_ref().unwrap();
    assert_eq!(limits.min_amount, Some(1_200));
    assert_eq!(limits.max_amount, Some(u128::MAX));
}

#[wasm_bindgen_test]
fn route_filter_accepts_address_details_with_an_amount() {
    for amount in [
        CrossChainAmount::BaseUnits { amount: 5_000_000 },
        CrossChainAmount::Decimal {
            amount: "5.50".to_string(),
        },
    ] {
        let filter = CrossChainRouteFilter::Send {
            address_details: CrossChainAddressDetails {
                address: "0x742d35Cc6634C0532925a3b844Bc454e4438f44e".to_string(),
                address_family: CrossChainAddressFamily::Evm,
                contract_address: None,
                chain_id: Some(1),
                amount: Some(amount),
            },
            delivery_method: None,
        };
        let js = filter.into_js().unwrap();
        let CrossChainRouteFilter::Send {
            address_details, ..
        } = CrossChainRouteFilter::from_js(js).unwrap()
        else {
            panic!("expected a send filter");
        };
        assert!(matches!(
            address_details.amount,
            Some(
                CrossChainAmount::BaseUnits { amount: 5_000_000 }
                    | CrossChainAmount::Decimal { .. }
            )
        ));
        if let Some(CrossChainAmount::Decimal { amount }) = address_details.amount {
            assert_eq!(amount, "5.50");
        }
    }
}

#[wasm_bindgen_test]
fn amount_reads_from_a_tagged_object() {
    let js = js_sys::JSON::parse(r#"{ "type": "baseUnits", "amount": "5500000" }"#).unwrap();
    assert!(matches!(
        CrossChainAmount::from_js(js).unwrap(),
        CrossChainAmount::BaseUnits { amount: 5_500_000 }
    ));
    let js = js_sys::JSON::parse(r#"{ "type": "decimal", "amount": "5.50" }"#).unwrap();
    assert!(matches!(
        CrossChainAmount::from_js(js).unwrap(),
        CrossChainAmount::Decimal { amount } if amount == "5.50"
    ));
}

#[wasm_bindgen_test]
fn payment_request_keeps_the_routes_requested_amount() {
    let request = PaymentRequest::CrossChain {
        address: "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM".to_string(),
        route: CrossChainRoutePair {
            requested_amount: Some(5_500_000),
            ..route_with_limits()
        },
        max_slippage_bps: None,
        target_overpay_bps: None,
    };
    let js = request.into_js().unwrap();
    let PaymentRequest::CrossChain { route, .. } = PaymentRequest::from_js(js).unwrap() else {
        panic!("expected a cross-chain request");
    };
    assert_eq!(route.requested_amount, Some(5_500_000));
}

#[wasm_bindgen_test]
fn bridge_route_keeps_its_requested_amount() {
    let side = |chain: &str, asset: &str| BridgeRoutePairSide {
        chain: chain.to_string(),
        chain_id: None,
        asset: asset.to_string(),
        contract_address: None,
        decimals: 6,
    };
    let route = BridgeRoutePair {
        provider: CrossChainProvider::Orchestra,
        source: side("lightning", "BTC"),
        destination: side("solana", "USDC"),
        limits: None,
        amount_side: BridgeAmountSide::Destination,
        requested_amount: Some(5_500_000),
    };
    let route = BridgeRoutePair::from_js(route.into_js().unwrap()).unwrap();
    assert_eq!(route.requested_amount, Some(5_500_000));
}

#[wasm_bindgen_test]
fn a_recovery_an_earlier_version_stored_does_not_parse() {
    let request = js_sys::JSON::parse(
        r#"{
            "recovery": {
                "recoverableValueSat": 100000,
                "totalFeeSat": 900,
                "cpfpFeeSat": 500,
                "fanoutFeeSat": 0,
                "sweepFeeSat": 400,
                "leaves": [{ "leafId": "leaf-1", "value": 100000 }],
                "transactions": [],
                "fundingInputs": [
                    { "type": "p2tr", "txid": "bb", "vout": 0, "value": 5000, "pubkey": "02ab" }
                ]
            }
        }"#,
    )
    .unwrap();

    assert!(CheckRecoverFundsRequest::from_js(request).is_err());
}

#[wasm_bindgen_test]
fn a_recovery_this_version_returned_is_read() {
    let request = CheckRecoverFundsRequest {
        recovery: RecoverFundsResponse {
            recoverable_value_sats: 100_000,
            total_fee_sats: 900,
            cooperative_fee_sats: 0,
            cpfp_fee_sats: 500,
            fanout_fee_sats: 0,
            refund_fee_sats: 0,
            sweep_fee_sats: 400,
            leaves: vec![RecoverFundsLeaf {
                leaf_id: "leaf-1".to_string(),
                value_sats: 100_000,
                method: RecoveryMethod::Unilateral,
            }],
            failed: Vec::new(),
            transactions: Vec::new(),
            funding_inputs: Vec::new(),
            fee_rate_sat_per_vbyte: 2,
            destination: "bcrt1qdestination".to_string(),
        },
    };
    let js = request.into_js().unwrap();

    let Ok(read) = CheckRecoverFundsRequest::from_js(js) else {
        panic!("expected the recovery to be read");
    };

    assert_eq!(read.recovery.leaves.len(), 1);
}

#[wasm_bindgen_test]
fn tagged_enums_read_bigints_beyond_u64() {
    let method = ReceivePaymentMethod::CrossChain {
        route: route_with_limits(),
        amount: u128::MAX - 1,
        destination: Some(SparkAsset::Token {
            token_identifier: "btkn1".to_string(),
        }),
        fee_mode: None,
        max_slippage_bps: None,
        target_overpay_bps: None,
        refund_address: None,
    };
    let js = method.into_js().unwrap();
    let ReceivePaymentMethod::CrossChain {
        route,
        amount,
        destination: Some(SparkAsset::Token { token_identifier }),
        ..
    } = ReceivePaymentMethod::from_js(js).unwrap()
    else {
        panic!("expected a cross-chain method paying out a token");
    };
    assert_eq!(amount, u128::MAX - 1);
    assert_eq!(token_identifier, "btkn1");
    let limits = route.accepted_assets[0].limits.as_ref().unwrap();
    assert_eq!(limits.max_amount, Some(u128::MAX));

    let js = ReceivePaymentMethod::SparkAddress.into_js().unwrap();
    assert!(matches!(
        ReceivePaymentMethod::from_js(js).unwrap(),
        ReceivePaymentMethod::SparkAddress
    ));
}

#[wasm_bindgen_test]
fn tagged_enums_read_amounts_passed_as_strings() {
    let js = js_sys::eval(
        "({ amount: '340282366920938463463374607431768211455', expiryTime: 60, type: 'sparkInvoice' })",
    )
    .unwrap();
    let ReceivePaymentMethod::SparkInvoice {
        amount,
        expiry_time,
        ..
    } = ReceivePaymentMethod::from_js(js).unwrap()
    else {
        panic!("expected a Spark invoice method");
    };
    assert_eq!(amount, Some(u128::MAX));
    assert_eq!(expiry_time, Some(60));
}

#[wasm_bindgen_test]
fn tagged_enums_report_what_is_wrong() {
    let message = |source: &str| {
        let Err(error) = ReceivePaymentMethod::from_js(js_sys::eval(source).unwrap()) else {
            panic!("expected {source} to be rejected");
        };
        let error: js_sys::Error = wasm_bindgen::JsValue::from(error).dyn_into().unwrap();
        String::from(error.message())
    };
    assert!(message("({ type: 'nope' })").starts_with("unknown variant `nope`"));
    assert_eq!(message("({ amount: 1n })"), "missing field `type`");
    assert_eq!(
        message("({ type: 'crossChain', amount: 'lots' })"),
        "expected a u128 BigInt, got JsValue(\"lots\")"
    );
}

fn stored_max_claim_fee(max_claim_fee: &str) -> Option<MaxFee> {
    let source = format!(
        "({{ txid: 'tx', vout: 0, amountSats: 1000, isMature: true, maxClaimFee: {max_claim_fee} }})"
    );
    DepositInfo::from_js(js_sys::eval(&source).unwrap())
        .unwrap()
        .max_claim_fee
}

#[wasm_bindgen_test]
fn deposits_read_a_max_claim_fee_stored_in_either_shape() {
    let current =
        stored_max_claim_fee("{ onchain: { type: 'fixed', amount: 500 }, proportionalPpm: 1000 }")
            .unwrap();
    assert!(matches!(
        current.onchain,
        MaxOnchainFee::Fixed { amount: 500 }
    ));
    assert_eq!(current.proportional_ppm, Some(1_000));
    assert_eq!(current.fixed_sats, None);

    let flat =
        stored_max_claim_fee("{ type: 'rate', satPerVbyte: 4, proportionalPpm: 750 }").unwrap();
    assert!(matches!(
        flat.onchain,
        MaxOnchainFee::Rate { sat_per_vbyte: 4 }
    ));
    assert_eq!(flat.proportional_ppm, Some(750));
    assert_eq!(flat.fixed_sats, None);

    let flat_without_ppm = stored_max_claim_fee("{ type: 'fixed', amount: 25000 }").unwrap();
    assert!(matches!(
        flat_without_ppm.onchain,
        MaxOnchainFee::Fixed { amount: 25_000 }
    ));
    assert_eq!(flat_without_ppm.proportional_ppm, None);
    assert_eq!(flat_without_ppm.fixed_sats, None);

    let with_fixed =
        stored_max_claim_fee("{ onchain: { type: 'rate', satPerVbyte: 1 }, fixedSats: 500 }")
            .unwrap();
    assert!(matches!(
        with_fixed.onchain,
        MaxOnchainFee::Rate { sat_per_vbyte: 1 }
    ));
    assert_eq!(with_fixed.fixed_sats, Some(500));
    assert_eq!(with_fixed.proportional_ppm, None);

    assert!(stored_max_claim_fee("null").is_none());
    assert!(stored_max_claim_fee("undefined").is_none());
}

// Every source file in the crate, so a buffered type is caught wherever it is
// declared.
const SOURCES: &[&str] = include!(concat!(env!("OUT_DIR"), "/wasm_sources.rs"));

// Serde buffers a flattened field, an untagged enum and an enum tagged by hand
// rather than by the models macro. A buffered value can't be read through
// serde-wasm-bindgen directly, which a u128 and a macro-tagged enum need, so
// neither may sit anywhere below one.
#[wasm_bindgen_test]
fn buffered_models_hold_no_u128_or_tagged_enum() {
    let mut mirrored = Mirrored::default();
    for source in SOURCES {
        mirrored.visit_file(&syn::parse_file(source).unwrap());
    }
    let Mirrored {
        fields,
        tagged,
        mut pending,
    } = mirrored;
    assert!(!tagged.is_empty(), "found no macro-tagged enum to check");

    let mut seen = HashSet::new();
    let mut unreadable = Vec::new();
    while let Some((name, start)) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if tagged.contains(&name) {
            unreadable.push(format!("{name} (tagged enum, below {start})"));
        }
        // A flattened field names a type, not a model, so it can be missing.
        let Some(type_fields) = fields.get(&name) else {
            continue;
        };
        for field in type_fields {
            let mut idents = Idents::default();
            idents.visit_type(&field.ty);
            if idents.0.iter().any(|i| i == "u128") {
                let field_name = field_name(field);
                unreadable.push(format!("{name}.{field_name} (u128, below {start})"));
            }
            let reached = idents.0.into_iter().filter(|i| fields.contains_key(i));
            pending.extend(reached.map(|i| (i, start.clone())));
        }
    }
    assert!(
        unreadable.is_empty(),
        "these can't be read back from JS below a flattened field, an untagged \
         enum or a hand-tagged enum: mirror the enum with `extern_wasm_bindgen` \
         and drop the flatten. {unreadable:?}"
    );
}

// Fields by type name, the enums the models macro tags, and where the walk
// starts: buffered enums and anything flattened. Visiting rather than reading
// `file.items` also reaches types declared inside a module. Types sharing a
// name across files share an entry, which can only widen the walk.
#[derive(Default)]
struct Mirrored {
    fields: HashMap<String, Vec<syn::Field>>,
    tagged: HashSet<String>,
    pending: Vec<(String, String)>,
}

impl Mirrored {
    fn record(&mut self, name: String, fields: Vec<syn::Field>) {
        for field in &fields {
            if serde_attr_has(&field.attrs, "flatten") {
                let mut idents = Idents::default();
                idents.visit_type(&field.ty);
                let start = format!("flattened {name}.{}", field_name(field));
                self.pending
                    .extend(idents.0.into_iter().map(|i| (i, start.clone())));
            }
        }
        self.fields.entry(name).or_default().extend(fields);
    }
}

impl Visit<'_> for Mirrored {
    fn visit_item_struct(&mut self, item: &syn::ItemStruct) {
        let fields = item.fields.iter().cloned().collect();
        self.record(item.ident.to_string(), fields);
    }

    fn visit_item_enum(&mut self, item: &syn::ItemEnum) {
        let name = item.ident.to_string();
        let has_data = item.variants.iter().any(|v| !v.fields.is_empty());
        let mirrored = item.attrs.iter().any(|attr| {
            attr.path()
                .segments
                .last()
                .is_some_and(|s| s.ident == "extern_wasm_bindgen")
        });
        if mirrored && has_data {
            self.tagged.insert(name.clone());
        }
        if serde_attr_has(&item.attrs, "tag") || serde_attr_has(&item.attrs, "untagged") {
            self.pending
                .push((name.clone(), format!("buffered enum {name}")));
        }
        let variant_fields = item.variants.iter().flat_map(|v| v.fields.iter().cloned());
        self.record(name, variant_fields.collect());
    }
}

fn field_name(field: &syn::Field) -> String {
    field
        .ident
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default()
}

// Whether a `#[serde(...)]` attribute names `key`, as `key` or `key = ...`.
fn serde_attr_has(attrs: &[syn::Attribute], key: &str) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
        .any(|attr| {
            let mut found = false;
            let _ = attr.parse_nested_meta(|meta| {
                found |= meta.path.is_ident(key);
                if meta.input.peek(syn::Token![=]) {
                    meta.value()?.parse::<syn::Expr>()?;
                } else if meta.input.peek(syn::token::Paren) {
                    meta.parse_nested_meta(|_| Ok(()))?;
                }
                Ok(())
            });
            found
        })
}

#[derive(Default)]
struct Idents(Vec<String>);

impl Visit<'_> for Idents {
    fn visit_ident(&mut self, ident: &syn::Ident) {
        self.0.push(ident.to_string());
    }
}
