use super::*;

#[test]
fn debug_redacts_seeds() {
    let secret = vec![0xab; 32];
    let wallet = Wallet {
        seed: Seed::Entropy(secret.clone()),
        label: "Default".to_string(),
    };
    let derived = DeriveSeedsOutput {
        seeds: vec![secret.clone()],
        credential_id: None,
        user_id: None,
    };
    let created = CreatePasskeyOutput {
        credential: PasskeyCredential::from_assertion(vec![1], None),
        seeds: Some(vec![secret]),
    };
    for rendered in [
        format!("{wallet:?}"),
        format!("{derived:?}"),
        format!("{created:?}"),
    ] {
        assert!(!rendered.contains("171"), "{rendered}");
    }
}
