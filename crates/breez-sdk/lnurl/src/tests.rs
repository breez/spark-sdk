/// Serves `body` once and returns what `fetch_crl` makes of it.
async fn crl_from_body(
    status: axum::http::StatusCode,
    body: String,
) -> Result<std::collections::HashSet<String>, anyhow::Error> {
    use axum::{Router, routing::get};
    let app = Router::new().route(
        "/crl",
        get(move || {
            let body = body.clone();
            async move { (status, body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    super::fetch_crl(&format!("http://{addr}/crl")).await
}

#[tokio::test]
async fn crl_parses_a_comma_separated_list() {
    let crl = crl_from_body(axum::http::StatusCode::OK, " a , b ,, c ".to_string())
        .await
        .expect("a 200 should parse");
    assert_eq!(crl.len(), 3);
    assert!(crl.contains("a") && crl.contains("b") && crl.contains("c"));
}

#[tokio::test]
async fn crl_rejects_an_error_page_instead_of_parsing_it() {
    let err = crl_from_body(
        axum::http::StatusCode::NOT_FOUND,
        "<html>nope</html>".to_string(),
    )
    .await
    .expect_err("a 404 body must not become revocation entries");
    assert!(format!("{err:?}").contains("error status"));
}

#[tokio::test]
async fn crl_refuses_an_oversized_body() {
    // The list is fetched from an operator-supplied URL, so it is bounded
    // rather than trusted to be small.
    let huge = "a,".repeat(platform_utils::MAX_RESPONSE_BYTES);
    let err = crl_from_body(axum::http::StatusCode::OK, huge)
        .await
        .expect_err("an oversized list should be refused");
    assert!(
        format!("{err:?}").contains("byte limit"),
        "expected the body-limit error, got {err:?}"
    );
}
use super::{
    Args, explicit_cli_overrides, parse_auth_seed, resolve_default_api_key, resolve_dev_partner_jwt,
};
use clap::{CommandFactory, FromArgMatches};
use figment::{Figment, providers::Serialized};

/// A wallet registers an address on an allowed domain and a payer resolves
/// it there. Neither works on a domain that is not allowed.
#[tokio::test]
async fn the_router_serves_addresses_on_allowed_domains_only() {
    use crate::test_support::{TestServer, sign, test_db, test_state, transfer_key};
    use axum::http::{Method, StatusCode};
    use lnurl_models::{RegisterLnurlPayRequest, RegisterLnurlPayResponse, signed_message};

    let db = test_db().await;
    let state = test_state(db).await;
    state.domains.write().await.insert(
        "allowed.example".to_string(),
        crate::domains::DomainSettings::default(),
    );
    let server = TestServer::start(super::router(state)).await;

    let (secret, pubkey) = transfer_key(1);
    let register = |domain: &'static str| {
        let timestamp = crate::time::now_u64();
        let message = signed_message::register(domain, "alice", Some("Tips"), timestamp);
        server
            .request(Method::POST, domain, &format!("/lnurlpay/{pubkey}"))
            .json(&RegisterLnurlPayRequest {
                username: "alice".to_string(),
                signature: hex::encode(sign(&secret, &message).serialize_der()),
                timestamp,
                description: Some("Tips".to_string()),
            })
            .send()
    };

    let refused = register("other.example").await.unwrap();
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);

    let registered: RegisterLnurlPayResponse = register("allowed.example")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(registered.lightning_address, "alice@allowed.example");

    let pay = |domain: &'static str| {
        server
            .request(Method::GET, domain, "/.well-known/lnurlp/alice")
            .send()
    };
    let refused = pay("other.example").await.unwrap();
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    let payable: serde_json::Value = pay("allowed.example")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        payable["callback"],
        "https://allowed.example/lnurlp/alice/invoice"
    );
}

#[test]
fn explicit_cli_overrides_excludes_defaults() {
    let matches = Args::command()
        .try_get_matches_from(["lnurl", "--scheme", "http"])
        .expect("args parse");
    let args = Args::from_arg_matches(&matches).expect("from matches");
    let overrides = explicit_cli_overrides(&args, &matches);
    let obj = overrides.as_object().expect("object");

    // The flag the user typed is present.
    assert_eq!(obj.get("scheme").and_then(|v| v.as_str()), Some("http"));
    // Flags left at their clap default must not appear (else they would
    // clobber env/TOML values).
    assert!(!obj.contains_key("min_sendable"));
    assert!(!obj.contains_key("network"));
}

/// Only a build with the `insecure` feature has the setting.
#[test]
fn insecure_setting_needs_the_insecure_feature() {
    let parsed = Args::command().try_get_matches_from(["lnurl", "--allow-insecure-webhook-urls"]);
    assert_eq!(parsed.is_ok(), cfg!(feature = "insecure"));
}

#[test]
fn cli_wins_over_lower_layer_but_default_does_not() {
    // Mirrors main()'s layering. A second `Serialized` layer stands in for
    // the TOML/env sources: precedence is decided purely by merge order, so
    // this faithfully exercises "explicit CLI beats a lower layer" and
    // "a non-passed flag lets the lower layer beat the clap default".
    let matches = Args::command()
        .try_get_matches_from(["lnurl", "--scheme", "http"])
        .expect("args parse");
    let args = Args::from_arg_matches(&matches).expect("from matches");
    let lower_layer = serde_json::json!({ "scheme": "https", "min_sendable": 5000u64 });

    let resolved: Args = Figment::new()
        .merge(Serialized::defaults(&args))
        .merge(Serialized::defaults(lower_layer))
        .merge(Serialized::defaults(explicit_cli_overrides(
            &args, &matches,
        )))
        .extract()
        .expect("extract");

    assert_eq!(
        resolved.scheme, "http",
        "CLI-passed flag must win over lower layer"
    );
    assert_eq!(
        resolved.min_sendable, 5000,
        "un-passed flag must take the lower-layer value, not the clap default"
    );
}

#[test]
fn auth_seed_valid_hex_is_parsed() {
    let hex = "11".repeat(32);
    let seed = parse_auth_seed(Some(&hex)).expect("valid 32-byte hex must parse");
    assert_eq!(seed, [0x11u8; 32]);
}

#[test]
fn auth_seed_unset_generates_random() {
    // Unset is a deliberate ephemeral-identity case, not an error.
    assert!(parse_auth_seed(None).is_ok());
}

#[test]
fn auth_seed_invalid_hex_is_fatal() {
    assert!(parse_auth_seed(Some("nothex")).is_err());
}

#[test]
fn auth_seed_wrong_length_is_fatal() {
    // 31 bytes, valid hex but wrong length.
    assert!(parse_auth_seed(Some(&"22".repeat(31))).is_err());
}

#[test]
fn default_api_key_required_on_mainnet() {
    // Present and trimmed on mainnet.
    assert_eq!(
        resolve_default_api_key(Some("  key  "), true).unwrap(),
        Some("key".to_string())
    );
    // Missing or blank is a startup error on mainnet.
    assert!(resolve_default_api_key(None, true).is_err());
    assert!(resolve_default_api_key(Some(""), true).is_err());
    assert!(resolve_default_api_key(Some("   "), true).is_err());
}

#[test]
fn dev_partner_jwt_is_refused_on_mainnet() {
    assert!(resolve_dev_partner_jwt(Some("jwt"), true).is_err());
    assert_eq!(resolve_dev_partner_jwt(None, true).unwrap(), None);
    assert_eq!(resolve_dev_partner_jwt(Some("  "), true).unwrap(), None);
    assert_eq!(
        resolve_dev_partner_jwt(Some(" jwt "), false).unwrap(),
        Some("jwt".to_string())
    );
}

#[test]
fn default_api_key_ignored_off_mainnet() {
    // No JWT endpoint off mainnet, so no key is required and any key is dropped.
    assert_eq!(resolve_default_api_key(None, false).unwrap(), None);
    assert_eq!(resolve_default_api_key(Some("key"), false).unwrap(), None);
}
