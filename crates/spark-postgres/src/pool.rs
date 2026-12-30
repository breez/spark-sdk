//! `PostgreSQL` connection pool creation and TLS configuration.

use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::Pool;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::default_provider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject};
use rustls::server::ParsedCertificate;
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme,
};
use tokio_postgres::Config as PgConfig;
use tokio_postgres_rustls::MakeRustlsConnect;
use webpki_roots::TLS_SERVER_ROOTS;

use crate::config::PostgresStorageConfig;
use crate::error::PostgresError;

/// Certificate verifier that accepts any server certificate.
/// Reachable only through the explicit `sslmode=no-verify` opt-in, which
/// ensures encryption but not server identity verification.
#[derive(Debug)]
struct NoVerifier;

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

/// Certificate verifier that validates the certificate chain against trusted roots
/// but does not verify the server hostname. This is used for `sslmode=verify-ca`.
#[derive(Debug)]
struct CaOnlyVerifier {
    roots: Arc<RootCertStore>,
}

impl CaOnlyVerifier {
    fn new(roots: RootCertStore) -> Self {
        Self {
            roots: Arc::new(roots),
        }
    }
}

impl ServerCertVerifier for CaOnlyVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let cert = ParsedCertificate::try_from(end_entity)?;

        // Build the certificate chain for verification
        let mut chain = vec![end_entity.clone()];
        chain.extend(intermediates.iter().cloned());

        // Verify the certificate chain against the root store
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &cert,
            &self.roots,
            intermediates,
            now,
            default_provider().signature_verification_algorithms.all,
        )?;

        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Parses PEM-encoded certificates and returns a `RootCertStore` containing them.
pub fn parse_pem_to_root_store(pem: &str) -> Result<RootCertStore, PostgresError> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            PostgresError::Initialization(format!("Failed to parse PEM certificates: {e}"))
        })?;

    if certs.is_empty() {
        return Err(PostgresError::Initialization(
            "No valid certificates found in PEM data".to_string(),
        ));
    }

    let mut root_store = RootCertStore::empty();
    for cert in certs {
        root_store.add(cert).map_err(|e| {
            PostgresError::Initialization(format!("Failed to add certificate to store: {e}"))
        })?;
    }

    Ok(root_store)
}

/// Creates a rustls `ClientConfig` that verifies the server certificate chain.
///
/// # Arguments
/// * `verify_hostname` - If true, also verifies the server hostname matches the certificate (verify-full).
///   If false, only verifies the certificate chain (verify-ca).
/// * `custom_ca` - Optional PEM-encoded CA certificate(s). If None, uses Mozilla's root store.
pub fn make_tls_config_verifying(
    verify_hostname: bool,
    custom_ca: Option<&str>,
) -> Result<ClientConfig, PostgresError> {
    let root_store = if let Some(pem) = custom_ca {
        parse_pem_to_root_store(pem)?
    } else {
        let mut root_store = RootCertStore::empty();
        root_store.extend(TLS_SERVER_ROOTS.iter().cloned());
        root_store
    };

    let provider = Arc::new(default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| {
            PostgresError::Initialization(format!("Failed to configure rustls protocols: {e}"))
        })?;
    let config = if verify_hostname {
        // verify-full: use the standard WebPKI verifier which checks hostname
        builder
            .with_root_certificates(root_store)
            .with_no_client_auth()
    } else {
        // verify-ca: use our custom verifier that only checks the certificate chain
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(CaOnlyVerifier::new(root_store)))
            .with_no_client_auth()
    };

    Ok(config)
}

/// Creates a rustls `ClientConfig` that accepts any server certificate.
/// Used only for the explicit `sslmode=no-verify` opt-in: encrypted
/// connections without server identity verification.
fn make_tls_config_no_verify() -> Result<ClientConfig, PostgresError> {
    Ok(
        ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| {
                PostgresError::Initialization(format!("Failed to configure rustls protocols: {e}"))
            })?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerifier))
            .with_no_client_auth(),
    )
}

/// Internal representation of SSL modes, including verify-ca, verify-full and
/// no-verify that are not exposed by tokio-postgres's `SslMode` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SslModeExt {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
    NoVerify,
}

/// Extracts the sslmode from a connection string.
/// Handles both key-value format and URI format.
fn parse_sslmode_from_connection_string(conn_str: &str) -> Result<SslModeExt, PostgresError> {
    /// Parses an sslmode value string into an `SslModeExt`.
    /// Surrounding single quotes (legal in the key-value format) are stripped.
    fn parse_sslmode_value(value: &str) -> Result<SslModeExt, PostgresError> {
        match value.trim_matches('\'') {
            "disable" => Ok(SslModeExt::Disable),
            "prefer" => Ok(SslModeExt::Prefer),
            "require" => Ok(SslModeExt::Require),
            "verify-ca" => Ok(SslModeExt::VerifyCa),
            "verify-full" => Ok(SslModeExt::VerifyFull),
            "no-verify" => Ok(SslModeExt::NoVerify),
            // Fail closed: a typo in a verify mode must not silently select a
            // weaker mode.
            _ => Err(PostgresError::Initialization(format!(
                "Unrecognized sslmode value `{value}`; expected one of: disable, prefer, \
                 require, verify-ca, verify-full, no-verify"
            ))),
        }
    }

    // Check for URI format: postgres://...?sslmode=...
    if conn_str.starts_with("postgres://") || conn_str.starts_with("postgresql://") {
        if let Some(query) = conn_str.split_once('?').map(|(_, q)| q) {
            for param in query.split('&') {
                if let Some(("sslmode", value)) = param.split_once('=') {
                    return parse_sslmode_value(value);
                }
            }
        }
    } else {
        // Key-value format: host=... sslmode=...
        for part in conn_str.split_whitespace() {
            if let Some(("sslmode", value)) = part.split_once('=') {
                return parse_sslmode_value(value);
            }
        }
    }

    // Default to Prefer if not specified
    Ok(SslModeExt::Prefer)
}

/// Rewrites extended sslmode values (`verify-ca`, `verify-full`, `no-verify`)
/// to `require`, the strongest mode tokio-postgres's parser accepts; the actual
/// verification level is enforced by the rustls verifier chosen in
/// `create_pool`. Only the `sslmode` parameter itself is replaced, so a
/// password that happens to contain such a literal is left untouched.
fn driver_connection_string(conn_str: &str, ssl_mode: SslModeExt) -> String {
    let needs_rewrite = matches!(
        ssl_mode,
        SslModeExt::VerifyCa | SslModeExt::VerifyFull | SslModeExt::NoVerify
    );
    if !needs_rewrite {
        return conn_str.to_string();
    }
    let Some(range) = sslmode_param_range(conn_str) else {
        return conn_str.to_string();
    };
    match (conn_str.get(..range.start), conn_str.get(range.end..)) {
        (Some(head), Some(tail)) => format!("{head}sslmode=require{tail}"),
        _ => conn_str.to_string(),
    }
}

/// Byte range of the whole `sslmode=<value>` parameter, if present. Mirrors the
/// lookup order of `parse_sslmode_from_connection_string` so the parameter that
/// was parsed is the one replaced.
#[allow(clippy::arithmetic_side_effects)] // in-bounds index math over conn_str
fn sslmode_param_range(conn_str: &str) -> Option<std::ops::Range<usize>> {
    if conn_str.starts_with("postgres://") || conn_str.starts_with("postgresql://") {
        let query_start = conn_str.find('?')? + 1;
        let mut offset = query_start;
        for param in conn_str.get(query_start..)?.split('&') {
            if param
                .split_once('=')
                .is_some_and(|(key, _)| key == "sslmode")
            {
                return Some(offset..offset + param.len());
            }
            offset += param.len() + 1;
        }
        None
    } else {
        let mut search_from = 0;
        for token in conn_str.split_whitespace() {
            // Tokens are separated by whitespace only, so the first match at or
            // after the previous token's end is this token's position.
            let start = conn_str.get(search_from..)?.find(token)? + search_from;
            search_from = start + token.len();
            if token
                .split_once('=')
                .is_some_and(|(key, _)| key == "sslmode")
            {
                return Some(start..start + token.len());
            }
        }
        None
    }
}

/// Applies pool configuration options from `PostgresStorageConfig` to a deadpool-postgres config.
fn apply_pool_config(config: &PostgresStorageConfig) -> deadpool_postgres::PoolConfig {
    deadpool_postgres::PoolConfig {
        max_size: config.max_pool_size as usize,
        timeouts: deadpool::managed::Timeouts {
            wait: config.wait_timeout_secs.map(Duration::from_secs),
            create: config.create_timeout_secs.map(Duration::from_secs),
            recycle: config.recycle_timeout_secs.map(Duration::from_secs),
        },
        queue_mode: config.queue_mode.into(),
    }
}

/// Applies TCP liveness defaults so a connection reaped by a managed-`PostgreSQL`
/// NAT/load balancer fails fast instead of lingering half-open: with
/// tokio-postgres's 2h idle keepalive a reaped socket passes deadpool's
/// `is_closed()` recycle check, then the next query hangs ~15 min (`tcp_retries2`)
/// before `os error 110`. Keepalives keep the NAT mapping warm and detect a dead
/// idle peer in ~90s; `tcp_user_timeout` bounds an in-flight query on a dead socket.
///
/// Each value is applied only when the connection string left it unset, so any
/// option passed in the URL wins. `keepalives_idle` is detected on the raw string:
/// tokio-postgres exposes it as a bare `Duration` with no "is set" signal, unlike
/// the `Option` getters backing the other three.
fn apply_tcp_liveness_defaults(connection_string: &str, pg_config: &mut PgConfig) {
    if !connection_string.contains("keepalives_idle") {
        pg_config.keepalives_idle(Duration::from_secs(60));
    }
    if pg_config.get_keepalives_interval().is_none() {
        pg_config.keepalives_interval(Duration::from_secs(10));
    }
    if pg_config.get_keepalives_retries().is_none() {
        pg_config.keepalives_retries(3);
    }
    if pg_config.get_tcp_user_timeout().is_none() {
        pg_config.tcp_user_timeout(Duration::from_secs(30));
    }
}

/// The verifier a given `sslmode` selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TlsChoice {
    /// No TLS connector at all.
    NoTls,
    /// Certificate chain and hostname verification.
    Full,
    /// Certificate chain verification only.
    CaOnly,
    /// No certificate verification.
    NoVerify,
}

/// Maps an `sslmode` to a verifier. Whether TLS is negotiated at all stays with
/// the driver (`prefer`, and absent, remain opportunistic; the rest of the
/// TLS-enabled modes mandate it), but whenever TLS is used the certificate is
/// verified: encrypted-but-unverified is only the explicit `no-verify` opt-in.
fn tls_choice(ssl_mode: SslModeExt) -> TlsChoice {
    match ssl_mode {
        SslModeExt::Disable => TlsChoice::NoTls,
        SslModeExt::Prefer | SslModeExt::Require | SslModeExt::VerifyFull => TlsChoice::Full,
        SslModeExt::VerifyCa => TlsChoice::CaOnly,
        SslModeExt::NoVerify => TlsChoice::NoVerify,
    }
}

/// Creates a `PostgreSQL` connection pool from the given configuration.
///
/// Honors the `sslmode` connection-string parameter:
/// - `disable`: no TLS
/// - absent or `prefer`: TLS when the server supports it, with certificate
///   chain and hostname verification against `root_ca_pem` (pinned) or
///   Mozilla roots
/// - `require` / `verify-full`: TLS mandatory, verified as above
/// - `verify-ca`: TLS mandatory, chain verification only against
///   `root_ca_pem`, which it requires
/// - `no-verify`: TLS mandatory, without certificate verification
///   (explicit opt-in)
///
/// An unrecognized `sslmode` value fails with an initialization error.
pub fn create_pool(config: &PostgresStorageConfig) -> Result<Pool, PostgresError> {
    let ssl_mode = parse_sslmode_from_connection_string(&config.connection_string)?;
    let driver_connection_string = driver_connection_string(&config.connection_string, ssl_mode);
    let mut pg_config: PgConfig = driver_connection_string
        .parse()
        .map_err(|e| PostgresError::Initialization(format!("Invalid connection string: {e}")))?;

    // Guard against parser disagreement: this file's parser scans
    // whitespace-split tokens and takes the first `sslmode`, so a quoted
    // key-value password containing an sslmode literal, spaces around `=`, or
    // a duplicated `sslmode` parameter (tokio-postgres takes the last) can all
    // make the two parsers land on different modes. The verifier selected here
    // must always match the negotiation mode the driver enforces, so any
    // disagreement is an error rather than a silently weaker connection.
    let expected_driver_mode = match ssl_mode {
        SslModeExt::Disable => tokio_postgres::config::SslMode::Disable,
        SslModeExt::Prefer => tokio_postgres::config::SslMode::Prefer,
        // The remaining modes are rewritten to `require` for the driver.
        _ => tokio_postgres::config::SslMode::Require,
    };
    if pg_config.get_ssl_mode() != expected_driver_mode {
        return Err(PostgresError::Initialization(
            "Ambiguous connection string: the sslmode this SDK parsed does not match the one \
             the driver parsed (check for duplicate sslmode parameters, spaces around `=`, or \
             an sslmode literal inside a quoted value)"
                .to_string(),
        ));
    }

    apply_tcp_liveness_defaults(&config.connection_string, &mut pg_config);

    let pool_config = apply_pool_config(config);

    let root_ca_pem = config.root_ca_pem.as_deref();
    let manager = match tls_choice(ssl_mode) {
        TlsChoice::NoTls => deadpool_postgres::Manager::new(pg_config, tokio_postgres::NoTls),
        TlsChoice::Full => {
            let tls = MakeRustlsConnect::new(make_tls_config_verifying(true, root_ca_pem)?);
            deadpool_postgres::Manager::new(pg_config, tls)
        }
        TlsChoice::CaOnly => {
            // Without a pinned CA, chain-only verification accepts a
            // certificate from any public CA for any host, which
            // authenticates nothing.
            let Some(pem) = root_ca_pem else {
                return Err(PostgresError::Initialization(
                    "sslmode=verify-ca requires root_ca_pem; supply the CA to pin, or use \
                     sslmode=require / verify-full for hostname-verified TLS"
                        .to_string(),
                ));
            };
            let tls = MakeRustlsConnect::new(make_tls_config_verifying(false, Some(pem))?);
            deadpool_postgres::Manager::new(pg_config, tls)
        }
        TlsChoice::NoVerify => {
            let tls = MakeRustlsConnect::new(make_tls_config_no_verify()?);
            deadpool_postgres::Manager::new(pg_config, tls)
        }
    };

    Pool::builder(manager)
        .config(pool_config)
        .runtime(deadpool::Runtime::Tokio1)
        .build()
        .map_err(|e| PostgresError::Initialization(e.to_string()))
}

/// Maps a deadpool-postgres pool error to `PostgresError`.
/// Pool errors (exhaustion, timeout) are connection-related.
#[allow(clippy::needless_pass_by_value)]
pub fn map_pool_error(e: deadpool_postgres::PoolError) -> PostgresError {
    PostgresError::Connection(e.to_string())
}

/// Maps a tokio-postgres database error to `PostgresError`.
/// Connection-class errors (Class 08) and closed connections are mapped to `Connection`,
/// other errors are mapped to `Database`.
#[allow(clippy::needless_pass_by_value)]
pub fn map_db_error(e: tokio_postgres::Error) -> PostgresError {
    // Check if the connection is closed
    if e.is_closed() {
        return PostgresError::Connection(e.to_string());
    }
    // Check SQL state codes for connection errors (Class 08)
    if let Some(code) = e.code()
        && code.code().starts_with("08")
    {
        return PostgresError::Connection(e.to_string());
    }
    PostgresError::Database(e.to_string())
}

impl From<tokio_postgres::Error> for PostgresError {
    fn from(value: tokio_postgres::Error) -> Self {
        map_db_error(value)
    }
}

#[cfg(test)]
mod tests;
