use super::{SdkError, parse_compressed_public_key, reject_reserved_namespace};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const COMPRESSED: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
const UNCOMPRESSED: &str = "0479be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f8179\
    8483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8";

#[test]
fn parse_compressed_public_key_round_trips() {
    let key = parse_compressed_public_key(COMPRESSED).unwrap();
    assert_eq!(key.to_string(), COMPRESSED);
}

#[test]
fn reject_reserved_namespace_refuses_lnurl_messages() {
    let messages = [
        lnurl_models::signed_message::register("lnurl.example.com", "alice", Some("d"), 1),
        lnurl_models::signed_message::unregister("lnurl.example.com", "alice", 1),
        lnurl_models::signed_message::recover("lnurl.example.com", COMPRESSED, 1),
        lnurl_models::signed_message::metadata("lnurl.example.com", COMPRESSED, 1),
        "BREEZ-LNURL:v2\nregister\n...".to_string(),
        "breez-lnurl:".to_string(),
        "breez-lnurl:v3 whatever comes next".to_string(),
    ];
    for message in messages {
        assert!(
            matches!(
                reject_reserved_namespace(&message),
                Err(SdkError::InvalidInput(_))
            ),
            "expected {message:?} to be refused"
        );
    }
}

#[test]
fn reject_reserved_namespace_refuses_rewards_endorsements() {
    for message in [
        "kind: rewards_endorsement\nversion: 1\naction: upsert\n...",
        "KIND: REWARDS_ENDORSEMENT\naction: delete",
        "kind: rewards_endorsement",
    ] {
        assert!(
            matches!(
                reject_reserved_namespace(message),
                Err(SdkError::InvalidInput(_))
            ),
            "expected {message:?} to be refused"
        );
    }
}

#[test]
fn reject_reserved_namespace_allows_everything_else() {
    for message in [
        "",
        "hello",
        "breez-lnur",
        "breez lnurl:v2",
        // Only a leading namespace authorizes anything.
        "please sign breez-lnurl:v2\nregister",
        "please sign kind: rewards_endorsement",
        "kind: rewards",
        // A multi-byte first character must not panic the prefix check.
        "🥖",
    ] {
        assert!(
            reject_reserved_namespace(message).is_ok(),
            "expected {message:?} to be allowed"
        );
    }
}

#[test]
fn parse_compressed_public_key_rejects_invalid() {
    for input in ["", "not-a-public-key", UNCOMPRESSED, &COMPRESSED[..64]] {
        assert!(
            matches!(
                parse_compressed_public_key(input),
                Err(SdkError::InvalidInput(_))
            ),
            "expected {input} to be rejected"
        );
    }
}
