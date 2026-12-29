use super::*;

pub(super) fn sample_data() -> OrchestraSwapData {
    OrchestraSwapData {
        quote_id: "q_abc".to_string(),
        order_id: None,
        read_token: None,
        quote_read_token: None,
        recipient_address: "sp1...".to_string(),
        spark_invoice: Some("spark1inv...".to_string()),
        paid: false,
        source_chain: "base".to_string(),
        source_asset: "USDC".to_string(),
        source_chain_id: Some("8453".to_string()),
        source_contract_address: Some("0xUSDC".to_string()),
        source_decimals: 6,
        destination_chain: "spark".to_string(),
        destination_asset: "BTC".to_string(),
        destination_decimals: 8,
        token_identifier: None,
        amount_in: "100000000".to_string(),
        expected_amount_out: "100000".to_string(),
        fee_amount: Some("500".to_string()),
        fee_asset: Some("USDC".to_string()),
        fee_asset_decimals: Some(6),
        expires_at: 1_700_000_120,
        failure: None,
    }
}

pub(super) fn sample_data_usdb_destination() -> OrchestraSwapData {
    OrchestraSwapData {
        quote_id: "q_usdb".to_string(),
        order_id: Some("o_usdb".to_string()),
        read_token: Some("rt_usdb".to_string()),
        quote_read_token: None,
        recipient_address: "sp1...".to_string(),
        spark_invoice: None,
        paid: false,
        source_chain: "arbitrum".to_string(),
        source_asset: "USDC".to_string(),
        source_chain_id: Some("42161".to_string()),
        source_contract_address: Some("0xUSDC".to_string()),
        source_decimals: 6,
        destination_chain: "spark".to_string(),
        destination_asset: "USDB".to_string(),
        destination_decimals: 6,
        token_identifier: Some(
            "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87".to_string(),
        ),
        amount_in: "1050000".to_string(),
        expected_amount_out: "1000000".to_string(),
        fee_amount: Some("20000".to_string()),
        fee_asset: None,
        fee_asset_decimals: None,
        expires_at: 1_700_000_120,
        failure: None,
    }
}

/// JSON round-trip preserves every field. Important because the row's
/// `data` is serialised at `prepare_receive` time and the poller
/// deserialises it untouched on every tick.
#[test]
fn data_roundtrip_preserves_all_fields() {
    let data = sample_data();
    let json = serde_json::to_string(&data).unwrap();
    let decoded: OrchestraSwapData = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, data);
}

/// Same round-trip guarantee for token-destination rows: `token_identifier`
/// is `Some`, decimals match at 6, `order_id`/`read_token` populated.
#[test]
fn data_roundtrip_preserves_token_destination_fields() {
    let data = sample_data_usdb_destination();
    let json = serde_json::to_string(&data).unwrap();
    let decoded: OrchestraSwapData = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, data);
}

/// Rows written before the fee asset was stored still decode, with it
/// unset.
#[test]
fn data_written_without_the_fee_asset_decodes() {
    let mut json: serde_json::Value = serde_json::to_value(sample_data()).unwrap();
    let obj = json.as_object_mut().unwrap();
    obj.remove("feeAsset");
    obj.remove("feeAssetDecimals");
    let decoded: OrchestraSwapData = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.fee_asset, None);
    assert_eq!(decoded.fee_asset_decimals, None);
}

/// Rows written before quote tokens were stored decode without one.
#[test]
fn data_written_without_a_quote_read_token_decodes() {
    let mut data = sample_data();
    data.quote_read_token = Some("qrt_abc".to_string());
    let json = serde_json::to_string(&data).unwrap();
    assert_eq!(
        serde_json::from_str::<OrchestraSwapData>(&json).unwrap(),
        data
    );

    let mut json: serde_json::Value = serde_json::to_value(&data).unwrap();
    json.as_object_mut().unwrap().remove("quoteReadToken");
    let decoded: OrchestraSwapData = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.quote_read_token, None);
}

pub(super) fn sample_failure() -> ReceiveFailure {
    ReceiveFailure {
        status: ConversionStatus::Refunded,
        deposit_amount: Some("98".to_string()),
        deposit_tx_hash: Some("0xdeposit".to_string()),
        refund_tx_hash: Some("0xrefund".to_string()),
        created_at: 1_700_000_000,
        token_metadata: Some(PaymentTokenMetadata {
            identifier: "btkn1usdb".to_string(),
            issuer_public_key: "02issuer".to_string(),
            name: "USDB".to_string(),
            ticker: "USDB".to_string(),
            decimals: 6,
            max_supply: u128::MAX,
            is_freezable: false,
        }),
    }
}

/// A closed row's failure, token metadata included, survives the trip
/// through the row's JSON.
#[test]
fn data_roundtrip_preserves_the_failure() {
    let data = OrchestraSwapData {
        failure: Some(sample_failure()),
        ..sample_data_usdb_destination()
    };
    let json = serde_json::to_string(&data).unwrap();
    let decoded: OrchestraSwapData = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, data);
}

/// Rows written before failures were recorded decode without one.
#[test]
fn data_written_without_a_failure_decodes() {
    let mut json: serde_json::Value = serde_json::to_value(sample_data()).unwrap();
    json.as_object_mut().unwrap().remove("failure");
    let decoded: OrchestraSwapData = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.failure, None);
}

/// Forward compatibility: future fields added by the server must not
/// break deserialization of older row schemas.
#[test]
fn data_accepts_extra_unknown_fields() {
    let mut json: serde_json::Value = serde_json::to_value(sample_data()).unwrap();
    json["someFutureField"] = serde_json::json!("ignored");
    let decoded: OrchestraSwapData = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.quote_id, "q_abc");
}
