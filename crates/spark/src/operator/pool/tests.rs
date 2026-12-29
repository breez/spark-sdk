use std::str::FromStr;

use super::*;

#[test]
fn test_deserialize_checks_the_coordinator_index() {
    let config = OperatorPoolConfig::new(
        0,
        vec![OperatorConfig {
            id: 0,
            identifier: Identifier::try_from(1u16).unwrap(),
            address: "http://127.0.0.1:1".to_string(),
            ca_cert: None,
            identity_public_key: PublicKey::from_str(
                "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
            )
            .unwrap(),
            user_agent: None,
        }],
    )
    .unwrap();
    let mut value = serde_json::to_value(config).unwrap();
    assert!(serde_json::from_value::<OperatorPoolConfig>(value.clone()).is_ok());

    value["coordinator_index"] = 1.into();
    assert!(serde_json::from_value::<OperatorPoolConfig>(value).is_err());
}
