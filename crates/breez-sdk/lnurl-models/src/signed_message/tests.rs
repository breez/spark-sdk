use super::*;

const DOMAIN: &str = "lnurl.example.com";
const ALICE: &str = "02a1633cafcc01ebfb6d78e39f687a1f0995c62fc95f51ead10a02ee0be551b5dc";
const BOB: &str = "0379be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

/// Byte-level vectors pinning the wire format. This is the protocol: a
/// refactor that changes them changes what every deployed server verifies,
/// so it is a wire break rather than a test to update.
#[test]
fn golden_vectors() {
    assert_eq!(
        register(DOMAIN, "alice", Some("Pay to alice"), 1_700_000_000),
        concat!(
            "breez-lnurl:v2\nregister\nlnurl.example.com\nalice\n",
            "0261d8b11c7eba9f71ccf5180df58416d3b2d19ba917caf57ba4bacead3ce2c2",
            "\n1700000000"
        )
    );
    assert_eq!(
        unregister(DOMAIN, "alice", 1_700_000_000),
        "breez-lnurl:v2\nunregister\nlnurl.example.com\nalice\n1700000000"
    );
    assert_eq!(
        recover(DOMAIN, ALICE, 1_700_000_000),
        format!("breez-lnurl:v2\nrecover\nlnurl.example.com\n{ALICE}\n1700000000")
    );
    assert_eq!(
        metadata(DOMAIN, ALICE, 1_700_000_000),
        format!("breez-lnurl:v2\nmetadata\nlnurl.example.com\n{ALICE}\n1700000000")
    );
    assert_eq!(
        available(DOMAIN, ALICE, "alice", 1_700_000_000),
        format!("breez-lnurl:v2\navailable\nlnurl.example.com\n{ALICE}\nalice\n1700000000")
    );
    assert_eq!(
        transfer_from(DOMAIN, "alice", ALICE, BOB, 1_700_000_000),
        format!(
            "breez-lnurl:v2\ntransfer-from\nlnurl.example.com\nalice\n{ALICE}\n{BOB}\n1700000000"
        )
    );
    assert_eq!(
        transfer_to(
            DOMAIN,
            "alice",
            ALICE,
            BOB,
            Some("Pay to alice"),
            1_700_000_000
        ),
        format!(
            "breez-lnurl:v2\ntransfer-to\nlnurl.example.com\nalice\n{ALICE}\n{BOB}\n\
             0261d8b11c7eba9f71ccf5180df58416d3b2d19ba917caf57ba4bacead3ce2c2\n1700000000"
        )
    );
    assert_eq!(
        register(DOMAIN, "alice", None, 1_700_000_000),
        "breez-lnurl:v2\nregister\nlnurl.example.com\nalice\n\n1700000000"
    );
    assert_eq!(
        transfer_to(DOMAIN, "alice", ALICE, BOB, None, 1_700_000_000),
        format!(
            "breez-lnurl:v2\ntransfer-to\nlnurl.example.com\nalice\n{ALICE}\n{BOB}\n\n1700000000"
        )
    );
}

#[test]
fn description_hash_is_lowercase_sha256_hex() {
    assert_eq!(
        description_hash(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        description_hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

/// The description enters hashed, so a description carrying the separator
/// cannot shift the fields that follow it.
#[test]
fn a_description_containing_the_separator_stays_one_field() {
    let sneaky = "x\n1700000000";
    let message = register(DOMAIN, "alice", Some(sneaky), 1_700_000_000);
    assert_eq!(message.matches(SEPARATOR).count(), 5);
    assert!(!message.contains(sneaky));
}

/// No description and an empty description are different messages.
#[test]
fn no_description_and_an_empty_one_are_different_messages() {
    assert_ne!(
        register(DOMAIN, "alice", None, 1),
        register(DOMAIN, "alice", Some(""), 1)
    );
    assert_ne!(
        transfer_to(DOMAIN, "alice", ALICE, BOB, None, 1),
        transfer_to(DOMAIN, "alice", ALICE, BOB, Some(""), 1)
    );
}

/// Every message leads with the version field, so a future version is
/// distinguishable from this one at the first byte rather than by parsing.
#[test]
fn every_message_leads_with_the_version() {
    for message in [
        register(DOMAIN, "alice", Some("d"), 1),
        unregister(DOMAIN, "alice", 1),
        recover(DOMAIN, ALICE, 1),
        metadata(DOMAIN, ALICE, 1),
        available(DOMAIN, ALICE, "alice", 1),
        transfer_from(DOMAIN, "alice", ALICE, BOB, 1),
        transfer_to(DOMAIN, "alice", ALICE, BOB, Some("d"), 1),
    ] {
        assert!(message.starts_with(VERSION), "{message}");
    }
}

/// The guard in the SDK's public signing API keys off the namespace, not the
/// version, so every version has to sit inside it.
#[test]
fn the_version_sits_in_the_reserved_namespace() {
    assert!(VERSION.starts_with(RESERVED_NAMESPACE));
}

/// Distinct routes over the same tuple build distinct messages, so a
/// signature is only ever valid for the route it was made for.
#[test]
fn routes_over_the_same_tuple_build_distinct_messages() {
    let messages = [
        recover(DOMAIN, ALICE, 1),
        metadata(DOMAIN, ALICE, 1),
        available(DOMAIN, ALICE, ALICE, 1),
        unregister(DOMAIN, ALICE, 1),
        transfer_from(DOMAIN, "alice", ALICE, BOB, 1),
        transfer_to(DOMAIN, "alice", ALICE, BOB, Some("d"), 1),
        // The reversed pair is a different transfer, not the same one.
        transfer_from(DOMAIN, "alice", BOB, ALICE, 1),
    ];
    for (i, a) in messages.iter().enumerate() {
        for b in &messages[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

/// A domain is one field, so no username can be crafted to make a message
/// for one domain read as a message for another.
#[test]
fn a_username_cannot_impersonate_another_domain() {
    assert_ne!(
        unregister("a.com", "alice", 1),
        unregister("b.com", "alice", 1)
    );
    assert_ne!(
        unregister("a.com", "x", 1),
        unregister("a.com\nx", "alice", 1),
    );
}
