use super::*;
use crate::Network;
use crate::signer::external_types::PublicKeyBytes;
use bitcoin::secp256k1::{Secp256k1, SecretKey};

// Unroutable base URL: the seeded path must not touch the network, so a real
// request would be a bug (and hang).
fn test_config(identity_public_key: Option<String>) -> TurnkeyConfig {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let pk = sk.public_key(&secp);
    TurnkeyConfig {
        base_url: Some("https://turnkey.invalid".to_string()),
        organization_id: "test-org".to_string(),
        api_public_key: hex::encode(pk.serialize()),
        api_private_key: hex::encode(sk.secret_bytes()),
        wallet_id: "test-wallet".to_string(),
        network: Network::Regtest,
        account_number: Some(0),
        identity_public_key,
        retry: None,
        max_rps: None,
        proxy: None,
    }
}

fn identity_pubkey() -> PublicKey {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[0x22; 32]).unwrap();
    sk.public_key(&secp)
}

#[test]
fn config_debug_redacts_api_private_key() {
    let config = test_config(None);
    let rendered = format!("{config:?}");
    assert!(!rendered.contains(&config.api_private_key), "{rendered}");
    assert!(rendered.contains(&config.api_public_key), "{rendered}");
}

#[tokio::test]
async fn signet_turnkey_signers_fail_before_contacting_turnkey() {
    for identity in [None, Some(hex::encode(identity_pubkey().serialize()))] {
        let mut config = test_config(identity);
        config.network = Network::Signet;
        assert!(matches!(
            create_turnkey_signer(config.clone()).await,
            Err(SignerError::Generic(message)) if message.contains("Signet")
        ));
        assert!(matches!(
            create_turnkey_signing_only_signer(config).await,
            Err(SignerError::Generic(message)) if message.contains("Signet")
        ));
    }
}

// A config carrying the identity pubkey builds the signing-only signer with
// no network (the base URL is unroutable), and the Spark signer serves that
// identity key from the seed.
#[tokio::test]
async fn seeded_identity_builds_signing_only_signer_offline() {
    let identity = identity_pubkey();
    let signers =
        create_turnkey_signing_only_signer(test_config(Some(hex::encode(identity.serialize()))))
            .await
            .unwrap();

    let served = signers
        .spark_signer
        .get_identity_public_key()
        .await
        .unwrap();
    assert_eq!(served, PublicKeyBytes::from_public_key(&identity));
}

// Same for the full signer: the seeded identity is served offline.
#[tokio::test]
async fn seeded_identity_builds_full_signer_offline() {
    let identity = identity_pubkey();
    let signers = create_turnkey_signer(test_config(Some(hex::encode(identity.serialize()))))
        .await
        .unwrap();

    let served = signers
        .spark_signer
        .get_identity_public_key()
        .await
        .unwrap();
    assert_eq!(served, PublicKeyBytes::from_public_key(&identity));
}

// A malformed identity pubkey fails fast at build rather than yielding a
// signer that would misbehave later.
#[tokio::test]
async fn invalid_identity_pubkey_is_rejected() {
    let result =
        create_turnkey_signing_only_signer(test_config(Some("not-a-key".to_string()))).await;
    assert!(result.is_err());
}
