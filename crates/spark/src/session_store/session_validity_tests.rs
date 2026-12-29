use super::*;
use macros::test_all;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn session(expiration: u64) -> Session {
    Session {
        token: "token".to_string(),
        expiration,
        refresh_token: None,
        refresh_token_expiration: None,
    }
}

fn session_with_refresh(refresh_token_expiration: Option<u64>) -> Session {
    Session {
        token: "token".to_string(),
        expiration: 0,
        refresh_token: Some("refresh".to_string()),
        refresh_token_expiration,
    }
}

#[test_all]
fn expired_token_is_invalid() {
    assert!(!session(now_secs().saturating_sub(10)).has_valid_token());
}

#[test_all]
fn token_expiring_within_margin_is_invalid() {
    assert!(!session(now_secs() + EXPIRY_MARGIN_SECS / 2).has_valid_token());
}

#[test_all]
fn token_outliving_margin_is_valid() {
    assert!(session(now_secs() + EXPIRY_MARGIN_SECS + 60).has_valid_token());
}

#[test_all]
fn refresh_token_outliving_margin_is_valid() {
    let session = session_with_refresh(Some(now_secs() + EXPIRY_MARGIN_SECS + 60));
    assert!(session.has_valid_refresh_token());
}

#[test_all]
fn expired_refresh_token_is_invalid() {
    let session = session_with_refresh(Some(now_secs().saturating_sub(10)));
    assert!(!session.has_valid_refresh_token());
}

#[test_all]
fn refresh_token_without_expiration_is_invalid() {
    assert!(!session_with_refresh(None).has_valid_refresh_token());
}

#[test_all]
fn session_without_refresh_token_has_no_valid_refresh_token() {
    assert!(!session(now_secs() + 3600).has_valid_refresh_token());
}
