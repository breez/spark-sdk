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
