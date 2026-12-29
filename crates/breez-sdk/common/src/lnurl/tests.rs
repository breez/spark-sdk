use rand;
use rand::distributions::{Alphanumeric, DistString};

use super::{encode_lnurl_to_bech32, normalize_lnurl_scheme, parse_endpoint_error};

pub fn rand_string(len: usize) -> String {
    Alphanumeric.sample_string(&mut rand::thread_rng(), len)
}

#[test]
fn test_parse_endpoint_error() {
    let reason = |body: &str| parse_endpoint_error(body).map(|e| e.reason);

    assert_eq!(
        reason(r#"{"status":"ERROR","reason":"boom"}"#).as_deref(),
        Some("boom")
    );
    assert_eq!(
        reason(r#"{"error":true,"message":"Recipient wallet error."}"#).as_deref(),
        Some("Recipient wallet error.")
    );
    assert_eq!(reason(r#"{"error":false,"message":"hi"}"#), None);
    assert_eq!(reason(r#"{"pr":"lnbc1","routes":[]}"#), None);
    assert_eq!(reason(r#"{"status":"OK"}"#), None);
    assert_eq!(reason("<!doctype html>"), None);
}

#[test]
fn test_normalize_lnurl_scheme_lnurlp() {
    assert_eq!(
        normalize_lnurl_scheme("lnurlp://domain.com/lnurlp/user"),
        "https://domain.com/lnurlp/user"
    );
}

#[test]
fn test_normalize_lnurl_scheme_lnurlw() {
    assert_eq!(
        normalize_lnurl_scheme("lnurlw://domain.com/lnurl-withdraw?k1=abc"),
        "https://domain.com/lnurl-withdraw?k1=abc"
    );
}

#[test]
fn test_normalize_lnurl_scheme_keyauth() {
    assert_eq!(
        normalize_lnurl_scheme("keyauth://domain.com/lnurl-login?tag=login&k1=abc"),
        "https://domain.com/lnurl-login?tag=login&k1=abc"
    );
}

#[test]
fn test_normalize_lnurl_scheme_onion() {
    assert_eq!(
        normalize_lnurl_scheme("lnurlp://example.onion/lnurlp/user"),
        "http://example.onion/lnurlp/user"
    );
}

#[test]
fn test_normalize_lnurl_scheme_https_passthrough() {
    assert_eq!(
        normalize_lnurl_scheme("https://domain.com/lnurlp/user"),
        "https://domain.com/lnurlp/user"
    );
}

#[test]
fn test_encode_lnurl_to_bech32_normalizes_lnurlp() {
    let from_lnurlp = encode_lnurl_to_bech32("lnurlp://domain.com/path").unwrap();
    let from_https = encode_lnurl_to_bech32("https://domain.com/path").unwrap();
    assert_eq!(from_lnurlp, from_https);
}

#[test]
fn test_encode_lnurl_to_bech32_onion_uses_http() {
    let from_lnurlp = encode_lnurl_to_bech32("lnurlp://example.onion/path").unwrap();
    let from_http = encode_lnurl_to_bech32("http://example.onion/path").unwrap();
    assert_eq!(from_lnurlp, from_http);
}
