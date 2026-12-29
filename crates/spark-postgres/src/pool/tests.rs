use super::*;

/// Generates a self-signed CA certificate in PEM format for testing.
fn generate_test_ca_pem(common_name: &str) -> String {
    let mut params = rcgen::CertificateParams::new(vec![]).expect("valid params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, common_name);
    let cert = params
        .self_signed(&rcgen::KeyPair::generate().expect("valid keypair"))
        .expect("valid cert");
    cert.pem()
}

#[test]
fn test_parse_valid_pem() {
    let test_ca_pem = generate_test_ca_pem("testca1");
    let result = parse_pem_to_root_store(&test_ca_pem);
    assert!(result.is_ok(), "Expected valid PEM to parse successfully");
    let store = result.unwrap();
    assert_eq!(store.len(), 1, "Expected exactly one certificate in store");
}

#[test]
fn test_parse_invalid_pem() {
    let invalid_pem = "not a valid pem certificate";
    let result = parse_pem_to_root_store(invalid_pem);
    assert!(result.is_err(), "Expected invalid PEM to fail parsing");
    let err = result.unwrap_err();
    assert!(
        matches!(err, PostgresError::Initialization(_)),
        "Expected Initialization error"
    );
}

#[test]
fn test_parse_empty_pem() {
    let empty_pem = "";
    let result = parse_pem_to_root_store(empty_pem);
    assert!(result.is_err(), "Expected empty PEM to fail");
    let err = result.unwrap_err();
    match err {
        PostgresError::Initialization(msg) => {
            assert!(
                msg.contains("No valid certificates"),
                "Expected 'No valid certificates' error message, got: {msg}"
            );
        }
        _ => panic!("Expected Initialization error"),
    }
}

#[test]
fn test_parse_multiple_certs() {
    let test_ca_pem_1 = generate_test_ca_pem("testca1");
    let test_ca_pem_2 = generate_test_ca_pem("testca2");
    let multiple_pem = format!("{test_ca_pem_1}\n{test_ca_pem_2}");
    let result = parse_pem_to_root_store(&multiple_pem);
    assert!(
        result.is_ok(),
        "Expected multiple PEM certs to parse successfully"
    );
    let store = result.unwrap();
    assert_eq!(store.len(), 2, "Expected two certificates in store");
}

#[test]
fn test_tls_config_with_webpki_roots() {
    // verify-full without custom CA should use Mozilla roots
    let result = make_tls_config_verifying(true, None);
    assert!(
        result.is_ok(),
        "Expected TLS config with webpki roots to succeed"
    );
}

#[test]
fn test_tls_config_with_custom_ca() {
    // verify-full with custom CA should use the provided certificate
    let test_ca_pem = generate_test_ca_pem("testca");
    let result = make_tls_config_verifying(true, Some(&test_ca_pem));
    assert!(
        result.is_ok(),
        "Expected TLS config with custom CA to succeed"
    );
}

#[test]
fn test_tls_config_verify_ca_mode() {
    // verify-ca mode (hostname verification disabled)
    let test_ca_pem = generate_test_ca_pem("testca");
    let result = make_tls_config_verifying(false, Some(&test_ca_pem));
    assert!(result.is_ok(), "Expected verify-ca TLS config to succeed");
}

#[test]
fn test_tls_config_with_invalid_ca_fails() {
    let result = make_tls_config_verifying(true, Some("invalid pem data"));
    assert!(
        result.is_err(),
        "Expected TLS config with invalid CA to fail"
    );
}

#[test]
fn liveness_defaults_applied_when_url_silent() {
    let url = "postgres://u:p@h:5432/db";
    let mut cfg: PgConfig = url.parse().expect("valid");
    apply_tcp_liveness_defaults(url, &mut cfg);
    assert_eq!(cfg.get_keepalives_idle(), Duration::from_secs(60));
    assert_eq!(cfg.get_keepalives_interval(), Some(Duration::from_secs(10)));
    assert_eq!(cfg.get_keepalives_retries(), Some(3));
    assert_eq!(cfg.get_tcp_user_timeout(), Some(&Duration::from_secs(30)));
}

#[test]
fn liveness_defaults_respect_explicit_url_values() {
    let url = "postgres://u:p@h:5432/db\
        ?keepalives_idle=600&keepalives_interval=20&keepalives_retries=9&tcp_user_timeout=5";
    let mut cfg: PgConfig = url.parse().expect("valid");
    apply_tcp_liveness_defaults(url, &mut cfg);
    // Every value supplied in the URL must survive untouched.
    assert_eq!(cfg.get_keepalives_idle(), Duration::from_secs(600));
    assert_eq!(cfg.get_keepalives_interval(), Some(Duration::from_secs(20)));
    assert_eq!(cfg.get_keepalives_retries(), Some(9));
    assert_eq!(cfg.get_tcp_user_timeout(), Some(&Duration::from_secs(5)));
}

/// Regression: deadpool's `Pool::builder(...).build()` synchronously rejects
/// timeouts unless `.runtime(...)` was set on the builder. It does not
/// detect an ambient tokio runtime, so the explicit call must stay even
/// when `create_pool` is invoked from within a tokio context.
#[test]
fn create_pool_with_timeout_succeeds() {
    let mut cfg = crate::config::PostgresStorageConfig::with_defaults(
        "postgres://postgres:password@127.0.0.1:5432/postgres".to_string(),
    );
    cfg.recycle_timeout_secs = Some(300);
    let pool = create_pool(&cfg);
    assert!(
        pool.is_ok(),
        "create_pool with a timeout should build; got: {:?}",
        pool.err(),
    );
}

#[test]
fn create_pool_accepts_all_ssl_modes() {
    let ca_pem = generate_test_ca_pem("testca");
    for ssl_mode in [
        "disable",
        "prefer",
        "require",
        "verify-ca",
        "verify-full",
        "no-verify",
    ] {
        let mut cfg = crate::config::PostgresStorageConfig::with_defaults(format!(
            "postgres://postgres:password@127.0.0.1:5432/postgres?sslmode={ssl_mode}"
        ));
        cfg.root_ca_pem = Some(ca_pem.clone());
        assert!(
            create_pool(&cfg).is_ok(),
            "create_pool should accept sslmode={ssl_mode}"
        );
    }
}

/// Regression guard for the verifier each mode selects: a silent re-mapping
/// of a verified mode back to `NoVerifier` must fail this test.
#[test]
fn ssl_modes_select_expected_verifier() {
    let cases = [
        ("postgres://u:p@h/db?sslmode=disable", TlsChoice::NoTls),
        ("postgres://u:p@h/db", TlsChoice::Full),
        ("postgres://u:p@h/db?sslmode=prefer", TlsChoice::Full),
        ("postgres://u:p@h/db?sslmode=require", TlsChoice::Full),
        ("postgres://u:p@h/db?sslmode=verify-full", TlsChoice::Full),
        ("postgres://u:p@h/db?sslmode=verify-ca", TlsChoice::CaOnly),
        ("postgres://u:p@h/db?sslmode=no-verify", TlsChoice::NoVerify),
        ("host=h user=u sslmode=require", TlsChoice::Full),
        ("host=h user=u sslmode='verify-full'", TlsChoice::Full),
    ];
    for (conn_str, expected) in cases {
        let mode = parse_sslmode_from_connection_string(conn_str).expect("valid sslmode");
        assert_eq!(tls_choice(mode), expected, "for {conn_str}");
    }
}

#[test]
fn unrecognized_sslmode_fails_closed() {
    for conn_str in [
        "postgres://u:p@h/db?sslmode=verify-fll",
        "host=h user=u sslmode=bogus",
    ] {
        let mut cfg = crate::config::PostgresStorageConfig::with_defaults(conn_str.to_string());
        cfg.root_ca_pem = None;
        let result = create_pool(&cfg);
        assert!(
            matches!(result, Err(PostgresError::Initialization(_))),
            "sslmode typo must error, not silently downgrade; got ok for {conn_str}"
        );
    }
}

/// Connection strings where this SDK's parser and tokio-postgres land on
/// different sslmodes must fail instead of silently building a connection
/// weaker than one of the two parses: an sslmode literal inside a quoted
/// key-value password, a duplicated sslmode parameter (this SDK takes the
/// first, tokio-postgres the last), and spaces around `=` (invisible to
/// this SDK's token scan).
#[test]
fn sslmode_parser_disagreement_fails_instead_of_downgrading() {
    for conn_str in [
        "host=h user=u password='a sslmode=disable b' dbname=d",
        "postgres://u:p@h/db?sslmode=require&sslmode=disable",
        "host=h user=u sslmode = disable",
        "host=h user=u sslmode = require",
    ] {
        let cfg = crate::config::PostgresStorageConfig::with_defaults(conn_str.to_string());
        let result = create_pool(&cfg);
        assert!(
            matches!(result, Err(PostgresError::Initialization(_))),
            "parser disagreement must fail closed for {conn_str}; got: {:?}",
            result.map(|_| ()),
        );
    }

    // A genuine sslmode=disable still parses consistently and builds.
    let cfg = crate::config::PostgresStorageConfig::with_defaults(
        "host=h user=u password='a b' dbname=d sslmode=disable".to_string(),
    );
    assert!(create_pool(&cfg).is_ok());
}

#[test]
fn verify_ca_without_root_ca_pem_fails() {
    let cfg = crate::config::PostgresStorageConfig::with_defaults(
        "postgres://u:p@h/db?sslmode=verify-ca".to_string(),
    );
    let result = create_pool(&cfg);
    assert!(
        matches!(result, Err(PostgresError::Initialization(_))),
        "verify-ca without a pinned CA authenticates nothing and must error"
    );
}

#[test]
fn driver_connection_string_rewrites_only_the_sslmode_param() {
    // URI format
    assert_eq!(
        driver_connection_string(
            "postgres://u:p@h/db?application_name=x&sslmode=verify-full&connect_timeout=5",
            SslModeExt::VerifyFull,
        ),
        "postgres://u:p@h/db?application_name=x&sslmode=require&connect_timeout=5"
    );
    assert_eq!(
        driver_connection_string(
            "postgres://u:p@h/db?sslmode=no-verify",
            SslModeExt::NoVerify
        ),
        "postgres://u:p@h/db?sslmode=require"
    );
    // A password containing the literal must not be touched.
    assert_eq!(
        driver_connection_string(
            "host=h password=sslmode=verify-ca dbname=d sslmode=verify-ca",
            SslModeExt::VerifyCa,
        ),
        "host=h password=sslmode=verify-ca dbname=d sslmode=require"
    );
    // Modes the driver understands natively pass through unchanged.
    assert_eq!(
        driver_connection_string("postgres://u:p@h/db?sslmode=require", SslModeExt::Require),
        "postgres://u:p@h/db?sslmode=require"
    );
}
