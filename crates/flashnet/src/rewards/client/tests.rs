use std::str::FromStr;

use super::*;

const ENDORSER: &str = "02c137ce8f8344421652b48f327de036f41da00003912992dfd5d61b7d7c6d1976";
const TO: &str = "0257c86ea9ba12b11b24003aff7b546516dc31861b5b7b9ce5f96c9e3226d15e6d";

#[test]
fn upsert_payload_matches_the_canonical_template() {
    let payload = upsert_payload(
        &PublicKey::from_str(ENDORSER).unwrap(),
        &PublicKey::from_str(TO).unwrap(),
        2500,
        "01958d67-2d1a-7a8a-bf8a-5b0a947f8f11",
    );
    let expected = format!(
        "kind: rewards_endorsement\nversion: 1\naction: upsert\nendorser: \"{ENDORSER}\"\nto: \"{TO}\"\nratioBps: 2500\ntimestampNonce: \"01958d67-2d1a-7a8a-bf8a-5b0a947f8f11\""
    );
    assert_eq!(payload, expected);
}

#[test]
fn an_error_body_becomes_its_message_and_status() {
    let response = HttpResponse {
        status: 400,
        body: r#"{"error":"Nonce has already been used"}"#.to_string(),
        headers: HashMap::new(),
    };
    let err = parse_response::<Endorsements>(&response).unwrap_err();
    assert!(matches!(
        err,
        FlashnetError::Network { reason, code: Some(400) }
            if reason == "Nonce has already been used"
    ));
}
