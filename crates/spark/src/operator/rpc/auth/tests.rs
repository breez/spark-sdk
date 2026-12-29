use macros::test_all;

use super::*;

fn timestamp(seconds: i64) -> prost_types::Timestamp {
    prost_types::Timestamp { seconds, nanos: 0 }
}

#[test_all]
fn attempt_id_is_a_uuid_derived_from_the_token() {
    let id = refresh_attempt_id("token-a");
    assert_eq!(id, refresh_attempt_id("token-a"));
    assert_ne!(id, refresh_attempt_id("token-b"));
    assert!(uuid::Uuid::parse_str(&id).is_ok());
}

#[test_all]
fn refresh_token_with_expiration_is_a_credential() {
    assert_eq!(
        refresh_credential("refresh".to_string(), Some(timestamp(100))),
        (Some("refresh".to_string()), Some(100))
    );
}

#[test_all]
fn empty_refresh_token_is_no_credential() {
    assert_eq!(
        refresh_credential(String::new(), Some(timestamp(100))),
        (None, None)
    );
}

#[test_all]
fn refresh_token_without_expiration_is_no_credential() {
    assert_eq!(
        refresh_credential("refresh".to_string(), None),
        (None, None)
    );
}

#[test_all]
fn negative_expiration_is_no_credential() {
    assert_eq!(
        refresh_credential("refresh".to_string(), Some(timestamp(-1))),
        (None, None)
    );
}

#[test_all]
fn refreshed_session_carries_rotated_token() {
    let session = session_from_refresh(RefreshSessionResponse {
        session_token: "session".to_string(),
        expiration: Some(timestamp(200)),
        refresh_token: "rotated".to_string(),
        refresh_token_expiration: Some(timestamp(300)),
    })
    .unwrap();
    assert_eq!(session.token, "session");
    assert_eq!(session.expiration, 200);
    assert_eq!(session.refresh_token.as_deref(), Some("rotated"));
    assert_eq!(session.refresh_token_expiration, Some(300));
}

#[test_all]
fn refreshed_session_without_expiration_is_rejected() {
    assert!(
        session_from_refresh(RefreshSessionResponse {
            session_token: "session".to_string(),
            expiration: None,
            refresh_token: "rotated".to_string(),
            refresh_token_expiration: Some(timestamp(300)),
        })
        .is_err()
    );
}

#[test_all]
fn only_transient_codes_are_retried() {
    assert!(is_transient(tonic::Code::Unavailable));
    assert!(is_transient(tonic::Code::Unknown));
    assert!(is_transient(tonic::Code::Internal));
    assert!(!is_transient(tonic::Code::Unauthenticated));
    assert!(!is_transient(tonic::Code::Unimplemented));
    assert!(!is_transient(tonic::Code::DeadlineExceeded));
}
