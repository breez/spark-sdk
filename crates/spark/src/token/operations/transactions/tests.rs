use bitcoin::secp256k1::PublicKey;
use macros::test_all;

use super::{
    ReservationTarget, TransferTokenOutput, build_consolidation_outputs, most_common_token,
    reservation_targets, validate_create_token_params,
};
use crate::{Network, address::SparkAddress};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_validate_create_token_params_valid() {
    // Valid parameters
    assert!(validate_create_token_params("Bitcoin", "BTC", 8, None).is_ok());
    assert!(validate_create_token_params("ABC", "ABC", 0, None).is_ok());
    assert!(validate_create_token_params("12345678901234567890", "ABCDEF", 255, None).is_ok());
}

#[test_all]
fn test_validate_create_token_params_name_too_short() {
    let result = validate_create_token_params("AB", "BTC", 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token name must be between 3 and 20 bytes")
    );
}

#[test_all]
fn test_validate_create_token_params_name_too_long() {
    let result = validate_create_token_params("123456789012345678901", "BTC", 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token name must be between 3 and 20 bytes")
    );
}

#[test_all]
fn test_validate_create_token_params_ticker_too_short() {
    let result = validate_create_token_params("Bitcoin", "AB", 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token ticker must be between 3 and 6 bytes")
    );
}

#[test_all]
fn test_validate_create_token_params_ticker_too_long() {
    let result = validate_create_token_params("Bitcoin", "ABCDEFG", 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token ticker must be between 3 and 6 bytes")
    );
}

#[test_all]
fn test_validate_create_token_params_decimals_too_large() {
    let result = validate_create_token_params("Bitcoin", "BTC", 256, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Decimals must be an between 0 and 255")
    );
}

#[test_all]
fn test_validate_create_token_params_name_not_nfc() {
    // Using a string that is not NFC normalized (combining characters)
    // "é" as e + combining acute accent (U+0065 U+0301) instead of composed form (U+00E9)
    let non_nfc_name = "Caf\u{0065}\u{0301}";
    let result = validate_create_token_params(non_nfc_name, "BTC", 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token name must be NFC-normalised UTF-8")
    );
}

#[test_all]
fn test_validate_create_token_params_ticker_not_nfc() {
    // Using a string that is not NFC normalized
    let non_nfc_ticker = "BT\u{0065}\u{0301}";
    let result = validate_create_token_params("Bitcoin", non_nfc_ticker, 8, None);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Token ticker must be NFC-normalised UTF-8")
    );
}

#[test_all]
fn test_validate_create_token_params_edge_cases() {
    // Minimum valid values
    assert!(validate_create_token_params("ABC", "ABC", 0, None).is_ok());

    // Maximum valid values
    assert!(validate_create_token_params("12345678901234567890", "ABCDEF", 255, None).is_ok());

    // Exactly at boundaries
    assert!(validate_create_token_params("123", "ABC", 0, None).is_ok());
    assert!(validate_create_token_params("12345678901234567890", "ABC", 0, None).is_ok());
    assert!(validate_create_token_params("Bitcoin", "ABC", 0, None).is_ok());
    assert!(validate_create_token_params("Bitcoin", "ABCDEF", 0, None).is_ok());
}

#[test_all]
fn test_validate_create_token_params_extra_metadata() {
    let max = vec![0_u8; super::MAX_TOKEN_EXTRA_METADATA_BYTES];
    assert!(validate_create_token_params("Bitcoin", "BTC", 8, Some(&max)).is_ok());

    let too_long = vec![0_u8; super::MAX_TOKEN_EXTRA_METADATA_BYTES + 1];
    assert!(validate_create_token_params("Bitcoin", "BTC", 8, Some(&too_long)).is_err());
}

fn test_receiver_address() -> SparkAddress {
    const TEST_PUBKEY_BYTES: [u8; 33] = [
        3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13, 248,
        175, 190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
    ];
    SparkAddress {
        identity_public_key: PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap(),
        network: Network::Mainnet,
        spark_invoice_fields: None,
    }
}

const TEST_TOKEN_ID: &str = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";
const TEST_TOKEN_ID_B: &str =
    "btkn1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";

fn transfer_output(token_id: &str, amount: u128) -> TransferTokenOutput {
    TransferTokenOutput {
        token_id: token_id.to_string(),
        amount,
        receiver_address: test_receiver_address(),
        spark_invoice: None,
    }
}

fn input_of(token_id: &str, amount: u128, vout: u32) -> crate::token::TokenOutputWithPrevOut {
    crate::token::TokenOutputWithPrevOut {
        output: crate::token::TokenOutput {
            owner_public_key: test_receiver_address().identity_public_key,
            revocation_commitment: "commitment".to_string(),
            withdraw_bond_sats: 1,
            withdraw_relative_block_locktime: 1,
            token_public_key: None,
            token_identifier: token_id.to_string(),
            token_amount: amount,
        },
        prev_tx_hash: format!("hash-{vout}"),
        prev_tx_vout: vout,
    }
}

fn target_amount(targets: &[(String, ReservationTarget)], token_id: &str) -> Option<u128> {
    targets
        .iter()
        .find(|(id, _)| id == token_id)
        .map(|(_, t)| match t {
            ReservationTarget::MinTotalValue(amount) => *amount,
            ReservationTarget::MaxOutputCount(count) => *count as u128,
        })
}

#[test_all]
fn test_reservation_targets_sums_per_token() {
    let targets = reservation_targets(&[
        transfer_output(TEST_TOKEN_ID, 10),
        transfer_output(TEST_TOKEN_ID_B, 5),
        transfer_output(TEST_TOKEN_ID, 7),
    ])
    .unwrap();
    assert_eq!(targets.len(), 2);
    assert_eq!(target_amount(&targets, TEST_TOKEN_ID), Some(17));
    assert_eq!(target_amount(&targets, TEST_TOKEN_ID_B), Some(5));
}

#[test_all]
fn test_reservation_targets_rejects_empty() {
    assert!(reservation_targets(&[]).is_err());
}

#[test_all]
fn test_reservation_targets_detects_overflow() {
    assert!(
        reservation_targets(&[
            transfer_output(TEST_TOKEN_ID, u128::MAX),
            transfer_output(TEST_TOKEN_ID, 1),
        ])
        .is_err()
    );
}

#[test_all]
fn test_most_common_token_picks_largest_contributor() {
    let inputs = vec![
        input_of(TEST_TOKEN_ID_B, 1, 0),
        input_of(TEST_TOKEN_ID, 1, 1),
        input_of(TEST_TOKEN_ID, 1, 2),
    ];
    assert_eq!(most_common_token(&inputs).as_deref(), Some(TEST_TOKEN_ID));
    assert_eq!(most_common_token(&[]), None);
}

#[test_all]
fn test_build_consolidation_outputs_target_zero_returns_single_output() {
    let receiver = test_receiver_address();
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 100, 0, &receiver);
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].amount, 100);
    assert_eq!(outputs[0].token_id, TEST_TOKEN_ID);
    assert_eq!(outputs[0].receiver_address, receiver);
    assert!(outputs[0].spark_invoice.is_none());
}

#[test_all]
fn test_build_consolidation_outputs_target_one_returns_single_output() {
    let receiver = test_receiver_address();
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 100, 1, &receiver);
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].amount, 100);
}

#[test_all]
fn test_build_consolidation_outputs_amount_less_than_target_falls_back() {
    let receiver = test_receiver_address();
    // amount=3, target=5: cannot split into 5 non-zero outputs, fall back to one.
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 3, 5, &receiver);
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].amount, 3);
}

#[test_all]
fn test_build_consolidation_outputs_amount_equal_to_target_splits_into_ones() {
    let receiver = test_receiver_address();
    // amount=5, target=5: per_output=1, emit 4 outputs of 1; change of 1 is
    // added by the transfer builder, yielding 5 outputs total.
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 5, 5, &receiver);
    assert_eq!(outputs.len(), 4);
    for out in &outputs {
        assert_eq!(out.amount, 1);
    }
}

#[test_all]
fn test_build_consolidation_outputs_even_split() {
    let receiver = test_receiver_address();
    // amount=1000, target=4: per_output=250, emit 3 explicit outputs of 250;
    // change of 250 lands as the 4th output.
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 1000, 4, &receiver);
    assert_eq!(outputs.len(), 3);
    for out in &outputs {
        assert_eq!(out.amount, 250);
        assert_eq!(out.token_id, TEST_TOKEN_ID);
        assert_eq!(out.receiver_address, receiver);
    }
}

#[test_all]
fn test_build_consolidation_outputs_uneven_split_remainder_goes_to_change() {
    let receiver = test_receiver_address();
    // amount=1003, target=4: per_output=250, emit 3 explicit outputs of 250.
    // Change = 1003 - 750 = 253 will be added by the transfer builder.
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, 1003, 4, &receiver);
    assert_eq!(outputs.len(), 3);
    let explicit_total: u128 = outputs.iter().map(|o| o.amount).sum();
    assert_eq!(explicit_total, 750);
    for out in &outputs {
        assert_eq!(out.amount, 250);
    }
}

#[test_all]
fn test_build_consolidation_outputs_large_u128_amount() {
    let receiver = test_receiver_address();
    // Sanity-check that the math does not overflow at the u128 ceiling.
    let outputs = build_consolidation_outputs(TEST_TOKEN_ID, u128::MAX, 10, &receiver);
    assert_eq!(outputs.len(), 9);
    let per_output = u128::MAX / 10;
    for out in &outputs {
        assert_eq!(out.amount, per_output);
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
mod aborted_broadcast {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use bitcoin::secp256k1::PublicKey;
    use bytes::Bytes;
    use macros::async_test_not_wasm;
    use tonic::{Code, Status};
    use tonic_types::{ErrorDetails, StatusExt};

    use super::{TEST_TOKEN_ID, transfer_output};
    use crate::{
        Network,
        operator::testing::failing::failing_operator_pool,
        services::ServiceError,
        signer::{SparkSigner, testing::RecordingSparkSigner},
        token::{
            GetTokenOutputsFilter, ReservationPurpose, ReservationTarget, SelectionStrategy,
            TokenMetadata, TokenOutput, TokenOutputService, TokenOutputWithPrevOut, TokenOutputs,
            TokenOutputsPerStatus, TokenOutputsReservation, TokenOutputsReservationId,
            error::TokenOutputServiceError,
            operations::transactions::is_aborted_error,
            token_service::{DEFAULT_MAX_TOKEN_TX_INPUTS, TokenService, TokensConfig},
        },
    };

    /// Hands out the same outputs on every reservation, so a retry always
    /// finds enough to build another transaction from.
    struct FixedTokenOutputs {
        outputs: TokenOutputs,
        refresh_fails: bool,
        calls: Mutex<Vec<&'static str>>,
    }

    impl FixedTokenOutputs {
        fn record(&self, call: &'static str) {
            self.calls.lock().unwrap().push(call);
        }
    }

    #[macros::async_trait]
    #[allow(clippy::unimplemented, reason = "methods these tests never call")]
    impl TokenOutputService for FixedTokenOutputs {
        async fn list_tokens_outputs(
            &self,
        ) -> Result<Vec<TokenOutputsPerStatus>, TokenOutputServiceError> {
            unimplemented!()
        }

        async fn get_token_balances(
            &self,
        ) -> Result<Vec<(TokenMetadata, u128)>, TokenOutputServiceError> {
            unimplemented!()
        }

        async fn refresh_tokens_outputs(&self) -> Result<(), TokenOutputServiceError> {
            self.record("refresh");
            if self.refresh_fails {
                return Err(TokenOutputServiceError::Generic("refresh failed".into()));
            }
            Ok(())
        }

        async fn get_token_metadata(
            &self,
            _filter: GetTokenOutputsFilter<'_>,
        ) -> Result<TokenMetadata, TokenOutputServiceError> {
            unimplemented!()
        }

        async fn update_token_outputs(
            &self,
            _outputs_to_remove: &[(String, u32)],
            _outputs_to_add: &TokenOutputs,
        ) -> Result<(), TokenOutputServiceError> {
            unimplemented!()
        }

        async fn reserve_token_outputs(
            &self,
            _targets: &[(String, ReservationTarget)],
            _purpose: ReservationPurpose,
            _preferred_outputs: Option<Vec<TokenOutputWithPrevOut>>,
            _selection_strategy: Option<SelectionStrategy>,
        ) -> Result<TokenOutputsReservation, TokenOutputServiceError> {
            self.record("reserve");
            Ok(TokenOutputsReservation::new(
                "reservation".to_string(),
                self.outputs.clone(),
            ))
        }

        async fn select_token_outputs(
            &self,
            _targets: &[(String, ReservationTarget)],
            _preferred_outputs: Option<Vec<TokenOutputWithPrevOut>>,
            _selection_strategy: Option<SelectionStrategy>,
        ) -> Result<TokenOutputs, TokenOutputServiceError> {
            unimplemented!()
        }

        async fn reserve_token_outputs_by_outpoints(
            &self,
            _outpoints: &[(String, u32)],
            _purpose: ReservationPurpose,
        ) -> Result<TokenOutputsReservation, TokenOutputServiceError> {
            unimplemented!()
        }

        async fn cancel_reservation(
            &self,
            _id: &TokenOutputsReservationId,
        ) -> Result<(), TokenOutputServiceError> {
            self.record("cancel");
            Ok(())
        }

        async fn finalize_reservation(
            &self,
            _id: &TokenOutputsReservationId,
        ) -> Result<(), TokenOutputServiceError> {
            self.record("finalize");
            Ok(())
        }
    }

    fn own_output(owner_public_key: PublicKey, amount: u128) -> TokenOutputWithPrevOut {
        TokenOutputWithPrevOut {
            output: TokenOutput {
                owner_public_key,
                revocation_commitment: "commitment".to_string(),
                withdraw_bond_sats: 10_000,
                withdraw_relative_block_locktime: 1_000,
                token_public_key: None,
                token_identifier: TEST_TOKEN_ID.to_string(),
                token_amount: amount,
            },
            prev_tx_hash: hex::encode([0x11; 32]),
            prev_tx_vout: 0,
        }
    }

    /// Sends once through an operator that answers Aborted for `reason`, and checks
    /// that the caller gets that error. Returns the body of each broadcast and the
    /// calls made to the token outputs.
    async fn send_with_aborted_broadcast(
        reason: &str,
        refresh_fails: bool,
    ) -> (Vec<Bytes>, Vec<&'static str>) {
        let spark_signer: Arc<dyn SparkSigner> = Arc::new(RecordingSparkSigner::new());
        let identity_public_key = spark_signer.get_identity_public_key().await.unwrap();
        let status = Status::with_error_details(
            Code::Aborted,
            "operator test failure",
            ErrorDetails::with_error_info(reason, "spark", HashMap::new()),
        );
        let (operator_pool, operator_calls) = failing_operator_pool(&spark_signer, status).await;
        let token_outputs = Arc::new(FixedTokenOutputs {
            outputs: TokenOutputs {
                metadata: Vec::new(),
                outputs: vec![own_output(identity_public_key, 300)],
            },
            refresh_fails,
            calls: Mutex::default(),
        });
        let token_service = TokenService::new(
            Arc::clone(&token_outputs) as Arc<dyn TokenOutputService>,
            spark_signer,
            operator_pool,
            Network::Mainnet,
            TokensConfig {
                expected_withdraw_bond_sats: 10_000,
                expected_withdraw_relative_block_locktime: 1_000,
                transaction_validity_duration_seconds: 180,
                max_tx_inputs: DEFAULT_MAX_TOKEN_TX_INPUTS,
            },
            None,
        );

        let error = token_service
            .transfer_tokens(vec![transfer_output(TEST_TOKEN_ID, 100)], None, None, None)
            .await
            .unwrap_err();

        assert!(
            matches!(&error, ServiceError::ServiceConnectionError(e) if is_aborted_error(e)),
            "{error:?}"
        );
        let broadcasts = operator_calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with("/broadcast_transaction"))
            .map(|(_, body)| body.clone())
            .collect();
        let calls = token_outputs.calls.lock().unwrap().clone();
        (broadcasts, calls)
    }

    /// Aborted does not prove that the first transaction did not commit, so
    /// signing another one for the same recipients could pay them twice. The
    /// inputs stay reserved until the refresh has dropped the spent ones.
    #[async_test_not_wasm]
    async fn test_aborted_broadcast_signs_no_second_transaction() {
        for reason in [
            "TRANSACTION_PREEMPTED",
            "FAILED_WITH_EXTERNAL_COORDINATOR:TRANSACTION_PREEMPTED",
        ] {
            let (broadcasts, calls) = send_with_aborted_broadcast(reason, false).await;
            assert_eq!(broadcasts.len(), 1, "{reason}");
            assert_eq!(calls, ["reserve", "refresh", "cancel"]);
        }
    }

    #[async_test_not_wasm]
    async fn test_aborted_broadcast_outlives_a_failed_refresh() {
        let (broadcasts, calls) = send_with_aborted_broadcast("TRANSACTION_PREEMPTED", true).await;
        assert_eq!(broadcasts.len(), 1);
        assert_eq!(calls, ["reserve", "refresh", "cancel"]);
    }

    #[async_test_not_wasm]
    async fn test_contended_broadcast_is_resent_unchanged() {
        for reason in [
            "LOCK_CONFLICT",
            "FAILED_WITH_EXTERNAL_COORDINATOR:LOCK_CONFLICT",
        ] {
            let (broadcasts, calls) = send_with_aborted_broadcast(reason, false).await;
            assert_eq!(broadcasts.len(), 3, "{reason}");
            assert!(broadcasts.iter().all(|body| body == &broadcasts[0]));
            assert_eq!(calls, ["reserve", "refresh", "cancel"]);
        }
    }
}
