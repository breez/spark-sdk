use super::*;

#[derive(serde::Deserialize)]
struct OperatorsConfig {
    operators: Vec<OperatorSetting>,
}

#[test]
fn operators_are_read_from_config_and_replace_the_deployed_set() {
    let toml = r#"
[[operators]]
id = 0
identifier = "0000000000000000000000000000000000000000000000000000000000000001"
address = "https://127.0.0.1:8535"
identity_public_key = "03dfbdff4b6332c220f8fa2ba8ed496c698ceada563fa01b67d9983bfc5c95e763"

[[operators]]
id = 1
identifier = "0000000000000000000000000000000000000000000000000000000000000002"
address = "https://127.0.0.1:8536"
identity_public_key = "03e625e9768651c9be268e287245cc33f96a68ce9141b0b4769205db027ee8ed77"
"#;
    let parsed: OperatorsConfig = toml::from_str(toml).expect("operators parse from TOML");
    let config = operator_pool_config(spark::Network::Regtest, Some(parsed.operators))
        .expect("configured operators build a pool");
    let addresses: Vec<String> = config
        .get_all_operators()
        .map(|operator| operator.address.clone())
        .collect();
    assert_eq!(
        addresses,
        vec![
            "https://127.0.0.1:8535".to_string(),
            "https://127.0.0.1:8536".to_string()
        ],
        "the configured operators are used, not the deployed ones"
    );
}

#[test]
fn no_configured_operators_falls_back_to_the_deployed_set() {
    let configured = operator_pool_config(spark::Network::Mainnet, None)
        .expect("the deployed operators build a pool");
    let empty = operator_pool_config(spark::Network::Mainnet, Some(Vec::new()))
        .expect("an empty list is the same as none");
    assert_eq!(configured.get_all_operators().count(), 3);
    assert_eq!(empty.get_all_operators().count(), 3);
}
