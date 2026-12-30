use std::{collections::HashMap, time::Duration};

use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use macros::test_all;
use platform_utils::time::{SystemTime, UNIX_EPOCH};
use prost::Message as _;
use tonic::{Code, Status};
use tonic_types::{ErrorDetails, StatusExt};
use uuid::Uuid;

use super::{
    PULL_VALIDITY_SECONDS, PreparedTokenPull, PullBuildParams, PullReceiver, build_pull,
    check_pull_against_allowance, choose_pull_allowance, classify_pull_error, pull_candidates,
    pull_transaction, validate_pull_receivers,
};
use crate::{
    Network,
    operator::rpc::{
        OperatorRpcError,
        spark_token::{
            BroadcastTransactionResponse, CommitStatus, FinalTokenOutput, FinalTokenTransaction,
            PartialTokenOutput, PartialTokenTransaction, TokenAllowanceInfo, TokenAllowancePayload,
            TokenAllowanceStatus as Proto, TokenOutputToSpend, TokenTransferInput,
            final_token_transaction,
        },
    },
    services::{ServiceError, TokenInputs, TokenTransaction, TokenTransactionStatus},
    token::{
        DEFAULT_MAX_TOKEN_TX_INPUTS, MAX_TOKEN_TX_OUTPUTS, TokenAllowance, TokenAllowanceFailure,
        TokenAllowanceStatus, TokenOutput, TokenOutputWithPrevOut, TokensConfig,
        bech32m_encode_token_id,
    },
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn key(fill: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[fill; 32]).unwrap(),
    )
}

fn token_id() -> String {
    bech32m_encode_token_id(&[7; 32], Network::Regtest).unwrap()
}

fn output(owner: PublicKey, amount: u128, vout: u32) -> TokenOutputWithPrevOut {
    TokenOutputWithPrevOut {
        output: TokenOutput {
            owner_public_key: owner,
            revocation_commitment: String::new(),
            withdraw_bond_sats: 10_000,
            withdraw_relative_block_locktime: 1_000,
            token_public_key: None,
            token_identifier: token_id(),
            token_amount: amount,
        },
        prev_tx_hash: "ab".repeat(32),
        prev_tx_vout: vout,
    }
}

#[test_all]
fn a_pull_prefers_outputs_that_are_not_being_spent() {
    let free = vec![output(key(1), 60, 0), output(key(1), 50, 1)];
    let pending = vec![output(key(1), 10, 2)];
    assert_eq!(pull_candidates(free.clone(), pending.clone(), 100), free);
    assert_eq!(
        pull_candidates(free.clone(), pending.clone(), 120),
        [free, pending].concat()
    );
}

fn allowance() -> TokenAllowance {
    TokenAllowance {
        id: Uuid::now_v7().to_string(),
        owner_public_key: key(1),
        spender_public_key: key(2),
        token_identifier: token_id(),
        max_per_payment: Some(500),
        max_total: Some(1_000),
        spent_amount: 0,
        allowed_recipients: vec![],
        expiry_time: 2_000_000_000,
        created_at: 1_700_000_000,
        revoked_at: None,
        status: TokenAllowanceStatus::Active,
    }
}

#[expect(clippy::needless_pass_by_value)]
fn failure(error: ServiceError) -> Option<TokenAllowanceFailure> {
    match error {
        ServiceError::TokenAllowance { failure, .. } => Some(failure),
        _ => None,
    }
}

#[test_all]
fn builds_pull_with_change_to_payer() {
    let payer = key(1);
    let receiver = key(3);
    let prepared = build_pull(PullBuildParams {
        allowance_id: Uuid::now_v7().to_string(),
        allowance_expiry_time: 2_000_000_000,
        payer,
        token_identifier: &token_id(),
        receivers: vec![PullReceiver {
            receiver_public_key: receiver,
            amount: 100,
        }],
        selected: vec![output(payer, 250, 0)],
        network: Network::Regtest,
        operator_identity_public_keys: vec![
            key(4).serialize().to_vec(),
            key(5).serialize().to_vec(),
        ],
        tokens_config: &TokensConfig {
            expected_withdraw_bond_sats: 10_000,
            expected_withdraw_relative_block_locktime: 1_000,
            transaction_validity_duration_seconds: 180,
            max_tx_inputs: DEFAULT_MAX_TOKEN_TX_INPUTS,
        },
        now: SystemTime::now(),
    })
    .unwrap();

    let partial =
        PartialTokenTransaction::decode(prepared.partial_token_transaction_bytes.as_slice())
            .unwrap();
    let owners: Vec<Vec<u8>> = partial
        .partial_token_outputs
        .iter()
        .map(|o| o.owner_public_key.clone())
        .collect();
    assert_eq!(
        owners,
        vec![receiver.serialize().to_vec(), payer.serialize().to_vec()]
    );
    assert_eq!(
        partial
            .token_transaction_metadata
            .unwrap()
            .validity_duration_seconds,
        PULL_VALIDITY_SECONDS
    );
    assert_eq!(prepared.total(), 100);
    assert_eq!(prepared.spend_digest().unwrap().len(), 32);
}

#[test_all]
fn a_pull_expires_with_its_window_or_its_allowance() {
    let pull = |allowance_expiry_time| PreparedTokenPull {
        allowance_id: Uuid::now_v7().to_string(),
        payer_public_key: key(1),
        token_identifier: token_id(),
        receivers: vec![],
        partial_token_transaction_bytes: vec![],
        partial_token_transaction_hash: vec![],
        created_timestamp: UNIX_EPOCH + Duration::from_secs(1_000),
        allowance_expiry_time,
    };
    assert_eq!(pull(2_000).expiry_time(), 1_000 + PULL_VALIDITY_SECONDS);
    assert_eq!(pull(1_100).expiry_time(), 1_100);
}

#[test_all]
fn rejects_bad_receivers() {
    let payer = key(1);
    let receiver = |fill: u8, amount: u128| PullReceiver {
        receiver_public_key: key(fill),
        amount,
    };
    assert!(validate_pull_receivers(&[], payer).is_err());
    assert!(validate_pull_receivers(&[receiver(3, 0)], payer).is_err());
    assert!(validate_pull_receivers(&[receiver(1, 10)], payer).is_err());
    assert!(validate_pull_receivers(&[receiver(3, 10), receiver(3, 5)], payer).is_err());
    assert!(validate_pull_receivers(&[receiver(3, 10), receiver(4, 5)], payer).is_ok());
}

#[test_all]
fn caps_receivers_to_leave_room_for_change() {
    let payer = key(1);
    let receivers = |count: u32| {
        (0..count)
            .map(|index| {
                let mut secret = [7; 32];
                secret[28..].copy_from_slice(&index.to_be_bytes());
                PullReceiver {
                    receiver_public_key: PublicKey::from_secret_key(
                        &Secp256k1::new(),
                        &SecretKey::from_slice(&secret).unwrap(),
                    ),
                    amount: 1,
                }
            })
            .collect::<Vec<_>>()
    };
    let cap = u32::try_from(MAX_TOKEN_TX_OUTPUTS - 1).unwrap();
    assert!(validate_pull_receivers(&receivers(cap), payer).is_ok());
    assert!(matches!(
        validate_pull_receivers(&receivers(cap + 1), payer),
        Err(ServiceError::InvalidInput(_))
    ));
}

#[test_all]
fn checks_pull_against_allowance() {
    let to = |fill: u8, amount: u128| {
        vec![PullReceiver {
            receiver_public_key: key(fill),
            amount,
        }]
    };
    assert!(check_pull_against_allowance(&allowance(), &to(3, 500), 1_800_000_000).is_ok());
    assert_eq!(
        failure(
            check_pull_against_allowance(&allowance(), &to(3, 501), 1_800_000_000).unwrap_err()
        ),
        Some(TokenAllowanceFailure::OverPerPaymentLimit)
    );
    let listed = TokenAllowance {
        allowed_recipients: vec![key(4)],
        ..allowance()
    };
    assert_eq!(
        failure(check_pull_against_allowance(&listed, &to(3, 10), 1_800_000_000).unwrap_err()),
        Some(TokenAllowanceFailure::RecipientNotAllowed)
    );
    assert_eq!(
        failure(check_pull_against_allowance(&allowance(), &to(3, 10), 2_000_000_000).unwrap_err()),
        Some(TokenAllowanceFailure::Expired)
    );
    let revoked = TokenAllowance {
        status: TokenAllowanceStatus::Revoked,
        ..allowance()
    };
    assert_eq!(
        failure(check_pull_against_allowance(&revoked, &to(3, 10), 1_800_000_000).unwrap_err()),
        Some(TokenAllowanceFailure::Revoked)
    );
}

#[test_all]
fn broadcast_request_carries_allowance_signatures() {
    use bitcoin::secp256k1::{Keypair, Message};

    use super::build_pull_broadcast_request;
    use crate::operator::rpc::spark_token::signature_with_index::AuthoritySignatures;

    let payer = key(1);
    let secp = Secp256k1::new();
    let spender_secret = SecretKey::from_slice(&[9; 32]).unwrap();
    let spender = PublicKey::from_secret_key(&secp, &spender_secret);
    let allowance_id = Uuid::now_v7();
    let prepared = build_pull(PullBuildParams {
        allowance_id: allowance_id.to_string(),
        allowance_expiry_time: 2_000_000_000,
        payer,
        token_identifier: &token_id(),
        receivers: vec![PullReceiver {
            receiver_public_key: spender,
            amount: 300,
        }],
        selected: vec![output(payer, 200, 0), output(payer, 200, 1)],
        network: Network::Regtest,
        operator_identity_public_keys: vec![key(4).serialize().to_vec()],
        tokens_config: &TokensConfig {
            expected_withdraw_bond_sats: 10_000,
            expected_withdraw_relative_block_locktime: 1_000,
            transaction_validity_duration_seconds: 180,
            max_tx_inputs: DEFAULT_MAX_TOKEN_TX_INPUTS,
        },
        now: SystemTime::now(),
    })
    .unwrap();
    let signature = secp.sign_schnorr_no_aux_rand(
        &Message::from_digest(prepared.spend_digest().unwrap()),
        &Keypair::from_secret_key(&secp, &spender_secret),
    );

    let request = build_pull_broadcast_request(&prepared, spender, &signature).unwrap();

    assert_eq!(request.identity_public_key, spender.serialize().to_vec());
    assert_eq!(request.token_transaction_owner_signatures.len(), 2);
    for (index, entry) in request
        .token_transaction_owner_signatures
        .iter()
        .enumerate()
    {
        assert_eq!(entry.input_index as usize, index);
        let Some(AuthoritySignatures::AllowanceSignature(allowance_signature)) =
            &entry.authority_signatures
        else {
            panic!("expected an allowance signature");
        };
        assert_eq!(
            allowance_signature.allowance_id,
            allowance_id.as_bytes().to_vec()
        );
        let keyed = allowance_signature.spender_signature.as_ref().unwrap();
        assert_eq!(keyed.public_key, spender.serialize().to_vec());
        assert_eq!(keyed.signature, signature.serialize().to_vec());
    }
}

fn rpc_error(code: Code, message: &str) -> ServiceError {
    ServiceError::ServiceConnectionError(Box::new(OperatorRpcError::Connection(Box::new(
        Status::new(code, message),
    ))))
}

fn error_with_reason(code: Code, reason: &str) -> ServiceError {
    let details = ErrorDetails::with_error_info(reason, "spark", HashMap::new());
    ServiceError::ServiceConnectionError(Box::new(OperatorRpcError::Connection(Box::new(
        Status::with_error_details(code, "operator rejected", details),
    ))))
}

#[test_all]
fn a_pull_the_operators_never_accepted_is_stale() {
    let stale = [
        (Code::Aborted, "TRANSACTION_PREEMPTED", false),
        (Code::InvalidArgument, "OUT_OF_RANGE", true),
    ];
    for (code, reason, window_passed) in stale {
        assert_eq!(
            failure(classify_pull_error(
                error_with_reason(code, reason),
                window_passed
            )),
            Some(TokenAllowanceFailure::PreparedPullStale)
        );
    }
}

#[test_all]
fn other_pull_errors_are_not_stale() {
    let others = [
        (
            error_with_reason(Code::InvalidArgument, "OUT_OF_RANGE"),
            false,
        ),
        (error_with_reason(Code::Aborted, "LOCK_CONFLICT"), true),
        (
            error_with_reason(Code::AlreadyExists, "EXPIRED_TRANSACTION"),
            true,
        ),
        (
            error_with_reason(Code::AlreadyExists, "DUPLICATE_OPERATION"),
            true,
        ),
        (rpc_error(Code::Aborted, "inputs cannot be spent"), true),
    ];
    for (error, window_passed) in others {
        assert!(matches!(
            classify_pull_error(error, window_passed),
            ServiceError::ServiceConnectionError(_)
        ));
    }
}

fn record(tag: u8, status: Proto, owner_provided_timestamp: u64) -> TokenAllowanceInfo {
    TokenAllowanceInfo {
        allowance_payload: Some(TokenAllowancePayload {
            allowance_id: vec![tag; 16],
            owner_provided_timestamp,
            ..Default::default()
        }),
        status: status as i32,
        ..Default::default()
    }
}

fn chosen(records: Vec<TokenAllowanceInfo>) -> u8 {
    choose_pull_allowance(records)
        .unwrap()
        .allowance_payload
        .unwrap()
        .allowance_id[0]
}

fn refusal(records: Vec<TokenAllowanceInfo>) -> Option<TokenAllowanceFailure> {
    match choose_pull_allowance(records) {
        Err(ServiceError::TokenAllowance { failure, .. }) => Some(failure),
        _ => None,
    }
}

#[test_all]
fn an_active_grant_wins() {
    assert_eq!(
        chosen(vec![
            record(1, Proto::Exhausted, 3),
            record(2, Proto::Active, 1),
            record(3, Proto::Revoked, 5),
        ]),
        2
    );
}

#[test_all]
fn no_records_is_not_found() {
    assert_eq!(refusal(vec![]), Some(TokenAllowanceFailure::NotFound));
}

#[test_all]
fn the_latest_revoked_grant_refuses() {
    assert_eq!(
        refusal(vec![
            record(1, Proto::Expired, 1),
            record(2, Proto::Revoked, 2)
        ]),
        Some(TokenAllowanceFailure::Revoked)
    );
}

#[test_all]
fn the_latest_expired_grant_refuses() {
    assert_eq!(
        refusal(vec![
            record(1, Proto::Revoked, 1),
            record(2, Proto::Expired, 2)
        ]),
        Some(TokenAllowanceFailure::Expired)
    );
}

#[test_all]
fn the_latest_exhausted_grant_is_used() {
    assert_eq!(
        chosen(vec![
            record(1, Proto::Revoked, 1),
            record(2, Proto::Exhausted, 2)
        ]),
        2
    );
}

#[test_all]
fn a_newer_revoked_grant_beats_an_older_exhausted_one() {
    assert_eq!(
        refusal(vec![
            record(1, Proto::Exhausted, 1),
            record(2, Proto::Revoked, 2)
        ]),
        Some(TokenAllowanceFailure::Revoked)
    );
}

fn broadcast_response(status: CommitStatus) -> BroadcastTransactionResponse {
    let receiver =
        PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[1; 32]).unwrap());
    BroadcastTransactionResponse {
        final_token_transaction: Some(FinalTokenTransaction {
            version: 3,
            token_inputs: Some(final_token_transaction::TokenInputs::TransferInput(
                TokenTransferInput {
                    outputs_to_spend: vec![TokenOutputToSpend {
                        prev_token_transaction_hash: vec![4; 32],
                        prev_token_transaction_vout: 2,
                    }],
                },
            )),
            final_token_outputs: vec![FinalTokenOutput {
                partial_token_output: Some(PartialTokenOutput {
                    owner_public_key: receiver.serialize().to_vec(),
                    withdraw_bond_sats: 10_000,
                    withdraw_relative_block_locktime: 1_000,
                    token_identifier: vec![7; 32],
                    token_amount: 42u128.to_be_bytes().to_vec(),
                }),
                revocation_commitment: vec![2; 33],
            }],
            ..Default::default()
        }),
        commit_status: status as i32,
        ..Default::default()
    }
}

fn mapped(status: CommitStatus) -> (Result<TokenTransaction, ServiceError>, String) {
    let response = broadcast_response(status);
    let final_hash = hex::encode(
        spark_primitives::hash_final_token_transaction(
            response
                .final_token_transaction
                .as_ref()
                .unwrap()
                .encode_to_vec(),
        )
        .unwrap(),
    );
    (
        pull_transaction(response, SystemTime::UNIX_EPOCH, Network::Regtest),
        final_hash,
    )
}

fn assert_carries_final_transaction(transaction: &TokenTransaction, final_hash: &str) {
    assert_eq!(transaction.hash, final_hash);
    let TokenInputs::Transfer(input) = &transaction.inputs else {
        panic!("expected transfer inputs");
    };
    assert_eq!(input.outputs_to_spend.len(), 1);
    assert_eq!(
        input.outputs_to_spend[0].prev_token_tx_hash,
        "04".repeat(32)
    );
    assert_eq!(input.outputs_to_spend[0].prev_token_tx_vout, 2);
    assert_eq!(transaction.outputs.len(), 1);
    assert_eq!(transaction.outputs[0].token_amount, 42);
    assert_eq!(transaction.created_timestamp, SystemTime::UNIX_EPOCH);
}

#[test_all]
fn a_finalized_broadcast_returns_the_final_pull() {
    let (transaction, final_hash) = mapped(CommitStatus::CommitFinalized);
    let transaction = transaction.unwrap();
    assert!(matches!(
        transaction.status,
        TokenTransactionStatus::Finalized
    ));
    assert_carries_final_transaction(&transaction, &final_hash);
}

#[test_all]
fn a_broadcast_that_is_not_final_returns_the_pending_pull() {
    for status in [
        CommitStatus::CommitProcessing,
        CommitStatus::CommitUnspecified,
    ] {
        let (transaction, final_hash) = mapped(status);
        let transaction = transaction.unwrap();
        assert!(matches!(
            transaction.status,
            TokenTransactionStatus::Unknown
        ));
        assert_carries_final_transaction(&transaction, &final_hash);
    }
}
