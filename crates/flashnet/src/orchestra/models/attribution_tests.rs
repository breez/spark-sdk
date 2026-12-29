use super::*;

fn estimate(affiliate_ids: Vec<String>) -> EstimateRequest {
    EstimateRequest {
        source_chain: "spark".to_string(),
        source_asset: "USDB".to_string(),
        destination_chain: "base".to_string(),
        destination_asset: "USDC".to_string(),
        amount: "1000000".to_string(),
        amount_mode: None,
        affiliate_ids,
        affiliate_error_mode: Some(AffiliateErrorMode::Specific),
    }
}

#[test]
fn estimate_query_joins_affiliate_ids_with_a_comma() {
    let query = serde_urlencoded::to_string(estimate(vec![
        "breez_sdk".to_string(),
        "breez_ff".to_string(),
    ]))
    .expect("serializes");
    assert_eq!(
        query,
        "sourceChain=spark&sourceAsset=USDB&destinationChain=base\
         &destinationAsset=USDC&amount=1000000&affiliateIds=breez_sdk%2Cbreez_ff\
         &affiliateErrorMode=specific"
    );
}

#[test]
fn estimate_query_omits_empty_affiliate_ids() {
    let query = serde_urlencoded::to_string(estimate(Vec::new())).expect("serializes");
    assert!(!query.contains("affiliateIds"), "{query}");
}

#[test]
fn an_unset_affiliate_error_mode_is_left_out() {
    let query = serde_urlencoded::to_string(EstimateRequest {
        affiliate_error_mode: None,
        ..estimate(vec!["breez_sdk".to_string()])
    })
    .expect("serializes");
    assert!(!query.contains("affiliateErrorMode"), "{query}");

    let body = serde_json::to_value(QuoteRequest {
        affiliate_error_mode: None,
        ..quote(vec!["breez_sdk".to_string()], None)
    })
    .expect("serializes");
    assert!(body.get("affiliateErrorMode").is_none(), "{body}");
}

fn quote(affiliate_ids: Vec<String>, tag: Option<&str>) -> QuoteRequest {
    QuoteRequest {
        source_chain: "spark".to_string(),
        source_asset: "USDB".to_string(),
        destination_chain: "base".to_string(),
        destination_asset: "USDC".to_string(),
        amount: "1000000".to_string(),
        recipient_address: "0xabc".to_string(),
        amount_mode: None,
        refund_address: None,
        slippage_bps: None,
        zeroconf_enabled: None,
        app_fees: Vec::new(),
        affiliate_ids,
        affiliate_error_mode: Some(AffiliateErrorMode::Specific),
        tag: tag.map(str::to_string),
    }
}

#[test]
fn quote_body_carries_affiliate_ids_as_a_list() {
    let request = quote(vec!["breez_sdk".to_string(), "breez_ff".to_string()], None);
    let body = serde_json::to_value(&request).expect("serializes");
    assert_eq!(
        body["affiliateIds"],
        serde_json::json!(["breez_sdk", "breez_ff"])
    );
    assert_eq!(body["affiliateErrorMode"], "specific");
    assert!(body.get("affiliateId").is_none());
}

#[test]
fn quote_body_carries_the_tag() {
    let body = serde_json::to_value(quote(Vec::new(), Some("ff"))).expect("serializes");
    assert_eq!(body["tag"], "ff");
}

#[test]
fn quote_body_omits_an_unset_tag() {
    let body = serde_json::to_value(quote(Vec::new(), None)).expect("serializes");
    assert!(body.get("tag").is_none(), "{body}");
}
