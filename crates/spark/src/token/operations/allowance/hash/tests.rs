use macros::test_all;
use prost_types::Timestamp;

use super::{hash_create_statement, hash_delegated_spend, hash_revoke_statement};
use crate::operator::rpc::{
    spark::Network as ProtoNetwork,
    spark_token::{RevokeTokenAllowancePayload, TokenAllowancePayload},
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const OWNER: &str = "02ca75659458529755b77663f18282f4aa130313e098fac40deffb1208207a2ffe";
const SPENDER: &str = "033e40d72117ee89f7bda15d2b3d779843e6721e8e4c5078c192b50fb3782de2f5";
const RECIPIENT_1: &str = "0375a9121cd7c3684ca1941978cc0dc42ce316fddf70261643f17ba3eeca6d10f2";
const RECIPIENT_2: &str = "028c094a432d46a0ac95349d792c2e3730bd60c29188db716f56a99e39b95338b4";
const ALLOWANCE_ID: &str = "0123456789abcdef0123456789abcdef";
const TOKEN_ID: &str = "3e534a8d9798fe5e20516f9b1aa05f5d78d718ece893e8af89d678c3d88f2451";
const TIMESTAMP_MS: u64 = 1_747_337_980_820;
const EXPIRY_SECONDS: i64 = 2_000_000_000;
const CREATE_VECTOR: &str = "df52577d7fd9feda71cdd93ba54f96f19cb4bc009ec56148e95de083f9381f58";

fn bytes(value: &str) -> Vec<u8> {
    hex::decode(value).unwrap()
}

fn create_payload() -> TokenAllowancePayload {
    TokenAllowancePayload {
        version: 1,
        allowance_id: bytes(ALLOWANCE_ID),
        owner_public_key: bytes(OWNER),
        spender_public_key: bytes(SPENDER),
        token_identifier: bytes(TOKEN_ID),
        per_transaction_cap: 10_000u128.to_be_bytes().to_vec(),
        total_limit: 100_000u128.to_be_bytes().to_vec(),
        recipient_allowlist: vec![bytes(RECIPIENT_1), bytes(RECIPIENT_2)],
        expiry_time: Some(Timestamp {
            seconds: EXPIRY_SECONDS,
            nanos: 0,
        }),
        network: ProtoNetwork::Regtest as i32,
        owner_provided_timestamp: TIMESTAMP_MS,
        per_transaction_unlimited: false,
        total_unlimited: false,
    }
}

#[test_all]
fn create_statement_matches_known_vector() {
    let hash = hash_create_statement(&create_payload()).unwrap();
    assert_eq!(hex::encode(hash), CREATE_VECTOR);
}

#[test_all]
fn create_statement_ignores_allowlist_order() {
    let mut payload = create_payload();
    payload.recipient_allowlist.reverse();
    assert_eq!(
        hex::encode(hash_create_statement(&payload).unwrap()),
        CREATE_VECTOR
    );
}

#[test_all]
fn unlimited_create_statement_matches_known_vector() {
    let mut payload = create_payload();
    payload.per_transaction_unlimited = true;
    payload.total_unlimited = true;
    payload.per_transaction_cap = vec![0; 16];
    payload.total_limit = vec![0; 16];
    assert_eq!(
        hex::encode(hash_create_statement(&payload).unwrap()),
        "373edc3c0929cf645992a07994b3cbafa6e8b5e97f847d1eca1a2491b13eec9a"
    );
}

#[test_all]
fn revoke_statement_matches_known_vector() {
    let payload = RevokeTokenAllowancePayload {
        version: 1,
        allowance_id: bytes(ALLOWANCE_ID),
        owner_public_key: bytes(OWNER),
        owner_provided_timestamp: TIMESTAMP_MS,
    };
    assert_eq!(
        hex::encode(hash_revoke_statement(&payload).unwrap()),
        "e35cf0188bae34706871d27f8c87797aa00df737d63ff65191ef0e62d2afc256"
    );
}

#[test_all]
fn delegated_spend_matches_known_vector() {
    let partial_hash: Vec<u8> = (1u8..=32).collect();
    let allowance_id: Vec<u8> = (0xa0u8..=0xaf).collect();
    assert_eq!(
        hex::encode(hash_delegated_spend(&partial_hash, &allowance_id).unwrap()),
        "5e7bee8c8dc242ea27c415ce43c345d7b0b7688714a75092dc1760a32f371549"
    );
}

#[test_all]
fn statements_reject_wrong_lengths() {
    let mut payload = create_payload();
    payload.allowance_id = vec![0; 15];
    assert!(hash_create_statement(&payload).is_err());
    assert!(hash_delegated_spend(&[0; 31], &[0; 16]).is_err());
    assert!(hash_delegated_spend(&[0; 32], &[0; 15]).is_err());
}
