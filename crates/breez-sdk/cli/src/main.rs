// A command line tool prints by design.
#![allow(clippy::print_stdout, clippy::print_stderr)]
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::string_slice,
    clippy::unwrap_used,
    reason = "a developer tool: a panic ends the command with its message"
)]

mod command;
mod passkey;
mod persist;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use breez_sdk_spark::{
    ChainApiType, CrossChainConfig, EventListener, Network, ProxyConfig, SdkBuilder, SdkEvent,
    Seed, SparkConfig, StableBalanceConfig, StableBalanceToken, default_config,
    default_mysql_storage_config, default_postgres_storage_config, default_server_config,
};
use clap::Parser;
use command::{Command, execute_command};
use rustyline::Editor;
use rustyline::error::ReadlineError;
use rustyline::hint::HistoryHinter;
use tracing::{error, info};

use crate::command::CliHelper;
use crate::passkey::{PasskeyConfig, PasskeyProvider};
use crate::persist::CliPersistence;

#[derive(Parser)]
#[command(version, about = "CLI client for Breez SDK with Spark", long_about = None)]
#[command(propagate_version = true)]
struct Cli {
    /// Path to the data directory
    #[arg(short, long, default_value = "./.data")]
    data_dir: String,

    /// Network to use (mainnet, signet, regtest)
    #[arg(long, default_value = "regtest")]
    network: String,

    /// JSON file with Spark operators and SSP configuration (required for signet)
    #[arg(long, value_name = "FILE")]
    spark_config: Option<PathBuf>,

    /// Chain API base URL (required for signet)
    #[arg(long, value_name = "URL")]
    chain_api_url: Option<String>,

    /// Chain API type: esplora (default) or mempool-space
    #[arg(long, value_parser = parse_chain_api_type, requires = "chain_api_url")]
    chain_api_type: Option<ChainApiType>,

    /// Account number to use for the Spark signer
    #[arg(long)]
    account_number: Option<u32>,

    /// `PostgreSQL` connection string (enables `PostgreSQL` storage instead of `SQLite`)
    #[arg(long)]
    postgres_connection_string: Option<String>,

    /// `MySQL` connection string (enables `MySQL` storage instead of `SQLite`).
    /// Mutually exclusive with `--postgres-connection-string`.
    #[arg(long, conflicts_with = "postgres_connection_string")]
    mysql_connection_string: Option<String>,

    /// Stable balance tokens in "`TICKER:token_identifier`" format (repeatable)
    #[arg(long = "stable-balance-token")]
    stable_balance_tokens: Vec<String>,

    /// Default active label for stable balance (must match a token label)
    #[arg(long, requires = "stable_balance_tokens")]
    stable_balance_default_active_label: Option<String>,

    /// Stable balance threshold, in sats
    #[arg(long, requires = "stable_balance_tokens")]
    stable_balance_threshold: Option<u64>,

    /// Use passkey with `file`, `yubikey`, or `fido2` provider
    #[arg(long, value_name = "PROVIDER")]
    passkey: Option<PasskeyProvider>,

    /// Label for seed derivation (defaults to "Default" if omitted)
    #[arg(long, requires = "passkey")]
    label: Option<String>,

    /// List and select from labels published to Nostr
    #[arg(long, requires = "passkey", conflicts_with_all = ["label", "store_label"])]
    list_labels: bool,

    /// Publish the label to Nostr (requires --label)
    #[arg(long, requires_all = ["passkey", "label"], conflicts_with = "list_labels")]
    store_label: bool,

    /// Relying party ID for FIDO2 provider (default: keys.breez.technology)
    #[arg(long, requires = "passkey")]
    rpid: Option<String>,

    /// Run in server mode (`background_tasks_enabled=false`).
    ///
    /// The SDK won't subscribe to spark-wallet events or run periodic sync —
    /// drive `sync` yourself between operations. Useful for testing server-mode
    /// behavior end-to-end against mainnet/regtest without standing up a server.
    #[arg(long)]
    server_mode: bool,

    /// LNURL server domain for lightning address registration. Overrides the
    /// network default; accepts a plain domain or an `http://host:port` URL
    /// (e.g. a local test server).
    #[arg(long)]
    lnurl_domain: Option<String>,

    /// Real-time sync server URL, for example the data-sync service of a local
    /// environment. Overrides the network default.
    #[arg(long, value_name = "URL")]
    real_time_sync_server_url: Option<String>,

    /// Route every connection through a SOCKS5 proxy, as `HOST:PORT`
    /// (e.g. `127.0.0.1:9050` for a local Tor daemon).
    #[arg(long, value_name = "HOST:PORT")]
    proxy: Option<String>,

    /// Username for SOCKS5 authentication. Requires `--proxy-password`.
    #[arg(long, requires_all = ["proxy", "proxy_password"])]
    proxy_user: Option<String>,

    /// Password for SOCKS5 authentication. Requires `--proxy-user`.
    #[arg(long, requires_all = ["proxy", "proxy_user"])]
    proxy_password: Option<String>,
}

/// Parses `HOST:PORT` into a [`ProxyConfig`]. Split from the right so an IPv6
/// literal keeps its colons.
fn parse_proxy(
    address: &str,
    username: Option<String>,
    password: Option<String>,
) -> Result<ProxyConfig> {
    let (host, port) = address
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("Invalid proxy '{address}', expected HOST:PORT"))?;
    Ok(ProxyConfig {
        host: host.to_string(),
        port: port
            .parse()
            .map_err(|_| anyhow!("Invalid proxy port '{port}'"))?,
        username,
        password,
    })
}

fn parse_chain_api_type(value: &str) -> Result<ChainApiType, String> {
    match value {
        "esplora" => Ok(ChainApiType::Esplora),
        "mempool-space" => Ok(ChainApiType::MempoolSpace),
        _ => Err("Expected 'esplora' or 'mempool-space'".to_string()),
    }
}

fn load_spark_config(path: &Path) -> Result<SparkConfig> {
    let file = fs::File::open(path)
        .with_context(|| format!("Failed to open Spark config {}", path.display()))?;
    serde_json::from_reader(file)
        .with_context(|| format!("Failed to parse Spark config {}", path.display()))
}

fn expand_path(path: &str) -> PathBuf {
    if let Some(stripped) = path.strip_prefix("~/") {
        dirs::home_dir()
            .expect("Could not find home directory")
            .join(stripped)
    } else {
        PathBuf::from(path)
    }
}

/// Parse a command string into a Commands enum using clap
fn parse_command(input: &str) -> Result<Command> {
    // Handle exit command specially since it's not exposed in non-interactive mode
    if input.trim() == "exit" || input.trim() == "quit" {
        return Ok(Command::Exit);
    }

    // Create args for clap by adding program name at the beginning
    let mut args = vec!["breez-cli".to_string()];
    match shlex::split(input) {
        Some(split_args) => args.extend(split_args),
        None => return Err(anyhow!("Failed to parse input string: {input}")),
    }

    // Use clap to parse the command
    match Command::try_parse_from(args) {
        Ok(cmd) => Ok(cmd),
        Err(e) => Err(anyhow!("Command parsing error: {e}")),
    }
}

struct CliEventListener {}

#[async_trait::async_trait]
impl EventListener for CliEventListener {
    async fn on_event(&self, event: SdkEvent) {
        info!(
            "Event: {}",
            serde_json::to_string(&event)
                .unwrap_or_else(|_| "Failed to serialize event".to_string())
        );
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::arithmetic_side_effects
)]
async fn run_interactive_mode(
    data_dir: PathBuf,
    network: Network,
    server_mode: bool,
    spark_config: Option<SparkConfig>,
    chain_api: Option<(String, ChainApiType)>,
    account_number: Option<u32>,
    postgres_connection_string: Option<String>,
    mysql_connection_string: Option<String>,
    stable_balance_config: Option<StableBalanceConfig>,
    passkey_config: Option<PasskeyConfig>,
    lnurl_domain: Option<String>,
    real_time_sync_server_url: Option<String>,
    proxy: Option<ProxyConfig>,
) -> Result<()> {
    breez_sdk_spark::init_logging(Some(data_dir.to_string_lossy().into()), None, None)?;
    let persistence = CliPersistence {
        data_dir: data_dir.clone(),
    };
    let history_file = &persistence.history_file();

    let rl = &mut Editor::new()?;
    rl.set_helper(Some(CliHelper {
        hinter: HistoryHinter {},
    }));

    if rl.load_history(history_file).is_err() {
        info!("No history found");
    }

    fs::create_dir_all(&data_dir)?;

    let breez_api_key = std::env::var_os("BREEZ_API_KEY")
        .map(|var| var.into_string().expect("Expected valid API key string"));
    let mut config = if server_mode {
        println!("Server mode enabled. Run `sync` between operations.");
        default_server_config(network)
    } else {
        default_config(network)
    };
    config.api_key.clone_from(&breez_api_key);
    if spark_config.is_some() {
        config.spark_config = spark_config;
    }
    config.stable_balance_config = stable_balance_config;
    config.proxy.clone_from(&proxy);
    if lnurl_domain.is_some() {
        config.lnurl_domain = lnurl_domain;
    }
    if real_time_sync_server_url.is_some() {
        config.real_time_sync_server_url = real_time_sync_server_url;
    }
    // Cross-chain sends are opt-in by the caller and mainnet-only (enabling on
    // other networks fails config validation). Enable with default slippage so
    // `pay` can route cross-chain destinations.
    if network == Network::Mainnet {
        config.cross_chain_config = Some(CrossChainConfig::default());
    }

    let seed = if let Some(config) = passkey_config {
        let prf = config
            .provider
            .into_provider(&data_dir, config.rpid)
            .map_err(|e| anyhow!("PRF initialization failed: {e}"))?;
        passkey::resolve_passkey_seed(
            prf,
            breez_api_key.clone(),
            config.label,
            config.list_labels,
            config.store_label,
            proxy,
        )
        .await?
    } else {
        let mnemonic = persistence.get_or_create_mnemonic()?;
        Seed::Mnemonic {
            mnemonic: mnemonic.to_string(),
            passphrase: None,
        }
    };

    let mut sdk_builder = SdkBuilder::new(config, seed);
    if let Some((url, api_type)) = chain_api {
        sdk_builder = sdk_builder.with_rest_chain_service(url, api_type, None);
    }
    if let Some(connection_string) = postgres_connection_string {
        sdk_builder = sdk_builder.with_storage_backend(breez_sdk_spark::postgres_storage(
            default_postgres_storage_config(connection_string),
        )?);
    } else if let Some(connection_string) = mysql_connection_string {
        sdk_builder = sdk_builder.with_storage_backend(breez_sdk_spark::mysql_storage(
            default_mysql_storage_config(connection_string),
        )?);
    } else {
        sdk_builder = sdk_builder.with_default_storage(data_dir.to_string_lossy().to_string());
    }
    if let Some(account_number) = account_number {
        sdk_builder = sdk_builder.with_account_number(account_number);
    }
    // A partner token for testing fee attribution off mainnet, where none is
    // fetched with the API key.
    if let Ok(token) = std::env::var("BREEZ_PARTNER_JWT")
        && !token.is_empty()
    {
        sdk_builder = sdk_builder.with_partner_jwt(token);
    }

    let sdk = sdk_builder.build().await?;

    let listener = Box::new(CliEventListener {});
    sdk.add_event_listener(listener).await;

    let token_issuer = sdk.get_token_issuer();

    println!("Breez SDK CLI Interactive Mode");
    println!("Type 'help' for available commands or 'exit' to quit");

    let cli_prompt = match network {
        Network::Mainnet => "breez-spark-cli [mainnet]> ",
        Network::Regtest => "breez-spark-cli [regtest]> ",
        Network::Signet => "breez-spark-cli [signet]> ",
    };

    loop {
        let readline = rl.readline(cli_prompt);
        match readline {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }

                rl.add_history_entry(line.as_str())?;

                match parse_command(trimmed) {
                    Ok(command) => {
                        match Box::pin(execute_command(rl, command, &sdk, &token_issuer)).await {
                            Ok(continue_loop) => {
                                if !continue_loop {
                                    break;
                                }
                            }
                            Err(e) => {
                                println!("Error: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        println!("{e}");
                    }
                }
            }
            Err(ReadlineError::Interrupted) => {
                println!("CTRL-C");
                break;
            }
            Err(ReadlineError::Eof) => {
                println!("CTRL-D");
                break;
            }
            Err(err) => {
                println!("Error: {err:?}");
                break;
            }
        }
    }

    if let Err(e) = sdk.disconnect().await {
        error!("Failed to gracefully stop SDK: {:?}", e);
    }

    rl.save_history(history_file)?;

    println!("Goodbye!");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let cli = Cli::parse();
    let spark_config = cli
        .spark_config
        .as_deref()
        .map(load_spark_config)
        .transpose()?;
    let data_dir = expand_path(&cli.data_dir);
    fs::create_dir_all(&data_dir)?;

    let network = match cli.network.to_lowercase().as_str() {
        "regtest" => Network::Regtest,
        "mainnet" => Network::Mainnet,
        "signet" => Network::Signet,
        _ => {
            return Err(anyhow!(
                "Invalid network. Use 'regtest', 'signet', or 'mainnet'"
            ));
        }
    };
    let stable_balance_config = if cli.stable_balance_tokens.is_empty() {
        None
    } else {
        let tokens: Vec<StableBalanceToken> = cli
            .stable_balance_tokens
            .into_iter()
            .map(|s| {
                let (label, token_identifier) = s.split_once(':').unwrap_or_else(|| {
                    panic!("Invalid token format '{s}', expected LABEL:token_identifier")
                });
                StableBalanceToken {
                    label: label.to_string(),
                    token_identifier: token_identifier.to_string(),
                }
            })
            .collect();
        Some(StableBalanceConfig {
            tokens,
            default_active_label: cli.stable_balance_default_active_label,
            threshold_sats: cli.stable_balance_threshold,
            max_slippage_bps: None,
        })
    };

    let passkey_config = cli.passkey.map(|provider| PasskeyConfig {
        provider,
        label: cli.label,
        list_labels: cli.list_labels,
        store_label: cli.store_label,
        rpid: cli.rpid,
    });

    let proxy = cli
        .proxy
        .map(|address| parse_proxy(&address, cli.proxy_user, cli.proxy_password))
        .transpose()?;

    Box::pin(run_interactive_mode(
        data_dir,
        network,
        cli.server_mode,
        spark_config,
        cli.chain_api_url
            .map(|url| (url, cli.chain_api_type.unwrap_or(ChainApiType::Esplora))),
        cli.account_number,
        cli.postgres_connection_string,
        cli.mysql_connection_string,
        stable_balance_config,
        passkey_config,
        cli.lnurl_domain,
        cli.real_time_sync_server_url,
        proxy,
    ))
    .await?;

    Ok(())
}

#[cfg(test)]
mod parse_command_tests {
    use super::*;

    #[test]
    fn parses_chain_api_options() {
        let defaults = Cli::try_parse_from(["cli"]).unwrap();
        assert!(defaults.chain_api_url.is_none());
        assert!(defaults.chain_api_type.is_none());
        for value in ["esplora", "mempool-space"] {
            let cli = Cli::try_parse_from([
                "cli",
                "--chain-api-url",
                "https://chain.invalid/api",
                "--chain-api-type",
                value,
            ])
            .unwrap();
            assert_eq!(
                cli.chain_api_url.as_deref(),
                Some("https://chain.invalid/api")
            );
            assert!(matches!(
                (value, cli.chain_api_type),
                ("esplora", Some(ChainApiType::Esplora))
                    | ("mempool-space", Some(ChainApiType::MempoolSpace))
            ));
        }
    }

    #[test]
    fn rejects_invalid_chain_api_options() {
        assert!(Cli::try_parse_from(["cli", "--chain-api-type", "esplora"]).is_err());
        assert!(
            Cli::try_parse_from([
                "cli",
                "--chain-api-url",
                "https://chain.invalid/api",
                "--chain-api-type",
                "unknown",
            ])
            .is_err()
        );
    }

    #[test]
    fn exit_and_quit_are_special_cased() {
        assert!(matches!(parse_command("exit").unwrap(), Command::Exit));
        assert!(matches!(parse_command("quit").unwrap(), Command::Exit));
        assert!(matches!(parse_command("  exit  ").unwrap(), Command::Exit));
    }

    #[test]
    fn parses_a_command_line() {
        assert!(matches!(
            parse_command("get-info -e true").unwrap(),
            Command::GetInfo {
                ensure_synced: Some(true)
            }
        ));
    }

    #[test]
    fn splits_quoted_arguments() {
        let Command::Parse { input } = parse_command("parse \"two words\"").unwrap() else {
            panic!("expected Parse");
        };
        assert_eq!(input, "two words");
    }

    #[test]
    fn rejects_unbalanced_quotes() {
        let Err(err) = parse_command("parse \"unbalanced") else {
            panic!("expected parse failure");
        };
        assert!(err.to_string().contains("Failed to parse input string"));
    }

    #[test]
    fn wraps_clap_errors() {
        let Err(err) = parse_command("not-a-command") else {
            panic!("expected parse failure");
        };
        assert!(err.to_string().contains("Command parsing error"));
    }
}
