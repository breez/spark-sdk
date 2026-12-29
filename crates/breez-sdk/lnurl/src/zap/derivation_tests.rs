use super::derive_user_nostr_keys;
use nostr::{EventBuilder, JsonUtil, Keys, Kind};

const OWNER_A: &str = "02a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const OWNER_B: &str = "03f0e1d2c3b4a5968778695a4b3c2d1e0f9a8b7c6d5e4f30211203f4e5d6c7b8a9";

fn server_keys() -> Keys {
    Keys::parse("0000000000000000000000000000000000000000000000000000000000000042").unwrap()
}

#[test]
fn derivation_is_deterministic_and_owner_specific() {
    let server = server_keys();
    let a = derive_user_nostr_keys(&server, OWNER_A).unwrap();

    assert_eq!(
        a.public_key,
        derive_user_nostr_keys(&server, OWNER_A).unwrap().public_key,
        "the advertised key must not change between calls"
    );
    assert_eq!(
        a.public_key,
        derive_user_nostr_keys(&server, &OWNER_A.to_uppercase())
            .unwrap()
            .public_key,
        "pubkey spelling must not produce a second identity for one user"
    );
    assert_ne!(
        a.public_key,
        derive_user_nostr_keys(&server, OWNER_B).unwrap().public_key,
        "two users sharing a key would make receipts interchangeable"
    );
    assert_ne!(
        a.public_key, server.public_key,
        "the server key must not sign receipts directly"
    );
}

#[test]
fn derivation_changes_with_the_server_key() {
    let other_server =
        Keys::parse("0000000000000000000000000000000000000000000000000000000000000043").unwrap();
    assert_ne!(
        derive_user_nostr_keys(&server_keys(), OWNER_A)
            .unwrap()
            .public_key,
        derive_user_nostr_keys(&other_server, OWNER_A)
            .unwrap()
            .public_key
    );
}

/// A receipt signed for one user does not validate against the key another
/// user advertises, whichever recipient the request names.
#[test]
fn receipt_from_one_invoice_does_not_validate_for_another_user() {
    let server = server_keys();
    let sender = Keys::generate();
    let zap_request = EventBuilder::new(Kind::ZapRequest, "")
        .sign_with_keys(&sender)
        .unwrap();

    let receipt = EventBuilder::zap_receipt("lnbc1", Some("preimage".to_string()), &zap_request)
        .sign_with_keys(&derive_user_nostr_keys(&server, OWNER_A).unwrap())
        .unwrap();

    assert!(receipt.verify().is_ok());
    assert_ne!(
        receipt.pubkey,
        derive_user_nostr_keys(&server, OWNER_B).unwrap().public_key,
        "receipt minted through user A validates against user B's advertised key"
    );
    assert_eq!(
        receipt.pubkey,
        derive_user_nostr_keys(&server, OWNER_A).unwrap().public_key
    );
    assert!(!receipt.as_json().is_empty());
}
