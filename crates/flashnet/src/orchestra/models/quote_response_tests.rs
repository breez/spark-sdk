use super::*;

/// `/v1/orchestration/quote` for $50 spark/USDB to bsc/USDC, trimmed of
/// display fields. `roundingFeeAmount` arrives in the destination's 18
/// decimals rather than `feeAsset` units.
const BSC_QUOTE: &str = r#"{
        "amountIn":"50000000","appFeeAmount":"49950","appFeePlatformCutAmount":"9990",
        "appFees":[{"affiliateId":"breez_sdk","amount":"49950","feeBps":10,
            "platformCutAmount":"9990","recipient":"spark1pgss","recipientAmount":"39960"}],
        "depositAddress":"spark1pgssy4sp","estimatedOut":"49850000000000000000",
        "expiresAt":"2026-09-23T07:08:28.560Z","feeAmount":"50000","feeAmountUsd":"0.05",
        "feeAsset":"USDC",
        "feeAssetDetails":{"asset":"USDC","chain":"solana",
            "chainId":"solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp",
            "contractAddress":"EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v","decimals":6},
        "feeBps":10,"quoteId":"q_01a0cd16","roundingFeeAmount":"5119000000000000",
        "route":["USDB","USDC"],"totalFeeAmount":"5119000000099950",
        "totalFeeAmountUsd":"5119000000.09995"
    }"#;

#[test]
fn deserializes_fee_asset_details_and_rounding() {
    let quote: QuoteResponse = serde_json::from_str(BSC_QUOTE).expect("live shape parses");
    let details = quote.fee_asset_details.expect("feeAssetDetails present");
    assert_eq!(details.chain.as_deref(), Some("solana"));
    assert_eq!(details.decimals, 6);
    assert_eq!(
        quote.rounding_fee_amount.as_deref(),
        Some("5119000000000000")
    );
}

#[test]
fn fee_asset_details_and_rounding_are_optional() {
    let mut json: serde_json::Value = serde_json::from_str(BSC_QUOTE).unwrap();
    let obj = json.as_object_mut().unwrap();
    obj.remove("feeAssetDetails");
    obj.remove("roundingFeeAmount");
    let quote: QuoteResponse = serde_json::from_value(json).expect("parses without them");
    assert!(quote.fee_asset_details.is_none());
    assert!(quote.rounding_fee_amount.is_none());
    assert!(quote.read_token.is_none());
}

#[test]
fn read_token_parses_and_stays_out_of_debug() {
    let mut json: serde_json::Value = serde_json::from_str(BSC_QUOTE).unwrap();
    json["readToken"] = serde_json::Value::from("eyJ2IjoxLCJwIjoicGFy");
    let quote: QuoteResponse = serde_json::from_value(json).expect("parses with it");
    assert_eq!(
        quote.read_token,
        Some(ReadToken("eyJ2IjoxLCJwIjoicGFy".to_string()))
    );
    let rendered = format!("{quote:?}");
    assert!(!rendered.contains("eyJ2"), "token leaked: {rendered}");
}
