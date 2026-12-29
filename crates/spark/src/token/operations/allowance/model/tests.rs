use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use macros::test_all;
use uuid::Uuid;

use super::{NewTokenAllowance, TokenAllowance, TokenAllowanceStatus};
use crate::{
    Network,
    operator::rpc::spark_token::{TokenAllowanceInfo, TokenAllowanceStatus as Proto},
    token::bech32m_encode_token_id,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const NOW_MS: u64 = 1_800_000_000_000;

fn key(fill: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[fill; 32]).unwrap(),
    )
}

fn request() -> NewTokenAllowance {
    NewTokenAllowance {
        spender_public_key: key(2),
        token_identifier: bech32m_encode_token_id(&[7; 32], Network::Regtest).unwrap(),
        max_per_payment: Some(5_000),
        max_total: None,
        expiry_time: NOW_MS / 1000 + 3600,
        allowed_recipients: vec![key(3)],
    }
}

#[test_all]
fn payload_encodes_limits_and_flags() {
    let payload = request()
        .to_payload(Uuid::now_v7(), key(1), Network::Regtest, NOW_MS)
        .unwrap();
    assert_eq!(
        payload.per_transaction_cap,
        5_000u128.to_be_bytes().to_vec()
    );
    assert!(!payload.per_transaction_unlimited);
    assert_eq!(payload.total_limit, vec![0; 16]);
    assert!(payload.total_unlimited);
    assert_eq!(payload.owner_provided_timestamp, NOW_MS);
    assert_eq!(
        payload.recipient_allowlist,
        vec![key(3).serialize().to_vec()]
    );
}

#[test_all]
fn payload_rejects_invalid_requests() {
    let owner = key(1);
    let id = Uuid::now_v7();
    let reject = |request: NewTokenAllowance| {
        assert!(
            request
                .to_payload(id, owner, Network::Regtest, NOW_MS)
                .is_err()
        );
    };
    reject(NewTokenAllowance {
        spender_public_key: owner,
        ..request()
    });
    reject(NewTokenAllowance {
        max_per_payment: Some(0),
        ..request()
    });
    reject(NewTokenAllowance {
        max_per_payment: Some(10),
        max_total: Some(5),
        ..request()
    });
    reject(NewTokenAllowance {
        expiry_time: NOW_MS / 1000,
        ..request()
    });
    reject(NewTokenAllowance {
        expiry_time: NOW_MS + 3_600_000,
        ..request()
    });
    reject(NewTokenAllowance {
        allowed_recipients: vec![owner],
        ..request()
    });
    reject(NewTokenAllowance {
        allowed_recipients: vec![key(3); 257],
        ..request()
    });
    reject(NewTokenAllowance {
        token_identifier: bech32m_encode_token_id(&[7; 32], Network::Mainnet).unwrap(),
        ..request()
    });
}

#[test_all]
fn record_converts_to_allowance() {
    let id = Uuid::now_v7();
    let payload = request()
        .to_payload(id, key(1), Network::Regtest, NOW_MS)
        .unwrap();
    let info = TokenAllowanceInfo {
        allowance_payload: Some(payload),
        spent_amount: vec![0x03, 0xe8],
        status: Proto::Revoked as i32,
        owner_signature: vec![],
        revoke_signature: vec![],
        owner_provided_revoke_timestamp: NOW_MS + 5_000,
        revoke_version: 1,
    };
    let allowance = TokenAllowance::from_info(&info, Network::Regtest, NOW_MS / 1000).unwrap();
    assert_eq!(allowance.id, id.to_string());
    assert_eq!(allowance.owner_public_key, key(1));
    assert_eq!(allowance.max_per_payment, Some(5_000));
    assert_eq!(allowance.max_total, None);
    assert_eq!(allowance.spent_amount, 1_000);
    assert_eq!(allowance.created_at, NOW_MS / 1000);
    assert_eq!(allowance.revoked_at, Some((NOW_MS + 5_000) / 1000));
    assert_eq!(allowance.status, TokenAllowanceStatus::Revoked);
}

#[test_all]
fn a_record_past_expiry_lists_as_expired() {
    let payload = request()
        .to_payload(Uuid::now_v7(), key(1), Network::Regtest, NOW_MS)
        .unwrap();
    let expiry = request().expiry_time;
    let listed = |status: Proto, now_secs: u64| {
        let info = TokenAllowanceInfo {
            allowance_payload: Some(payload.clone()),
            status: status as i32,
            ..Default::default()
        };
        TokenAllowance::from_info(&info, Network::Regtest, now_secs)
            .unwrap()
            .status
    };
    assert_eq!(
        listed(Proto::Active, expiry - 1),
        TokenAllowanceStatus::Active
    );
    assert_eq!(listed(Proto::Active, expiry), TokenAllowanceStatus::Expired);
    assert_eq!(
        listed(Proto::Exhausted, expiry - 1),
        TokenAllowanceStatus::Exhausted
    );
    assert_eq!(
        listed(Proto::Exhausted, expiry + 1),
        TokenAllowanceStatus::Expired
    );
    assert_eq!(
        listed(Proto::Revoked, expiry + 1),
        TokenAllowanceStatus::Revoked
    );
}
