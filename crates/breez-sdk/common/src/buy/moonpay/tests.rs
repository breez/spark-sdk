use macros::async_test_all;
use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
};

use crate::{
    buy::moonpay::{
        CURRENCY_BTC, CURRENCY_USDC_SOLANA, create_moonpay_sell_url, create_moonpay_url,
        format_decimal_amount, lookup_ip, moonpay_config,
    },
    test_utils::mock_rest_client::{MockResponse, MockRestClient},
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[async_test_all]
async fn test_sign_moonpay_url() -> Result<(), Box<dyn std::error::Error>> {
    let wallet_address = "a wallet address".to_string();
    let quote_amount = "a quote amount".to_string();
    let config = moonpay_config();

    let url = create_moonpay_url(CURRENCY_BTC, &wallet_address, Some(&quote_amount), None)?;

    let query_pairs = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
    assert_eq!(url.host_str(), Some("buy.moonpay.io"));
    assert_eq!(url.path(), "/");
    assert_eq!(query_pairs.get("apiKey"), Some(&config.api_key));
    assert_eq!(
        query_pairs.get("currencyCode").map(String::as_str),
        Some(CURRENCY_BTC)
    );
    assert_eq!(query_pairs.get("colorCode"), Some(&config.color_code));
    assert_eq!(query_pairs.get("theme"), Some(&config.theme));
    assert_eq!(query_pairs.get("redirectURL"), Some(&config.redirect_url));
    assert!(!query_pairs.contains_key("lockAmount"));
    assert_eq!(query_pairs.get("walletAddress"), Some(&wallet_address));
    assert_eq!(query_pairs.get("quoteCurrencyAmount"), Some(&quote_amount),);
    Ok(())
}

#[async_test_all]
async fn test_sign_moonpay_url_with_redirect() -> Result<(), Box<dyn std::error::Error>> {
    let wallet_address = "a wallet address".to_string();
    let quote_amount = "a quote amount".to_string();
    let redirect_url = "https://test.moonpay.url/receipt".to_string();
    let config = moonpay_config();

    let url = create_moonpay_url(
        CURRENCY_BTC,
        &wallet_address,
        Some(&quote_amount),
        Some(&redirect_url),
    )?;

    let query_pairs = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
    assert_eq!(url.host_str(), Some("buy.moonpay.io"));
    assert_eq!(url.path(), "/");
    assert_eq!(query_pairs.get("apiKey"), Some(&config.api_key));
    assert_eq!(
        query_pairs.get("currencyCode").map(String::as_str),
        Some(CURRENCY_BTC)
    );
    assert_eq!(query_pairs.get("colorCode"), Some(&config.color_code));
    assert_eq!(query_pairs.get("theme"), Some(&config.theme));
    assert_eq!(query_pairs.get("redirectURL"), Some(&redirect_url));
    assert!(!query_pairs.contains_key("lockAmount"));
    assert_eq!(query_pairs.get("walletAddress"), Some(&wallet_address));
    assert_eq!(query_pairs.get("quoteCurrencyAmount"), Some(&quote_amount),);
    Ok(())
}

#[async_test_all]
async fn test_sign_moonpay_url_usdc_solana() -> Result<(), Box<dyn std::error::Error>> {
    let wallet_address = "a solana address".to_string();
    let quote_amount = "12.34".to_string();

    let url = create_moonpay_url(
        CURRENCY_USDC_SOLANA,
        &wallet_address,
        Some(&quote_amount),
        None,
    )?;

    let query_pairs = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
    assert_eq!(
        query_pairs.get("currencyCode").map(String::as_str),
        Some(CURRENCY_USDC_SOLANA)
    );
    assert_eq!(query_pairs.get("walletAddress"), Some(&wallet_address));
    assert_eq!(query_pairs.get("quoteCurrencyAmount"), Some(&quote_amount));
    Ok(())
}

#[async_test_all]
async fn test_moonpay_sell_url() -> Result<(), Box<dyn std::error::Error>> {
    let refund_address = "a solana address".to_string();
    let redirect_url = "https://example.com/sold".to_string();
    let config = moonpay_config();

    let url = create_moonpay_sell_url(
        CURRENCY_USDC_SOLANA,
        Some("12.34"),
        Some(&refund_address),
        Some("eur"),
        &redirect_url,
    )?;

    let query_pairs = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
    assert_eq!(url.host_str(), Some("sell.moonpay.com"));
    assert_eq!(query_pairs.get("apiKey"), Some(&config.api_key));
    assert_eq!(
        query_pairs.get("baseCurrencyCode").map(String::as_str),
        Some(CURRENCY_USDC_SOLANA)
    );
    assert_eq!(
        query_pairs.get("baseCurrencyAmount").map(String::as_str),
        Some("12.34")
    );
    assert_eq!(
        query_pairs.get("refundWalletAddress"),
        Some(&refund_address)
    );
    assert_eq!(
        query_pairs.get("quoteCurrencyCode").map(String::as_str),
        Some("eur")
    );
    assert_eq!(query_pairs.get("redirectURL"), Some(&redirect_url));
    assert!(!query_pairs.contains_key("walletAddress"));

    // MoonPay asks the user for what is left out.
    let url = create_moonpay_sell_url("usdc_base", None, None, None, &redirect_url)?;
    let query_pairs = url.query_pairs().into_owned().collect::<HashMap<_, _>>();
    assert_eq!(
        query_pairs.get("baseCurrencyCode").map(String::as_str),
        Some("usdc_base")
    );
    for key in [
        "baseCurrencyAmount",
        "refundWalletAddress",
        "quoteCurrencyCode",
    ] {
        assert!(!query_pairs.contains_key(key), "{key} is set");
    }
    Ok(())
}

/// The server signs only for the exact widget origins it allows.
#[async_test_all]
async fn test_moonpay_signed_origins() -> Result<(), Box<dyn std::error::Error>> {
    let buy = create_moonpay_url(CURRENCY_BTC, "address", None, None)?;
    let sell = create_moonpay_sell_url(CURRENCY_USDC_SOLANA, None, None, None, "https://x")?;
    assert_eq!(buy.origin().ascii_serialization(), "https://buy.moonpay.io");
    assert_eq!(
        sell.origin().ascii_serialization(),
        "https://sell.moonpay.com"
    );
    Ok(())
}

async fn lookup_with<T: std::str::FromStr>(response: Option<MockResponse>) -> Option<T> {
    let client = MockRestClient::new();
    if let Some(response) = response {
        client.add_response(response);
    }
    lookup_ip(&client, "https://ip.lookup").await
}

#[async_test_all]
async fn test_lookup_ip() {
    assert_eq!(
        lookup_with::<Ipv4Addr>(Some(MockResponse::new(200, "203.0.113.7\n".to_string()))).await,
        Some(Ipv4Addr::new(203, 0, 113, 7))
    );
    assert_eq!(
        lookup_with::<Ipv6Addr>(Some(MockResponse::new(200, "2001:db8::1".to_string()))).await,
        Some("2001:db8::1".parse().unwrap())
    );
}

#[async_test_all]
async fn test_lookup_ip_unavailable() {
    assert_eq!(lookup_with::<Ipv4Addr>(None).await, None);
    assert_eq!(
        lookup_with::<Ipv4Addr>(Some(MockResponse::new(503, "203.0.113.7".to_string()))).await,
        None
    );
    assert_eq!(
        lookup_with::<Ipv4Addr>(Some(MockResponse::new(200, "<html></html>".to_string()))).await,
        None
    );
    assert_eq!(
        lookup_with::<Ipv4Addr>(Some(MockResponse::new(200, "2001:db8::1".to_string()))).await,
        None
    );
    assert_eq!(
        lookup_with::<Ipv6Addr>(Some(MockResponse::new(200, "203.0.113.7".to_string()))).await,
        None
    );
}

#[async_test_all]
async fn test_format_decimal_amount() {
    assert_eq!(format_decimal_amount(12_340_000, 6, 2), "12.34");
    assert_eq!(format_decimal_amount(5_000_000, 6, 2), "5.00");
    assert_eq!(format_decimal_amount(12_345_678, 6, 2), "12.34");
    assert_eq!(format_decimal_amount(7, 6, 2), "0.00");
    assert_eq!(format_decimal_amount(1_234, 2, 2), "12.34");
    assert_eq!(format_decimal_amount(5, 0, 2), "5.00");
    assert_eq!(format_decimal_amount(1_299, 2, 0), "12");
}
