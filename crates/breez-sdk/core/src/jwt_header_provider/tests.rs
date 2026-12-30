use super::*;

// --- jwt_exp ---

#[test]
fn test_jwt_exp_extracts_value() {
    assert_eq!(jwt_exp(&make_jwt(9_999_999_999)), Some(9_999_999_999));
}

#[test]
fn test_jwt_exp_missing_exp_field() {
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"user123"}"#);
    assert_eq!(jwt_exp(&format!("h.{payload}.s")), None);
}

#[test]
fn test_jwt_exp_invalid_json() {
    let payload = URL_SAFE_NO_PAD.encode("not json");
    assert_eq!(jwt_exp(&format!("h.{payload}.s")), None);
}

// --- is_jwt_expired ---

#[test]
fn test_is_jwt_expired_far_past() {
    assert!(is_jwt_expired(&make_jwt(0)));
}

#[test]
fn test_is_jwt_expired_far_future() {
    assert!(!is_jwt_expired(&make_jwt(u64::MAX / 2)));
}

#[test]
fn test_is_jwt_expired_within_grace_period() {
    // Will expire in 2 minutes, which is within the 5-minute grace window.
    let token = make_jwt(u64::from(now()) + 120);
    assert!(is_jwt_expired(&token));
}

#[test]
fn test_is_jwt_expired_malformed_token() {
    assert!(is_jwt_expired("not.a.jwt"));
    assert!(is_jwt_expired("onlyone"));
}

// --- is_past_serve_expiry ---

#[test]
fn test_is_past_serve_expiry_far_future() {
    // Well beyond the skew margin: servable.
    assert!(!is_past_serve_expiry(u64::from(now()) + 3600));
}

#[test]
fn test_is_past_serve_expiry_within_refresh_grace_still_served() {
    // Expires in 2 minutes: inside the 5-minute refresh lead but outside the
    // 30s serve margin, so it must still be served.
    assert!(!is_past_serve_expiry(u64::from(now()) + 120));
}

#[test]
fn test_is_past_serve_expiry_within_skew_margin() {
    // Expires in 10s: inside the 30s clock-skew margin, so stop serving.
    assert!(is_past_serve_expiry(u64::from(now()) + 10));
}

#[test]
fn test_is_past_serve_expiry_past_and_sentinel() {
    // Already past expiry, and the exp == 0 unparseable-token sentinel.
    assert!(is_past_serve_expiry(u64::from(now()).saturating_sub(60)));
    assert!(is_past_serve_expiry(0));
}

// --- backoff_duration ---

#[test]
fn test_backoff_grows_exponentially() {
    assert_eq!(backoff_duration(0), Duration::from_secs(1));
    assert_eq!(backoff_duration(1), Duration::from_secs(2));
    assert_eq!(backoff_duration(2), Duration::from_secs(4));
    assert_eq!(backoff_duration(8), Duration::from_secs(256));
}

#[test]
fn test_backoff_caps_at_max() {
    assert_eq!(
        backoff_duration(20),
        Duration::from_secs(JWT_BACKOFF_MAX_SECS)
    );
    assert_eq!(
        backoff_duration(u32::MAX),
        Duration::from_secs(JWT_BACKOFF_MAX_SECS)
    );
}
