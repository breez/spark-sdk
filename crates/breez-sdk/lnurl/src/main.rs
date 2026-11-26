// The root clippy.toml bans direct reqwest clients so every SDK connection can
// honour `Config.proxy`. This is the LNURL server, not the SDK: it has no such
// config, and its clients are server-side.
#![allow(clippy::disallowed_methods)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "a server whose release profile unwinds: a panic ends the request that raised it, not the process"
)]

use crate::{
    partner_jwt::{JwtCache, JwtStore, RepoJwtStore},
    repository::LnurlRepository,
    routes::LnurlServer,
    state::State,
};
use anyhow::anyhow;
use axum::{
    Extension, Router,
    extract::DefaultBodyLimit,
    http::{Method, StatusCode},
    middleware,
    routing::{delete, get, post},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use clap::{CommandFactory, FromArgMatches, Parser};
use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Serialize};
use spark::operator::rpc::DefaultConnectionManager;
use spark::session_store::InMemorySessionStore;
use spark::ssp::{ServiceProvider, SparkWalletWebhookEventType};
use spark::token::InMemoryTokenOutputStore;
use spark::tree::InMemoryTreeStore;
use spark_postgres::{PostgresStorageConfig, create_pool};
use spark_wallet::{DefaultSigner, Network, SparkSignerAdapter, SparkWalletConfig};
use std::collections::HashSet;
use std::str::FromStr;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, watch};
use tower_http::cors::{Any, CorsLayer};
use tracing::{debug, error, info};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};
use x509_parser::prelude::{FromDer, X509Certificate};

mod auth;
mod domain_aliases;
mod domains;
mod error;
mod invoice_paid;
mod partner_jwt;
mod postgresql;
mod repository;
mod routes;
mod spark_config;
mod state;
#[cfg(test)]
mod test_support;
mod time;
mod user;
mod webhook_notify;
mod webhooks;
mod zap;

fn default_user_agent() -> String {
    concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")).to_string()
}

/// How long establishing a new database connection may take.
const DB_CONNECT_TIMEOUT_SECS: u64 = 10;

/// How long a request may wait for a pooled connection before giving up. Longer
/// than the connect timeout so a request queued behind a saturated pool still
/// gets a chance at a freshly opened connection.
const DB_POOL_WAIT_TIMEOUT_SECS: u64 = 30;

#[derive(Clone, Parser, Debug, Serialize, Deserialize)]
#[command(version, about, long_about = None)]
struct Args {
    /// Address the lnurl server will listen on.
    #[arg(long, default_value = "0.0.0.0:8080")]
    pub address: core::net::SocketAddr,

    #[arg(long, default_value = "lnurl.conf")]
    pub config: PathBuf,

    /// Automatically apply migrations to the database.
    #[arg(long)]
    pub auto_migrate: bool,

    /// Connection string to the postgres database.
    #[arg(long, default_value = "")]
    pub db_url: String,

    /// Loglevel to use. Can be used to filter logs through the env filter
    /// format.
    #[arg(long, default_value = "info")]
    pub log_level: String,

    /// Spark network.
    #[arg(long, default_value = "mainnet")]
    pub network: Network,

    /// Scheme prefix for generated lnurl URLs only. The server binds plain HTTP
    /// and does not terminate TLS itself: run it behind a TLS-terminating proxy.
    #[arg(long, default_value = "https")]
    pub scheme: String,

    /// Minimum amount (in millisatoshi) that can be sent in a lnurl payment.
    #[arg(long, default_value = "1000")]
    pub min_sendable: u64,

    /// Maximum amount (in millisatoshi) that can be sent in a lnurl payment.
    #[arg(long, default_value = "4000000000")]
    pub max_sendable: u64,

    /// Maximum successful address registrations one pubkey may perform per
    /// domain in a rolling 24h window. 0 disables the limit.
    #[arg(long, default_value = "5")]
    pub max_registrations_per_day: u32,

    /// Whether to include the spark address in the invoices generated.
    /// If included this can reduce fees for wallets that support it at the
    /// cost of privacy.
    #[cfg(feature = "dev")]
    #[arg(long, default_value = "false")]
    pub dev_dont_use_lnurl_include_spark_address: bool,

    /// Partner JWT served as every domain's own, for a test deployment off
    /// mainnet where no api key can be exchanged for one. Refused on mainnet.
    #[cfg(feature = "dev")]
    #[arg(long)]
    pub dev_dont_use_partner_jwt: Option<String>,

    /// JSON file with the Spark operators and SSP to use instead of the
    /// network's, such as a local cluster. Either what a deployment publishes,
    /// the file the SDK's `parse_spark_config` reads, or a serialized wallet
    /// config.
    #[arg(long)]
    pub spark_config: Option<PathBuf>,

    /// List of domains that are allowed to use the lnurl server. Comma separated.
    /// These are in addition to any domains stored in the database. The configured
    /// domains here will be added to the database on startup.
    #[arg(long, default_value = "localhost:8080")]
    pub domains: String,

    /// Fallback Breez API key used to attribute lightning-address receives for
    /// any allowed domain that has no `api_key` of its own. Required on mainnet.
    #[arg(long)]
    pub default_api_key: Option<String>,

    /// Nostr private key for zaps. If not set, zap requests will be ignored.
    #[arg(long)]
    pub nsec: Option<String>,

    /// Base64 encoded DER format CA certificate without begin/end certificate markers.
    /// If set, the server will use this certificate to validate api keys.
    #[arg(long)]
    pub ca_cert: Option<String>,

    /// URL to fetch a comma-separated certificate revocation list from.
    #[arg(long)]
    pub crl_url: Option<String>,

    /// Domain for the webhook URL registered with the SSP.
    #[arg(long)]
    pub webhook_domain: Option<String>,

    /// Hex-encoded 32-byte seed used for SSP authentication.
    /// If not set, a random seed will be generated.
    #[arg(long)]
    pub ssp_auth_seed: Option<String>,

    /// Number of days to keep webhook deliveries (both succeeded and failed)
    /// for audit/debugging before they are cleaned up periodically.
    #[arg(long, default_value = "90")]
    pub webhook_delivery_ttl_days: u32,
}

/// Fetches the comma-separated certificate revocation list at `url`.
async fn fetch_crl(url: &str) -> Result<HashSet<String>, anyhow::Error> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| anyhow!("failed to build crl http client: {e:?}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow!("failed to fetch crl from {url}: {e:?}"))?;
    // Guard against parsing an error page (404/500 body) as revocation entries.
    let response = response
        .error_for_status()
        .map_err(|e| anyhow!("crl fetch from {url} returned an error status: {e:?}"))?;
    let body = platform_utils::read_capped_text(response, platform_utils::MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| anyhow!("failed to read crl response body: {e:?}"))?;
    Ok(body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let matches = Args::command().get_matches();
    let args = Args::from_arg_matches(&matches)?;
    let config_file = std::fs::canonicalize(&args.config).ok();

    // Precedence, highest first: explicit CLI args > env > TOML > clap defaults.
    // The fully-parsed args (which carry clap's default for every unset flag) are
    // the lowest layer, so real env/TOML values override those defaults. The flags
    // the user actually typed are re-applied as the top layer via
    // `explicit_cli_overrides`, so they win over env and TOML.
    let mut figment = Figment::new().merge(Serialized::defaults(&args));
    if let Some(config_file) = &config_file {
        figment = figment.merge(Toml::file(config_file));
    }
    figment = figment.merge(Env::prefixed("BREEZ_LNURL_"));
    figment = figment.merge(Serialized::defaults(explicit_cli_overrides(
        &args, &matches,
    )));

    let args: Args = figment.extract()?;

    tracing_subscriber::registry()
        .with(EnvFilter::new(&args.log_level))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout))
        .init();

    if let Some(config_file) = &config_file {
        info!(
            "starting lnurl server with config file: {}",
            config_file.display()
        );
    } else {
        info!("starting lnurl server without config file");
    }

    if !args.db_url.trim().to_lowercase().starts_with("postgres") {
        return Err(anyhow!(
            "db_url must be a postgres connection string: postgres is the only supported database"
        ));
    }

    let mut pool_config = PostgresStorageConfig::with_defaults(args.db_url.clone());
    // deadpool defaults both timeouts to "wait forever", which turns an
    // unreachable database into a hung process rather than a failed request.
    pool_config.create_timeout_secs = Some(DB_CONNECT_TIMEOUT_SECS);
    pool_config.wait_timeout_secs = Some(DB_POOL_WAIT_TIMEOUT_SECS);
    let pool = create_pool(&pool_config)
        .map_err(|e| anyhow!("failed to create connection pool: {e:?}"))?;

    // The pool connects lazily, so an unreachable database or bad credentials
    // would otherwise only surface once requests start arriving.
    drop(
        pool.get()
            .await
            .map_err(|e| anyhow!("failed to connect to the database: {e:?}"))?,
    );

    if args.auto_migrate {
        debug!("running database migrations");
        postgresql::run_migrations(&pool).await?;
        debug!("finished running database migrations");
    } else {
        debug!("skipping database migrations");
    }
    let repository = postgresql::LnurlRepository::new(pool);
    run_server(args, repository).await?;

    Ok(())
}

/// The flags the user set explicitly on the command line, as a serde map keyed
/// by field name. Flags left at their clap default are excluded so they do not
/// override values coming from the environment or the config file, letting
/// command-line arguments sit at the top of the precedence order.
fn explicit_cli_overrides(args: &Args, matches: &clap::ArgMatches) -> serde_json::Value {
    let explicit: HashSet<&str> = matches
        .ids()
        .filter(|id| {
            matches.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine)
        })
        .map(clap::Id::as_str)
        .collect();

    let serde_json::Value::Object(map) = serde_json::to_value(args).unwrap_or_default() else {
        return serde_json::Value::Object(serde_json::Map::new());
    };
    serde_json::Value::Object(
        map.into_iter()
            .filter(|(k, _)| explicit.contains(k.as_str()))
            .collect(),
    )
}

fn parse_auth_seed(hex_str: Option<&str>) -> Result<[u8; 32], anyhow::Error> {
    // Unset is a deliberate "generate an ephemeral identity" case. A malformed
    // seed is not: silently substituting a random identity would swap the
    // server's SSP-auth key without notice, so treat it as fatal.
    let Some(hex_str) = hex_str else {
        return Ok(rand::random());
    };
    let bytes = hex::decode(hex_str).map_err(|e| anyhow!("invalid ssp_auth_seed hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("ssp_auth_seed must be 32 bytes"))
}

fn resolve_default_api_key(
    arg: Option<&str>,
    is_mainnet: bool,
) -> Result<Option<String>, anyhow::Error> {
    let key = arg
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string);
    if is_mainnet && key.is_none() {
        return Err(anyhow!(
            "a default API key is required on mainnet: set --default-api-key (or BREEZ_LNURL_DEFAULT_API_KEY)"
        ));
    }
    Ok(key.filter(|_| is_mainnet))
}

/// The static partner JWT to serve off mainnet, if one is set. Mainnet tokens
/// come from each domain's api key only, so setting one there is an error.
fn resolve_dev_partner_jwt(
    arg: Option<&str>,
    is_mainnet: bool,
) -> Result<Option<String>, anyhow::Error> {
    let token = arg
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    if is_mainnet && token.is_some() {
        return Err(anyhow!(
            "dev_dont_use_partner_jwt is not allowed on mainnet: unset BREEZ_LNURL_DEV_DONT_USE_PARTNER_JWT"
        ));
    }
    Ok(token)
}

#[allow(clippy::too_many_lines)]
async fn run_server<DB>(args: Args, repository: DB) -> Result<(), anyhow::Error>
where
    DB: LnurlRepository + webhooks::WebhookRepository + Clone + Send + Sync + 'static,
{
    let auth_seed = parse_auth_seed(args.ssp_auth_seed.as_deref())?;

    let mut spark_config = match &args.spark_config {
        Some(path) => spark_config::load(args.network, path)?,
        None => SparkWalletConfig::default_config(args.network),
    };
    spark_config
        .service_provider_config
        .schema_endpoint
        .get_or_insert_with(|| "graphql/spark/rc".to_string());
    // One HTTP client (one connection pool) shared by all SSP traffic.
    let ssp_http_client = platform_utils::create_http_client(Some(&default_user_agent()))?;

    // Create shared infrastructure components
    let signer = Arc::new(DefaultSigner::new(&auth_seed, args.network)?);
    // High-level Spark signer wrapping the in-process low-level signer, used by
    // the Spark wallet and service provider.
    let spark_signer: Arc<dyn spark_wallet::SparkSigner> =
        Arc::new(SparkSignerAdapter::new(signer.clone()));
    let session_store = Arc::new(InMemorySessionStore::default());
    let connection_manager: Arc<dyn spark::operator::rpc::ConnectionManager> =
        Arc::new(DefaultConnectionManager::new());
    let coordinator = spark_config.operator_pool.get_coordinator().clone();
    let service_provider = Arc::new(ServiceProvider::new_with_client(
        spark_config.service_provider_config.clone(),
        spark_signer.clone(),
        session_store.clone(),
        None,
        Arc::clone(&ssp_http_client),
    ));

    // Ensure config-provided domains exist, then start the domain refresher
    // (domain -> Breez API key). The partner JWT provider shares this map.
    let config_domains: Vec<String> = args
        .domains
        .split(',')
        .map(|d| d.trim().to_lowercase())
        .filter(|d| !d.is_empty())
        .collect();

    for domain in &config_domains {
        repository.add_domain(domain).await?;
        debug!("ensured domain '{}' exists in database", domain);
    }

    // Partner attribution only works on mainnet: the Breez JWT endpoint is
    // mainnet-only, so regtest/testnet have no API keys or partner JWTs.
    let is_mainnet = matches!(args.network, Network::Mainnet);
    // Fallback key for domains without their own, so none are unattributed.
    // Mandatory on mainnet (fails startup if missing), ignored otherwise.
    let default_api_key = resolve_default_api_key(args.default_api_key.as_deref(), is_mainnet)?;
    #[cfg(feature = "dev")]
    let dev_partner_jwt =
        resolve_dev_partner_jwt(args.dev_dont_use_partner_jwt.as_deref(), is_mainnet)?;
    #[cfg(not(feature = "dev"))]
    let dev_partner_jwt = resolve_dev_partner_jwt(None, is_mainnet)?;

    let domains = domains::start(repository.clone(), is_mainnet, default_api_key.clone()).await?;
    let aliases = domain_aliases::start(repository.clone()).await?;

    // Makes the pre-v2 signed-message tail observable, which is what gates
    // dropping the legacy candidates.
    routes::spawn_legacy_signature_reporter();

    // Shared partner-JWT cache (mainnet, or a dev token off it). On mainnet its
    // background task keeps a token warm for every domain with its own api key
    // (persisted to the DB) and one for the default key.
    let jwt_cache = if is_mainnet {
        let store: Arc<dyn JwtStore> = Arc::new(RepoJwtStore(repository.clone()));
        Some(JwtCache::start(Arc::clone(&domains), default_api_key.clone(), store).await)
    } else if let Some(token) = dev_partner_jwt {
        info!("serving a static dev partner JWT for every domain");
        Some(JwtCache::fixed(Arc::clone(&domains), token)?)
    } else {
        None
    };

    let default_jwt_provider = jwt_cache
        .as_ref()
        .map(|c| c.default_provider() as Arc<dyn spark::header_provider::HeaderProvider>);
    let wallet = Arc::new(
        spark_wallet::SparkWallet::new(
            spark_config.clone(),
            spark_signer.clone(),
            session_store.clone(),
            Arc::new(InMemoryTreeStore::default()),
            Arc::new(InMemoryTokenOutputStore::default()),
            Arc::clone(&connection_manager),
            Some(Arc::clone(&ssp_http_client)),
            None,
            default_jwt_provider.clone(),
            default_jwt_provider,
            None,
        )
        .await?,
    );
    wallet.start_background_processing().await;

    let ca_cert = args
        .ca_cert
        .map(|ca_cert_str| {
            let raw_ca = BASE64_STANDARD
                .decode(ca_cert_str.trim())
                .map_err(|e| anyhow!("failed to decode base64 ca_cert: {e:?}"))?;
            let (_, ca_cert) = X509Certificate::from_der(&raw_ca)
                .map_err(|e| anyhow!("failed to parse ca certificate: {e:?}"))?;
            Ok::<_, anyhow::Error>(ca_cert.as_raw().to_vec())
        })
        .transpose()?;

    let crl: HashSet<String> = match &args.crl_url {
        Some(url) => fetch_crl(url).await?,
        None => HashSet::new(),
    };

    let nostr_keys = args
        .nsec
        .map(|nsec| {
            let keys = nostr::Keys::from_str(&nsec)
                .map_err(|e| anyhow!("failed to parse nsec key: {e:?}"))?;
            Ok::<_, anyhow::Error>(keys)
        })
        .transpose()?;

    let subscribed_keys = Arc::new(Mutex::new(HashSet::new()));

    // Create watch channel for triggering background processing
    let (invoice_paid_trigger, invoice_paid_rx) = watch::channel(());

    // Create a shared HTTP client for webhook delivery. reqwest's default pool
    // settings keep connections warm and HTTP/2 multiplexes requests per host.
    let http_client = reqwest::Client::new();

    let webhook_service = webhooks::WebhookService::new(repository.clone());

    // Load webhook endpoint configs (domain → {url, secret}) and start
    // a background refresher that keeps them in sync with the database.
    let webhook_config_cache = webhooks::config::start(repository.clone()).await?;

    let registration_limit = (args.max_registrations_per_day > 0)
        .then(|| repository::RegistrationLimit::daily(args.max_registrations_per_day));

    // Start background processors.
    zap::start_background_processor(
        repository.clone(),
        nostr_keys.as_ref(),
        invoice_paid_rx.clone(),
    );
    webhooks::start_background_processor(
        repository.clone(),
        http_client,
        invoice_paid_rx,
        args.webhook_delivery_ttl_days,
        webhook_config_cache,
    );
    repository::start_claim_cleanup_processor(repository.clone(), registration_limit);

    // Get or create a shared webhook secret persisted in the database.
    // All instances share the same secret so webhooks verify correctly
    // regardless of which instance receives them.
    let default_secret = hex::encode(rand::random::<[u8; 32]>());
    let webhook_secret = repository
        .get_or_create_setting("webhook_secret", &default_secret)
        .await?;

    if let Some(webhook_domain) = &args.webhook_domain {
        let webhook_url = format!("{}://{}/webhook", args.scheme, webhook_domain);
        register_webhook(
            Arc::clone(&service_provider),
            webhook_url,
            webhook_secret.clone(),
        );
    }

    let state = State {
        db: repository,
        webhook_service,
        wallet,
        is_mainnet,
        scheme: args.scheme,
        min_sendable: args.min_sendable,
        max_sendable: args.max_sendable,
        registration_limit,
        include_spark_address: {
            #[cfg(feature = "dev")]
            {
                args.dev_dont_use_lnurl_include_spark_address
            }
            #[cfg(not(feature = "dev"))]
            {
                false
            }
        },
        domains,
        aliases,
        nostr_keys,
        ca_cert,
        crl_url: args.crl_url,
        crl,
        connection_manager,
        coordinator,
        signer,
        session_store,
        service_provider,
        spark_config,
        ssp_http_client,
        jwt_cache,
        subscribed_keys,
        invoice_paid_trigger,
        webhook_secret,
    };

    let listener = tokio::net::TcpListener::bind(args.address).await?;
    let server = axum::serve(listener, router(state).into_make_service());

    let graceful = server.with_graceful_shutdown(async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to create Ctrl+C shutdown signal");
    });

    // Await the server to receive the shutdown signal
    if let Err(e) = graceful.await {
        error!("shutdown error: {e}");
    }

    info!("lnurl server stopped");
    Ok(())
}

fn router<DB>(state: State<DB>) -> Router
where
    DB: LnurlRepository + webhooks::WebhookRepository + Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/lnurlpay/available/{identifier}",
            get(LnurlServer::<DB>::available),
        )
        .route(
            "/lnurlpay/{pubkey}/available",
            post(LnurlServer::<DB>::available_for_pubkey),
        )
        .route("/lnurlpay/{pubkey}", post(LnurlServer::<DB>::register))
        .route("/lnurlpay/{pubkey}", delete(LnurlServer::<DB>::unregister))
        .route(
            "/lnurlpay/{pubkey}/transfer",
            post(LnurlServer::<DB>::transfer),
        )
        .route(
            "/lnurlpay/{pubkey}/recover",
            post(LnurlServer::<DB>::recover),
        )
        .route(
            "/lnurlpay/{pubkey}/metadata",
            get(LnurlServer::<DB>::list_metadata),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth::auth::<DB>,
        ))
        .route(
            "/.well-known/lnurlp/{identifier}",
            get(LnurlServer::<DB>::handle_lnurl_pay),
        )
        .route(
            "/lnurlp/{identifier}",
            get(LnurlServer::<DB>::handle_lnurl_pay),
        )
        .route(
            "/lnurlp/{identifier}/invoice",
            get(LnurlServer::<DB>::handle_invoice),
        )
        .route(
            "/lnurlp/{identifier}/ownership",
            get(LnurlServer::<DB>::handle_ownership),
        )
        .route(
            "/lnurlp/verify/{payment_hash}",
            get(LnurlServer::<DB>::verify),
        )
        // `verify` is also a valid username. As static paths these outrank
        // `/lnurlp/verify/{payment_hash}`, which would otherwise capture that
        // user's invoice callback and ownership check.
        .route(
            "/lnurlp/verify/invoice",
            get(LnurlServer::<DB>::handle_verify_user_invoice),
        )
        .route(
            "/lnurlp/verify/ownership",
            get(LnurlServer::<DB>::handle_verify_user_ownership),
        )
        // Legacy verify path, which verify URLs already handed out still use.
        .route("/verify/{payment_hash}", get(LnurlServer::<DB>::verify))
        .route("/webhook", post(LnurlServer::<DB>::webhook))
        .route("/health", get(|| async { StatusCode::OK }))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state.aliases),
            domain_aliases::rewrite_domain,
        ))
        .layer(Extension(state))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_headers(Any)
                .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS]),
        )
        .layer(DefaultBodyLimit::max(1_000_000))
}

fn register_webhook(service_provider: Arc<ServiceProvider>, webhook_url: String, secret: String) {
    tokio::spawn(async move {
        let mut delay = std::time::Duration::from_secs(1);
        let max_delay = std::time::Duration::from_mins(1);
        loop {
            info!("registering webhook with SSP at {}", webhook_url);
            match service_provider
                .register_wallet_webhook(
                    &webhook_url,
                    &secret,
                    vec![SparkWalletWebhookEventType::SparkLightningReceiveFinished],
                )
                .await
            {
                Ok(_) => {
                    info!("webhook registered successfully");
                    break;
                }
                Err(e) => {
                    error!(
                        "failed to register webhook with SSP: {:?}, retrying in {:?}",
                        e, delay
                    );
                    tokio::time::sleep(delay).await;
                    delay = delay.saturating_mul(2).min(max_delay);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {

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
        Args, explicit_cli_overrides, parse_auth_seed, resolve_default_api_key,
        resolve_dev_partner_jwt,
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

        let (_pg, db) = test_db().await;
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
}
