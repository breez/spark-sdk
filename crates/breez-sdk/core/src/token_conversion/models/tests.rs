use super::*;

#[test]
fn boltz_conversion_info_roundtrip() {
    let original = ConversionInfo::Boltz {
        swap_id: "boltz_swap_abc".to_string(),
        chain: "solana".to_string(),
        chain_id: None,
        asset: "USDT0".to_string(),
        recipient_address: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
        invoice: "lnbc1000n1pexample".to_string(),
        invoice_amount_sats: 150_000,
        asset_amount_in: Some(100_500_000),
        estimated_out: 99_000_000,
        delivered_amount: Some(98_750_000),
        bridge_ref: Some("0xdeadbeef".to_string()),
        status: ConversionStatus::Pending,
        fee_amount: Some(1_500_000),
        service_fee_amount: Some(2_500),
        service_fee_asset: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
        asset_contract: Some("0xdAC17F958D2ee523a2206206994597C13D831ec7".to_string()),
    };

    let json = serde_json::to_string(&original).unwrap();
    let decoded: ConversionInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, original);
    assert!(decoded.is_boltz());
    assert!(!decoded.is_orchestra());
    assert!(!decoded.is_amm());
    assert_eq!(decoded.status(), &ConversionStatus::Pending);
    assert_eq!(decoded.fee(), Some(1_500_000));

    // The `"type"` tag discriminator must match the rename attribute.
    assert!(json.contains(r#""type":"boltz""#));
    // u128 fields serialize as strings, not JSON numbers.
    assert!(json.contains(r#""estimated_out":"99000000""#));
}

/// Pre-rename rows persisted in the wild only carried a `fee` key (the
/// provider service fee), and lacked `asset_amount_in`, `fee_amount`,
/// `service_fee_amount`, `service_fee_asset`. Reading such a row must:
/// - route the legacy `fee` value into `service_fee_amount`,
/// - default every new field to `None`,
/// - succeed for both provider variants.
#[test]
fn boltz_legacy_fee_alias_deserializes_into_service_fee_amount() {
    let legacy = r#"{
            "type": "boltz",
            "swap_id": "swap_legacy",
            "invoice": "lnbc1000n1pold",
            "invoice_amount_sats": 100000,
            "max_slippage_bps": 100,
            "chain": "arbitrum",
            "asset": "USDT",
            "recipient_address": "0xrecipient",
            "estimated_out": "1450000",
            "status": "Pending",
            "fee": "1500",
            "asset_decimals": 6
        }"#;
    let decoded: ConversionInfo = serde_json::from_str(legacy).unwrap();
    let ConversionInfo::Boltz {
        asset_amount_in,
        fee_amount,
        service_fee_amount,
        service_fee_asset,
        ..
    } = &decoded
    else {
        panic!("expected Boltz variant, got: {decoded:?}");
    };
    assert_eq!(*asset_amount_in, None);
    assert_eq!(*fee_amount, None);
    assert_eq!(
        *service_fee_amount,
        Some(1500),
        "legacy `fee` key must map to `service_fee_amount`"
    );
    assert_eq!(*service_fee_asset, None);
}

#[test]
fn orchestra_legacy_fee_alias_deserializes_into_service_fee_amount() {
    let legacy = r#"{
            "type": "orchestra",
            "order_id": "ord_legacy",
            "quote_id": "q_legacy",
            "chain": "base",
            "asset": "USDC",
            "recipient_address": "0xrecipient",
            "estimated_out": "99500000",
            "status": "Completed",
            "fee": "500",
            "asset_decimals": 6
        }"#;
    let decoded: ConversionInfo = serde_json::from_str(legacy).unwrap();
    let ConversionInfo::Orchestra {
        asset_amount_in,
        fee_amount,
        service_fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        ..
    } = &decoded
    else {
        panic!("expected Orchestra variant, got: {decoded:?}");
    };
    assert_eq!(*asset_amount_in, None);
    assert_eq!(*fee_amount, None);
    assert_eq!(
        *service_fee_amount,
        Some(500),
        "legacy `fee` key must map to `service_fee_amount`"
    );
    assert_eq!(*service_fee_asset, None);
    assert_eq!(*service_fee_asset_decimals, None);
}

/// New writes must use the renamed `service_fee_amount` key (never the
/// legacy `fee`), and must emit the three new fields when populated.
#[test]
fn new_rows_use_renamed_keys_on_serialize() {
    let info = ConversionInfo::Boltz {
        swap_id: "s".to_string(),
        chain: "arbitrum".to_string(),
        chain_id: None,
        asset: "USDT".to_string(),
        recipient_address: "0xr".to_string(),
        invoice: "lnbc".to_string(),
        invoice_amount_sats: 100,
        asset_amount_in: Some(1_500_000),
        estimated_out: 1_450_000,
        delivered_amount: None,
        bridge_ref: None,
        status: ConversionStatus::Pending,
        fee_amount: Some(50_000),
        service_fee_amount: Some(1_500),
        service_fee_asset: Some("USD".to_string()),
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
        asset_contract: None,
    };
    let json = serde_json::to_string(&info).unwrap();
    assert!(
        json.contains(r#""service_fee_amount":"1500""#),
        "must serialize under the new key, got: {json}"
    );
    assert!(
        !json.contains(r#""fee":"#),
        "must not emit the legacy `fee` key, got: {json}"
    );
    assert!(json.contains(r#""asset_amount_in":"1500000""#));
    assert!(json.contains(r#""fee_amount":"50000""#));
    assert!(json.contains(r#""service_fee_asset":"USD""#));
}

/// Backward-compat round-trip: make sure a legacy row, once deserialized
/// and re-serialized, stays self-consistent (the upgrade path doesn't lose
/// the legacy value).
#[test]
fn legacy_row_roundtrip_after_upgrade() {
    let legacy = r#"{
            "type": "boltz",
            "swap_id": "swap_legacy",
            "invoice": "lnbc",
            "invoice_amount_sats": 100000,
            "max_slippage_bps": 100,
            "chain": "arbitrum",
            "asset": "USDT",
            "recipient_address": "0xr",
            "estimated_out": "1450000",
            "status": "Pending",
            "fee": "1500",
            "asset_decimals": 6
        }"#;
    let decoded: ConversionInfo = serde_json::from_str(legacy).unwrap();
    let re_encoded = serde_json::to_string(&decoded).unwrap();
    let re_decoded: ConversionInfo = serde_json::from_str(&re_encoded).unwrap();
    assert_eq!(
        decoded, re_decoded,
        "upgraded row must round-trip identically"
    );
}

#[test]
fn boltz_status_mut_updates_status_in_place() {
    let mut info = ConversionInfo::Boltz {
        swap_id: "s1".to_string(),
        chain: "arbitrum".to_string(),
        chain_id: Some("42161".to_string()),
        asset: "USDT".to_string(),
        recipient_address: "0xdest".to_string(),
        invoice: "lnbc".to_string(),
        invoice_amount_sats: 100,
        asset_amount_in: None,
        estimated_out: 1,
        delivered_amount: None,
        bridge_ref: None,
        status: ConversionStatus::Pending,
        fee_amount: None,
        service_fee_amount: None,
        service_fee_asset: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
        asset_contract: None,
    };
    *info.status_mut() = ConversionStatus::Completed;
    assert_eq!(info.status(), &ConversionStatus::Completed);
}
