use super::{address_domain, require_configured_domain};

/// Read from the address itself, so it names the domain the address is
/// actually registered on rather than whatever the SDK is configured with.
#[test]
fn the_domain_comes_from_the_cached_address() {
    assert_eq!(address_domain("alice@example.com").unwrap(), "example.com");
    // Lowercased to match what the server resolves and lowercases.
    assert_eq!(address_domain("alice@Example.COM").unwrap(), "example.com");
    // A username may itself contain '@' in principle, so the split takes
    // the last one.
    assert_eq!(address_domain("a@b@example.com").unwrap(), "example.com");
    assert!(address_domain("not-an-address").is_err());
}

/// Compared against the same normalization the signed message uses, so a
/// scheme, a mount path or a trailing slash on the configured value is not
/// a mismatch.
#[test]
fn a_configured_domain_matches_however_it_was_written() {
    for configured in [
        "example.com",
        "https://example.com",
        "https://example.com/",
        "https://example.com/lnurl",
        "https://user:pass@example.com",
        "https://EXAMPLE.com",
    ] {
        assert!(
            require_configured_domain(configured, "example.com", "the authorization").is_ok(),
            "{configured}"
        );
    }
}

/// Both domains are named, since the caller has to see which one this SDK
/// talks to before it can tell which side is stale.
#[test]
fn a_domain_that_is_not_the_configured_one_names_both() {
    let error = require_configured_domain(
        "https://example.com",
        "other.example.com",
        "the authorization",
    )
    .unwrap_err()
    .to_string();
    for expected in ["the authorization", "other.example.com", "example.com"] {
        assert!(error.contains(expected), "{error}");
    }
}
