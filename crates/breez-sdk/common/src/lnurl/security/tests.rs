use super::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

use macros::test_all;

#[test_all]
fn trust_is_derived_from_the_endpoint_host() {
    for url in [
        "http://localhost/lnurlp/x",
        "http://localhost:8080/lnurlp/x",
        "http://127.0.0.1:8080/lnurlp/x",
        "http://[::1]/lnurlp/x",
        "http://dev.localhost/lnurlp/x",
    ] {
        assert_eq!(callback_trust(url), CallbackTrust::Loopback, "{url}");
    }
    assert_eq!(
        callback_trust("http://abcdef.onion/lnurlp/x"),
        CallbackTrust::Onion
    );
    for url in [
        "https://service.com/lnurlp/x",
        // Prefix tricks must not unlock loopback or onion trust
        "https://localhost.evil.com/lnurlp/x",
        "https://127.0.0.1.evil.com/lnurlp/x",
        "https://onion.evil.com/lnurlp/x",
        "",
        "not a url",
    ] {
        assert_eq!(callback_trust(url), CallbackTrust::Strict, "{url}");
    }
}

/// An onion endpoint is a remote party: its callbacks keep the strict
/// rules, except that a `.onion` callback may use http.
#[test_all]
fn onion_trust_keeps_public_host_rules() {
    for callback in [
        "http://abcdef.onion/cb",
        "https://abcdef.onion/cb",
        "https://service.com/cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Onion).is_ok(),
            "{callback}"
        );
    }
    for callback in [
        "http://service.com/cb",
        "http://127.0.0.1:8332/cb",
        "https://127.0.0.1:8332/cb",
        "https://192.168.1.1/cb",
        "https://169.254.169.254/latest/meta-data/",
        "http://localhost/cb",
        "https://user:pass@abcdef.onion/cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Onion).is_err(),
            "{callback}"
        );
    }
}

#[test_all]
fn strict_rejects_non_https_and_credentials() {
    for callback in [
        "http://service.com/cb",
        "ftp://service.com/cb",
        "https://user@service.com/cb",
        "https://user:pass@service.com/cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Strict).is_err(),
            "{callback}"
        );
    }
}

#[test_all]
fn strict_rejects_reserved_literal_hosts() {
    for callback in [
        "https://127.0.0.1:8332/cb",
        "https://10.0.0.1/cb",
        "https://172.16.0.1/cb",
        "https://192.168.1.1/cb",
        "https://169.254.169.254/latest/meta-data/",
        "https://100.64.0.1/cb",
        "https://192.0.0.192/cb",
        "https://198.18.0.1/cb",
        "https://240.0.0.1/cb",
        "https://0.0.0.0/cb",
        "https://255.255.255.255/cb",
        // WHATWG integer and octal host forms normalize to 127.0.0.1
        "https://2130706433/cb",
        "https://0x7f000001/cb",
        "https://017700000001/cb",
        "https://[::1]/cb",
        "https://[::]/cb",
        "https://[::ffff:127.0.0.1]/cb",
        "https://[::ffff:10.0.0.1]/cb",
        "https://[::127.0.0.1]/cb",
        "https://[fd00::1]/cb",
        "https://[fe80::1]/cb",
        "https://[ff02::1]/cb",
        "https://[64:ff9b::7f00:1]/cb",
        "https://[2001:db8::1]/cb",
        "https://localhost/cb",
        "https://LOCALHOST/cb",
        "https://localhost./cb",
        "https://dev.localhost/cb",
        "https://printer.local/cb",
        "https://intranet/cb",
        "https://intranet./cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Strict).is_err(),
            "{callback}"
        );
    }
}

#[test_all]
fn strict_accepts_public_https() {
    for callback in [
        "https://service.com/cb?k=v",
        "https://sub.service.com:8443/cb",
        "https://93.184.216.34/cb",
        "https://[2607:f8b0::1]/cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Strict).is_ok(),
            "{callback}"
        );
    }
}

#[test_all]
fn loopback_trust_allows_dev_callbacks() {
    for callback in [
        "http://127.0.0.1:8080/cb",
        "http://localhost:8080/cb",
        "http://abcdef.onion/cb",
    ] {
        assert!(
            validate_callback_url(callback, CallbackTrust::Loopback).is_ok(),
            "{callback}"
        );
    }
}

#[test_all]
fn redirect_filter_applies_the_original_urls_trust() {
    let filter = lnurl_redirect_filter();
    let u = |s: &str| Url::parse(s).unwrap();

    // Strict original: https public hops only
    let public = u("https://service.com/cb");
    assert!(filter(&u("https://other.com/cb"), &public).is_ok());
    assert!(filter(&u("http://other.com/cb"), &public).is_err());
    assert!(filter(&u("https://127.0.0.1:8332/cb"), &public).is_err());
    assert!(filter(&u("https://192.168.1.1/cb"), &public).is_err());

    // Loopback original (dev): hops unrestricted
    let dev = u("http://127.0.0.1:8080/cb");
    assert!(filter(&u("http://127.0.0.1:8081/cb"), &dev).is_ok());

    // Onion original: onion hops may stay http, private targets refused
    let onion = u("http://abcdef.onion/cb");
    assert!(filter(&u("http://ghijkl.onion/cb"), &onion).is_ok());
    assert!(filter(&u("http://127.0.0.1:8332/cb"), &onion).is_err());
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[tokio::test]
async fn preflight_skips_onion_hosts() {
    let url = Url::parse("http://abcdef.onion/cb").unwrap();
    assert!(ensure_host_resolves_public(&url).await.is_ok());
}
