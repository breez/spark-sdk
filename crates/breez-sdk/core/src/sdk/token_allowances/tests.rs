use std::str::FromStr;

use platform_utils::time::SystemTime;
use spark_wallet::{
    PreparedTokenPull, PublicKey, PullReceiver, TokenInputs, TokenTransaction,
    TokenTransactionStatus, TokenTransferInput,
};

use super::{
    address_of, decode_prepare_response, decode_pull_context, encode_pull_context, pending_pull,
    prepare_response_from,
};
use crate::{Network, PaymentStatus, PreparePullPaymentResponse, error::SdkError};

pub(crate) const OTHER_KEY: &str =
    "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

pub(crate) fn other_address() -> String {
    address_of(PublicKey::from_str(OTHER_KEY).unwrap(), Network::Regtest).unwrap()
}

pub(crate) fn sample_pull() -> PreparedTokenPull {
    let key =
        PublicKey::from_str("02ca75659458529755b77663f18282f4aa130313e098fac40deffb1208207a2ffe")
            .unwrap();
    PreparedTokenPull {
        allowance_id: uuid::Uuid::now_v7().to_string(),
        payer_public_key: key,
        token_identifier: "btknrt1example".to_string(),
        receivers: vec![PullReceiver {
            receiver_public_key: key,
            amount: 42,
        }],
        partial_token_transaction_bytes: vec![1, 2, 3],
        partial_token_transaction_hash: vec![7; 32],
        created_timestamp: SystemTime::now(),
        allowance_expiry_time: 4_102_444_800,
    }
}

#[test]
fn pull_context_round_trips() {
    let pull = sample_pull();
    let decoded = decode_pull_context(&encode_pull_context(&pull).unwrap()).unwrap();
    assert_eq!(decoded.allowance_id, pull.allowance_id);
    assert_eq!(
        decoded.partial_token_transaction_hash,
        pull.partial_token_transaction_hash
    );
}

#[test]
fn prepare_response_reports_total_and_window() {
    let pull = sample_pull();
    let response = prepare_response_from(&pull, Network::Regtest).unwrap();
    assert_eq!(response.amount, 42);
    assert_eq!(response.allowance_id, pull.allowance_id);
    assert_eq!(response.expiry_time, pull.expiry_time());
    let address = address_of(pull.receivers[0].receiver_public_key, Network::Regtest).unwrap();
    assert!(address.starts_with("sparkrt1"));
    assert_eq!(response.receivers[0].receiver_address, Some(address));
}

#[test]
fn prepare_response_reports_an_earlier_allowance_expiry() {
    let pull = PreparedTokenPull {
        allowance_expiry_time: 1_000,
        ..sample_pull()
    };
    assert_eq!(
        prepare_response_from(&pull, Network::Regtest)
            .unwrap()
            .expiry_time,
        1_000
    );
}

#[test]
fn rejects_garbage_context() {
    assert!(decode_pull_context(b"not json").is_err());
}

#[test]
fn a_pull_that_is_not_final_is_pending() {
    let pull = |status| TokenTransaction {
        hash: "pull".to_string(),
        inputs: TokenInputs::Transfer(TokenTransferInput {
            outputs_to_spend: vec![],
        }),
        outputs: vec![],
        status,
        created_timestamp: SystemTime::now(),
        fulfilled_invoices: vec![],
    };
    for status in [
        TokenTransactionStatus::Unknown,
        TokenTransactionStatus::Signed,
        TokenTransactionStatus::Revealed,
    ] {
        let response = pending_pull(&pull(status)).unwrap();
        assert_eq!(response.tx_hash, "pull");
        assert_eq!(response.status, PaymentStatus::Pending);
        assert!(response.payment.is_none());
    }
    assert!(pending_pull(&pull(TokenTransactionStatus::Finalized)).is_none());
}

#[test]
fn accepts_an_unchanged_prepare_response() {
    let pull = sample_pull();
    let response = prepare_response_from(&pull, Network::Regtest).unwrap();
    let decoded = decode_prepare_response(&response, Network::Regtest).unwrap();
    assert_eq!(decoded.allowance_id, pull.allowance_id);
    assert_eq!(decoded.receivers, pull.receivers);
    assert!(matches!(
        decode_prepare_response(&response, Network::Mainnet),
        Err(SdkError::InvalidInput(_))
    ));
}

#[test]
fn refuses_a_prepare_response_edited_after_prepare() {
    let mut pull = sample_pull();
    pull.receivers.push(PullReceiver {
        receiver_public_key: PublicKey::from_str(OTHER_KEY).unwrap(),
        amount: 8,
    });
    let original = prepare_response_from(&pull, Network::Regtest).unwrap();
    let edits: [fn(&mut PreparePullPaymentResponse); 10] = [
        |r| r.payer_address = other_address(),
        |r| r.token_identifier = "btknrt1other".to_string(),
        |r| r.receivers[0].receiver_address = Some(other_address()),
        |r| r.receivers[0].receiver_address = None,
        |r| r.receivers[0].amount += 1,
        |r| r.receivers.swap(0, 1),
        |r| r.receivers.truncate(1),
        |r| r.amount += 1,
        |r| r.allowance_id = uuid::Uuid::now_v7().to_string(),
        |r| r.expiry_time += 1,
    ];
    for edit in edits {
        let mut response = original.clone();
        edit(&mut response);
        assert!(matches!(
            decode_prepare_response(&response, Network::Regtest),
            Err(SdkError::InvalidInput(_))
        ));
    }
}
