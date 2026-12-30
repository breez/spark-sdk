use super::*;

#[test]
fn default_server_config_disables_background_tasks() {
    for network in [Network::Mainnet, Network::Regtest, Network::Signet] {
        let cfg = default_server_config(network);
        assert!(!cfg.background_tasks_enabled);
        assert!(cfg.real_time_sync_server_url.is_none());
        assert!(!cfg.leaf_optimization_config.auto_enabled);
        assert!(!cfg.token_optimization_config.auto_enabled);
    }
}

#[test]
fn default_config_enables_background_tasks() {
    assert!(default_config(Network::Mainnet).background_tasks_enabled);
    assert!(default_config(Network::Regtest).background_tasks_enabled);
    assert!(default_config(Network::Signet).background_tasks_enabled);
}

/// The shape a local environment writes, which a wallet loads as it is.
#[test]
fn parse_spark_config_reads_an_environments_file() {
    let json = r#"{
          "coordinator_identifier": "01",
          "threshold": 2,
          "signing_operators": [
            {
              "id": 0,
              "identifier": "01",
              "address": "http://127.0.0.1:8535",
              "identity_public_key": "02aa"
            }
          ],
          "ssp_config": {
            "base_url": "http://127.0.0.1:59049",
            "identity_public_key": "03bb",
            "schema_endpoint": "graphql/spark/rc"
          },
          "expected_withdraw_bond_sats": 10000,
          "expected_withdraw_relative_block_locktime": 1000
        }"#;

    let config = parse_spark_config(json.to_string()).unwrap();

    assert_eq!(config.threshold, 2);
    assert_eq!(config.signing_operators.len(), 1);
    assert_eq!(config.signing_operators[0].address, "http://127.0.0.1:8535");
    assert_eq!(config.ssp_config.base_url, "http://127.0.0.1:59049");
    // Absent from the file, and not required of it.
    assert!(config.signing_operators[0].ca_cert_pem.is_none());
    assert!(config.max_token_transaction_inputs.is_none());
}

#[test]
fn parse_spark_config_rejects_what_is_not_one() {
    assert!(parse_spark_config("{}".to_string()).is_err());
}

fn status_response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        body: body.to_string(),
        headers: std::collections::HashMap::new(),
    }
}

#[test]
fn spark_status_error_response_is_a_network_error() {
    let response = status_response(500, r#"{"message":"Error reading status data"}"#);

    let err = parse_spark_status(&response).unwrap_err();

    assert!(
        matches!(&err, SdkError::NetworkError(m) if m.contains("500")),
        "{err:?}"
    );
}

#[test]
fn spark_status_is_the_worst_of_the_operators_and_ssp() {
    let response = status_response(
        200,
        r#"{
              "services": [
                {"name": "Spark Operators", "status": "operational"},
                {"name": "SSP", "status": "degraded"},
                {"name": "Website", "status": "major"}
              ],
              "lastUpdated": "2026-06-18T00:35:17.229Z"
            }"#,
    );

    let status = parse_spark_status(&response).unwrap();

    assert_eq!(status.status, crate::ServiceStatus::Degraded);
    assert_eq!(status.last_updated, 1_781_742_917);
}

#[test]
fn spark_status_is_unknown_only_when_no_service_reports_a_problem() {
    use crate::ServiceStatus;

    let overall = |operators: &str, ssp: &str| {
        let body = serde_json::json!({
            "services": [
                {"name": "Spark Operators", "status": operators},
                {"name": "SSP", "status": ssp},
            ],
            "lastUpdated": "2026-06-18T00:35:17.229Z",
        });
        parse_spark_status(&status_response(200, &body.to_string()))
            .unwrap()
            .status
    };

    for (other, expected) in [
        ("operational", ServiceStatus::Unknown),
        ("degraded", ServiceStatus::Degraded),
        ("partial", ServiceStatus::Partial),
        ("major", ServiceStatus::Major),
        ("maintenance", ServiceStatus::Unknown),
    ] {
        assert_eq!(overall(other, "maintenance"), expected, "{other} operators");
        assert_eq!(overall("maintenance", other), expected, "{other} SSP");
    }
}

#[test]
fn spark_status_is_unknown_when_neither_service_is_listed() {
    let response = status_response(
        200,
        r#"{
              "services": [{"name": "Website", "status": "operational"}],
              "lastUpdated": "2026-06-18T00:35:17.229Z"
            }"#,
    );

    let status = parse_spark_status(&response).unwrap();

    assert_eq!(status.status, crate::ServiceStatus::Unknown);
}

/// Whether an impl block's body declares a public method taking `self`.
fn has_public_method(body: &[&str]) -> bool {
    let next_lines = body.iter().skip(1).map(Some).chain(std::iter::once(None));
    body.iter().zip(next_lines).any(|(line, next)| {
        let Some(signature) = line.strip_prefix("    pub ") else {
            return false;
        };
        if !signature.starts_with("fn ") && !signature.starts_with("async fn ") {
            return false;
        }
        // The receiver is on the signature's first line or right after it.
        line.contains("self") || next.is_some_and(|next| next.contains("self"))
    })
}

fn rust_files(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// Public `BreezSdk` methods log in their instance's span only through
/// `#[macros::instance_span]` on their impl block, which is easy to forget
/// on a new one.
#[test]
fn impl_blocks_with_public_methods_have_an_instance_span() {
    let mut files = Vec::new();
    rust_files(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut missing = Vec::new();
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = source.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !line.starts_with("impl BreezSdk") {
                continue;
            }
            let body: Vec<&str> = lines[i..]
                .iter()
                .skip(1)
                .copied()
                .take_while(|l| *l != "}")
                .collect();
            if !has_public_method(&body) {
                continue;
            }
            let has_attribute = lines[..i]
                .iter()
                .rev()
                .take_while(|l| l.starts_with("#[") || l.starts_with("///"))
                .any(|l| *l == "#[macros::instance_span]");
            if !has_attribute {
                missing.push(format!("{}:{}", path.display(), i.saturating_add(1)));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "impl blocks missing #[macros::instance_span]: {missing:?}"
    );
}
