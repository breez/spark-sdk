use super::*;

#[test]
fn keepalive_default_applied_when_url_silent() {
    let opts = Opts::from_url("mysql://u:p@h:3306/db").expect("valid");
    let built = Opts::from(with_tcp_keepalive_default(opts));
    assert_eq!(built.tcp_keepalive(), Some(60_000));
}

#[test]
fn keepalive_default_respects_explicit_url_value() {
    let opts = Opts::from_url("mysql://u:p@h:3306/db?tcp_keepalive=5000").expect("valid");
    let built = Opts::from(with_tcp_keepalive_default(opts));
    assert_eq!(built.tcp_keepalive(), Some(5000));
}

#[test]
fn extracts_ssl_mode_before_mysql_async_url_parsing() {
    assert_eq!(
        connection_string_and_ssl_mode("mysql://u:p@host:3306/db?ssl-mode=required").unwrap(),
        ("mysql://u:p@host:3306/db".to_string(), SslModeExt::Required)
    );
    assert_eq!(
        connection_string_and_ssl_mode(
            "mysql://u:p@host:3306/db?stmt_cache_size=100&ssl_mode=verify_ca&pool_max=4"
        )
        .unwrap(),
        (
            "mysql://u:p@host:3306/db?stmt_cache_size=100&pool_max=4".to_string(),
            SslModeExt::VerifyCa,
        )
    );
    assert_eq!(
        connection_string_and_ssl_mode("mysql://u:p@host:3306/db?sslmode=disabled&pool_min=1")
            .unwrap(),
        (
            "mysql://u:p@host:3306/db?pool_min=1".to_string(),
            SslModeExt::Disabled,
        )
    );
}

#[test]
fn unrecognized_ssl_mode_fails_closed() {
    let result =
        connection_string_and_ssl_mode("mysql://u:p@host:3306/db?ssl-mode=verify_identtiy");
    assert!(
        matches!(result, Err(MysqlError::Initialization(_))),
        "typo'd ssl-mode must error, not silently downgrade; got: {result:?}"
    );
}

#[test]
fn absent_ssl_mode_is_distinguished_from_explicit_disabled() {
    assert_eq!(
        connection_string_and_ssl_mode("mysql://u:p@host:3306/db").unwrap(),
        ("mysql://u:p@host:3306/db".to_string(), SslModeExt::Absent)
    );
    assert_eq!(
        connection_string_and_ssl_mode("mysql://u:p@host:3306/db?pool_min=1").unwrap(),
        (
            "mysql://u:p@host:3306/db?pool_min=1".to_string(),
            SslModeExt::Absent
        )
    );
}

#[test]
fn explicit_disabled_overrides_native_tls_params() {
    let config = crate::config::MysqlStorageConfig::with_defaults(
        "mysql://u:p@h:3306/db?require_ssl=true&ssl-mode=disabled",
    );
    let opts = Opts::from(connection_opts(&config).unwrap());
    assert!(
        opts.ssl_opts().is_none(),
        "explicit ssl-mode=disabled must win over require_ssl"
    );
}

#[test]
fn absent_ssl_mode_defers_to_native_tls_params() {
    let config =
        crate::config::MysqlStorageConfig::with_defaults("mysql://u:p@h:3306/db?require_ssl=true");
    let opts = Opts::from(connection_opts(&config).unwrap());
    let ssl = opts.ssl_opts().expect("native require_ssl keeps TLS on");
    assert!(!ssl.accept_invalid_certs());
}

#[test]
fn ssl_opts_verify_by_mode() {
    assert!(
        build_ssl_opts(SslModeExt::Disabled, None)
            .unwrap()
            .is_none()
    );

    // preferred/required/verify_identity: full verification, no danger flags.
    for mode in [
        SslModeExt::Preferred,
        SslModeExt::Required,
        SslModeExt::VerifyIdentity,
    ] {
        let opts = build_ssl_opts(mode, None).unwrap().expect("TLS enabled");
        assert!(!opts.accept_invalid_certs(), "{mode:?} must verify certs");
        assert!(
            !opts.skip_domain_validation(),
            "{mode:?} must verify hostname"
        );
    }

    // verify_ca: chain checked against the pinned CA, hostname not.
    let pem = "-----BEGIN CERTIFICATE-----\ndummy\n-----END CERTIFICATE-----";
    let opts = build_ssl_opts(SslModeExt::VerifyCa, Some(pem))
        .unwrap()
        .expect("TLS enabled");
    assert!(!opts.accept_invalid_certs());
    assert!(opts.skip_domain_validation());

    // no-verify: the only mode allowed to skip verification.
    let opts = build_ssl_opts(SslModeExt::NoVerify, None)
        .unwrap()
        .expect("TLS enabled");
    assert!(opts.accept_invalid_certs());
}

#[test]
fn verify_ca_without_root_ca_pem_fails() {
    let result = build_ssl_opts(SslModeExt::VerifyCa, None);
    assert!(
        matches!(result, Err(MysqlError::Initialization(_))),
        "verify_ca without a pinned CA authenticates nothing and must error"
    );
}

#[test]
fn custom_root_ca_is_pinned() {
    let pem = "-----BEGIN CERTIFICATE-----\ndummy\n-----END CERTIFICATE-----";
    for mode in [
        SslModeExt::Preferred,
        SslModeExt::Required,
        SslModeExt::VerifyCa,
        SslModeExt::VerifyIdentity,
    ] {
        let opts = build_ssl_opts(mode, Some(pem))
            .unwrap()
            .expect("TLS enabled");
        assert_eq!(opts.root_certs().len(), 1, "{mode:?} must carry the CA");
        assert!(
            opts.disable_built_in_roots(),
            "{mode:?} must pin the CA, not extend the built-in roots"
        );
    }
}
