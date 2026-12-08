//! Shared test suite for `TokenOutputStore` implementations.
//!
//! Each function tests a specific behavior against any `TokenOutputStore` impl.
//! To use, call these functions from implementation-specific test modules
//! passing a concrete store instance.

use std::time::Duration;

use bitcoin::secp256k1::PublicKey;
use platform_utils::time::SystemTime;

use crate::token::{
    GetTokenOutputsFilter, ReservationPurpose, ReservationTarget, SelectionStrategy, TokenMetadata,
    TokenOutput, TokenOutputServiceError, TokenOutputStore, TokenOutputWithPrevOut, TokenOutputs,
    TokenOutputsPerStatus, TokenOutputsReservation,
};

pub fn create_public_key(fill_byte: u8) -> PublicKey {
    let mut pk_bytes = [fill_byte; 33];
    pk_bytes[0] = 2; // Compressed public key prefix
    PublicKey::from_slice(&pk_bytes).unwrap()
}

pub fn create_token_outputs(identifier_no: u8, output_amounts: Vec<u128>) -> TokenOutputs {
    let identifier = format!("token-{identifier_no}");
    let ticker = format!("TK{identifier_no}");

    let issuer_pk = create_public_key(identifier_no);
    let owner_pk = PublicKey::from_slice(&[
        3, 23, 183, 225, 206, 31, 159, 148, 195, 42, 67, 115, 146, 41, 248, 140, 11, 3, 51, 41,
        111, 180, 110, 143, 114, 134, 88, 73, 198, 174, 52, 184, 78,
    ])
    .unwrap();

    let metadata = TokenMetadata {
        identifier: identifier.clone(),
        issuer_public_key: issuer_pk,
        name: format!("{ticker} Token"),
        ticker: ticker.clone(),
        decimals: 8,
        max_supply: 1_000_000,
        is_freezable: false,
        creation_entity_public_key: None,
        // Odd tokens carry extra metadata so stores are checked with and without it.
        extra_metadata: (identifier_no % 2 == 1).then(|| vec![0, 1, 2, 255]),
    };

    let outputs = output_amounts
        .into_iter()
        .enumerate()
        .map(|(i, amount)| TokenOutputWithPrevOut {
            output: TokenOutput {
                owner_public_key: owner_pk,
                revocation_commitment: format!("commitment-{i}"),
                withdraw_bond_sats: 1000,
                withdraw_relative_block_locktime: 144,
                token_public_key: Some(issuer_pk),
                token_identifier: identifier.clone(),
                token_amount: amount,
            },
            // Derive prev_tx_hash from (identifier, amount) so distinct synthetic outputs get
            // distinct outpoints, matching real on-chain outputs (index-based would collide).
            prev_tx_hash: format!("tx-hash-{identifier}-{amount}"),
            prev_tx_vout: 0,
        })
        .collect();

    TokenOutputs::single(metadata, outputs)
}

/// Combines several single-token sets into one multi-token set.
pub fn merge_token_outputs(sets: impl IntoIterator<Item = TokenOutputs>) -> TokenOutputs {
    let mut merged = TokenOutputs::default();
    for set in sets {
        merged.metadata.extend(set.metadata);
        merged.outputs.extend(set.outputs);
    }
    merged
}

/// Returns a refresh start 10s in the future relative to the store's clock,
/// ensuring that outputs added "now" are treated as old relative to it.
///
/// Sourced from `store.now()` rather than `SystemTime::now()` so the boundary
/// shares a clock with the DB-stamped timestamps it is compared against (the
/// application and DB-server clocks can differ, e.g. a Docker VM clock).
pub async fn future_refresh_start(store: &dyn TokenOutputStore) -> SystemTime {
    store.now().await.unwrap() + Duration::from_secs(10)
}

/// Returns a refresh start 60s in the past relative to the store's clock,
/// ensuring that outputs/spends recorded "now" are treated as new relative to
/// it. See [`future_refresh_start`] for why this uses `store.now()`.
pub async fn past_refresh_start(store: &dyn TokenOutputStore) -> SystemTime {
    store.now().await.unwrap() - Duration::from_secs(60)
}

pub async fn test_set_tokens_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert_eq!(stored_outputs.len(), 2);
}

pub async fn test_get_token_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    // Verify token1
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.metadata.identifier, "token-1");
    assert_eq!(
        stored_token1.metadata.extra_metadata,
        Some(vec![0, 1, 2, 255])
    );
    assert_eq!(stored_token1.available.len(), 3);

    let pk1 = create_public_key(1);
    let stored_token1_by_pk = store
        .get_token_outputs(GetTokenOutputsFilter::IssuerPublicKey(&pk1))
        .await
        .unwrap();
    assert_eq!(stored_token1_by_pk.metadata.identifier, "token-1");
    assert_eq!(stored_token1_by_pk.available.len(), 3);

    // Verify token2
    let stored_token2 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-2"))
        .await
        .unwrap();
    assert_eq!(stored_token2.metadata.identifier, "token-2");
    assert_eq!(stored_token2.metadata.extra_metadata, None);
    assert_eq!(stored_token2.available.len(), 2);

    let pk2 = create_public_key(2);
    let stored_token2_by_pk = store
        .get_token_outputs(GetTokenOutputsFilter::IssuerPublicKey(&pk2))
        .await
        .unwrap();
    assert_eq!(stored_token2_by_pk.metadata.identifier, "token-2");
    assert_eq!(stored_token2_by_pk.available.len(), 2);
}

pub async fn test_set_tokens_outputs_with_update(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert_eq!(stored_outputs.len(), 2);

    // Update with new token outputs (overwrite)
    let token1_updated = create_token_outputs(1, vec![150, 250]);
    let result = store
        .set_tokens_outputs(&token1_updated, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Verify token1 was updated
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    let mut amounts: Vec<u128> = stored_token1
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    amounts.sort_unstable();
    assert_eq!(amounts, vec![150, 250]);

    // Verify token2 is gone (not included in the update)
    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert_eq!(stored_outputs.len(), 1);
}

pub async fn test_insert_token_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Insert outputs for a new token
    let token2 = create_token_outputs(2, vec![500, 1000]);
    let result = store.update_token_outputs(&[], &token2).await;
    assert!(result.is_ok());

    // Verify there are now two tokens
    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert_eq!(stored_outputs.len(), 2);

    // Insert additional outputs for token1
    let token1_additional = create_token_outputs(1, vec![400, 500]);
    let result = store.update_token_outputs(&[], &token1_additional).await;
    assert!(result.is_ok());

    // Verify token1 now has 5 outputs
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 5);

    // Insert some duplicate outputs for token2 (should not duplicate)
    let token2_duplicate = create_token_outputs(2, vec![500, 750, 1000]);
    let result = store.update_token_outputs(&[], &token2_duplicate).await;
    assert!(result.is_ok());

    // Verify token2 now has 3 unique outputs
    let stored_token2 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-2"))
        .await
        .unwrap();
    assert_eq!(stored_token2.available.len(), 3);
}

pub async fn test_reserve_token_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    // Reserve some outputs from token1
    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reservation.token_outputs.metadata[0].identifier, "token-1");
    assert_eq!(reservation.token_outputs.outputs.len(), 1);

    // Verify token1 now has 2 outputs left
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
}

pub async fn test_select_token_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    let selected = store
        .select_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(selected.metadata[0].identifier, "token-1");
    let selected_total: u128 = selected.outputs.iter().map(|o| o.output.token_amount).sum();
    assert!(selected_total >= 300);

    // Selection is read-only: nothing is reserved.
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 3);
    assert_eq!(stored.reserved_for_payment.len(), 0);
}

pub async fn test_reserve_token_outputs_by_outpoints(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    let selected = store
        .select_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            None,
            None,
        )
        .await
        .unwrap();
    let outpoints: Vec<(String, u32)> = selected
        .outputs
        .iter()
        .map(|o| (o.prev_tx_hash.clone(), o.prev_tx_vout))
        .collect();

    let reservation = store
        .reserve_token_outputs_by_outpoints(&outpoints, ReservationPurpose::Payment)
        .await
        .unwrap();
    assert_eq!(reservation.token_outputs.outputs.len(), outpoints.len());

    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.reserved_for_payment.len(), outpoints.len());
    assert_eq!(stored.available.len(), 3 - outpoints.len());

    // An outpoint that is not available cannot be reserved.
    assert!(matches!(
        store
            .reserve_token_outputs_by_outpoints(
                &[("missing-tx".to_string(), 0)],
                ReservationPurpose::Payment,
            )
            .await,
        Err(TokenOutputServiceError::InsufficientFunds { .. })
    ));
}

pub async fn test_reserve_token_outputs_and_cancel(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);

    // Cancel the reservation
    let result = store.cancel_reservation(&reservation.id).await;
    assert!(result.is_ok());

    // Verify token1 has all 3 outputs back
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 3);
    assert_eq!(stored_token1.reserved_for_payment.len(), 0);
}

pub async fn test_reserve_token_outputs_and_finalize(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);

    // Finalize the reservation
    let result = store.finalize_reservation(&reservation.id).await;
    assert!(result.is_ok());

    // Verify token1 still has 2 outputs left
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 0);
}

pub async fn test_reserve_token_outputs_and_set_add_output(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let _reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);

    // Set new token outputs, simulating an external update
    let token1_updated = create_token_outputs(1, vec![100, 200, 300, 400]);
    let result = store
        .set_tokens_outputs(&token1_updated, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Verify token1 has 3 available + 1 reserved (reservation reconciled)
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 3);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);
}

pub async fn test_reserve_token_outputs_and_set_remove_reserved_output(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    let token2 = create_token_outputs(2, vec![500, 1000]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let _reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);

    // Set new token outputs without the reserved output
    let token1_updated = create_token_outputs(1, vec![100, 200, 400]);
    let result = store
        .set_tokens_outputs(&token1_updated, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Verify reservation removed (reserved output no longer exists)
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 3);
    assert_eq!(stored_token1.reserved_for_payment.len(), 0);
}

pub async fn test_multiple_parallel_reservations(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300, 400, 500]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Create multiple reservations
    let reservation1 = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();
    let reservation2 = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(200))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();
    let reservation3 = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(reservation1.token_outputs.outputs.len(), 1);
    assert_eq!(reservation2.token_outputs.outputs.len(), 1);
    assert_eq!(reservation3.token_outputs.outputs.len(), 1);

    // Verify only 2 outputs remain available
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 2);

    // Cancel one reservation
    let result = store.cancel_reservation(&reservation2.id).await;
    assert!(result.is_ok());

    // Verify 3 outputs are now available
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 3);

    // Finalize another reservation
    let result = store.finalize_reservation(&reservation1.id).await;
    assert!(result.is_ok());

    // Verify still 3 outputs available (finalize doesn't return outputs)
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 3);

    // Cancel the last reservation
    let result = store.cancel_reservation(&reservation3.id).await;
    assert!(result.is_ok());

    // Verify 4 outputs are now available
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 4);
}

pub async fn test_reserve_with_preferred_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300, 400, 500]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let all_outputs = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();

    let preferred = vec![
        all_outputs
            .available
            .iter()
            .find(|o| o.output.token_amount == 300)
            .unwrap()
            .clone(),
        all_outputs
            .available
            .iter()
            .find(|o| o.output.token_amount == 500)
            .unwrap()
            .clone(),
    ];

    // Reserve using preferred outputs
    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(250))],
            ReservationPurpose::Payment,
            Some(preferred),
            None,
        )
        .await
        .unwrap();

    // Should select the exact match (300) from preferred outputs
    assert_eq!(reservation.token_outputs.outputs.len(), 1);
    assert_eq!(
        reservation.token_outputs.outputs[0].output.token_amount,
        300
    );

    // Verify 4 outputs remain
    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 4);
}

pub async fn test_reserve_insufficient_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let result = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(500))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(result.is_err());
    assert!(matches!(
        result,
        Err(TokenOutputServiceError::InsufficientFunds { .. })
    ));
}

pub async fn test_reserve_nonexistent_token(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let result = store
        .reserve_token_outputs(
            &[(
                "token-999".to_string(),
                ReservationTarget::MinTotalValue(100),
            )],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(result.is_err());

    if let Err(TokenOutputServiceError::Generic(msg)) = result {
        assert!(msg.contains("Token outputs not found"));
    }
}

pub async fn test_reserve_exact_amount_match(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![50, 100, 150, 200, 250]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(150))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 1);
    assert_eq!(
        reservation.token_outputs.outputs[0].output.token_amount,
        150
    );

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 4);
}

pub async fn test_reserve_multiple_outputs_combination(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![10, 20, 30, 40, 50]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(75))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert!(reservation.token_outputs.outputs.len() >= 2);
    let total: u128 = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .sum();
    assert!(total >= 75);
}

pub async fn test_reserve_all_available_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(600))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 3);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 0);
}

pub async fn test_reserve_with_preferred_outputs_insufficient(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300, 400, 500]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let all_outputs = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();

    let preferred = vec![
        all_outputs
            .available
            .iter()
            .find(|o| o.output.token_amount == 100)
            .unwrap()
            .clone(),
        all_outputs
            .available
            .iter()
            .find(|o| o.output.token_amount == 200)
            .unwrap()
            .clone(),
    ];

    let result = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(500))],
            ReservationPurpose::Payment,
            Some(preferred),
            None,
        )
        .await;

    assert!(result.is_err());

    // An empty preferred set filters out every output, unlike None which
    // selects from all of them.
    let result = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            ReservationPurpose::Payment,
            Some(vec![]),
            None,
        )
        .await;

    assert!(result.is_err());
}

pub async fn test_reserve_zero_amount(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(0))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(reservation.is_err());
}

pub async fn test_cancel_nonexistent_reservation(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let result = store
        .cancel_reservation(&"nonexistent-id".to_string())
        .await;
    assert!(result.is_ok());
}

pub async fn test_finalize_nonexistent_reservation(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let result = store
        .finalize_reservation(&"nonexistent-id".to_string())
        .await;
    assert!(result.is_ok());
}

pub async fn test_set_removes_all_tokens(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    let token2 = create_token_outputs(2, vec![300, 400]);

    let result = store
        .set_tokens_outputs(
            &merge_token_outputs([token1.clone(), token2.clone()]),
            future_refresh_start(store).await,
        )
        .await;
    assert!(result.is_ok());

    let result = store
        .set_tokens_outputs(&TokenOutputs::default(), future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert_eq!(stored_outputs.len(), 0);
}

pub async fn test_reserve_single_large_output(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![10, 20, 1000]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(500))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert!(!reservation.token_outputs.outputs.is_empty());
}

pub async fn test_get_token_outputs_none_found(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let result = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-999"))
        .await;
    assert!(result.is_err());

    let pk = create_public_key(99);
    let result = store
        .get_token_outputs(GetTokenOutputsFilter::IssuerPublicKey(&pk))
        .await;
    assert!(result.is_err());
}

pub async fn test_set_reconciles_reservation_with_empty_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let _reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    // Set token outputs to empty list (all outputs removed)
    let result = store
        .set_tokens_outputs(&TokenOutputs::default(), future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    // Verify no outputs remain
    let stored_outputs = store.list_tokens_outputs().await.unwrap();
    assert!(stored_outputs.is_empty());
}

pub async fn test_reserve_token_outputs_selection_strategy_smallest_first(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![50, 100, 150, 200, 500]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            Some(SelectionStrategy::SmallestFirst),
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 3);
    let selected_amounts: Vec<u128> = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    assert_eq!(selected_amounts, vec![50, 100, 150]);

    let total_selected: u128 = selected_amounts.iter().sum();
    assert_eq!(total_selected, 300);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let mut remaining_amounts: Vec<u128> = stored_token1
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    remaining_amounts.sort_unstable();
    assert_eq!(remaining_amounts, vec![200, 500]);
}

pub async fn test_reserve_token_outputs_selection_strategy_largest_first(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![50, 100, 150, 200, 500]);

    let result = store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await;
    assert!(result.is_ok());

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            Some(SelectionStrategy::LargestFirst),
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 1);
    let selected_amounts: Vec<u128> = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    assert_eq!(selected_amounts, vec![500]);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let mut remaining_amounts: Vec<u128> = stored_token1
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    remaining_amounts.sort_unstable();
    assert_eq!(remaining_amounts, vec![50, 100, 150, 200]);
}

pub async fn test_reserve_max_output_count_smallest_first(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![50, 100, 150, 200, 500]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MaxOutputCount(2))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 2);
    let mut selected_amounts: Vec<u128> = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    selected_amounts.sort_unstable();
    assert_eq!(selected_amounts, vec![50, 100]);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let mut remaining_amounts: Vec<u128> = stored_token1
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    remaining_amounts.sort_unstable();
    assert_eq!(remaining_amounts, vec![150, 200, 500]);
}

pub async fn test_reserve_max_output_count_largest_first(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![50, 100, 150, 200, 500]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MaxOutputCount(3))],
            ReservationPurpose::Payment,
            None,
            Some(SelectionStrategy::LargestFirst),
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 3);
    let mut selected_amounts: Vec<u128> = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    selected_amounts.sort_unstable();
    assert_eq!(selected_amounts, vec![150, 200, 500]);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let mut remaining_amounts: Vec<u128> = stored_token1
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    remaining_amounts.sort_unstable();
    assert_eq!(remaining_amounts, vec![50, 100]);
}

pub async fn test_reserve_max_output_count_more_than_available(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![50, 100, 150]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MaxOutputCount(10))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 3);
    let selected_amounts: Vec<u128> = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    assert_eq!(selected_amounts, vec![50, 100, 150]);

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.available.len(), 0);
}

pub async fn test_reserve_max_output_count_zero_rejected(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let result = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MaxOutputCount(0))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(result.is_err());
    assert!(
        matches!(result.unwrap_err(), TokenOutputServiceError::Generic(msg) if msg.contains("Count to reserve must be greater than zero"))
    );
}

pub async fn test_reserve_for_payment_affects_balance(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let initial_balance = stored_token1.balance();
    assert_eq!(initial_balance, 600);

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(200))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let balance_after_reservation = stored_token1.balance();

    assert_eq!(balance_after_reservation, 400);
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);
    assert_eq!(stored_token1.reserved_for_swap.len(), 0);
    assert_eq!(
        stored_token1.reserved_for_payment[0].output.token_amount,
        200
    );

    store.cancel_reservation(&reservation.id).await.unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.balance(), initial_balance);
}

pub async fn test_get_token_balances_includes_zero_spendable(store: &dyn TokenOutputStore) {
    // The Postgres impl previously filtered out tokens whose entire balance
    // was reserved-for-payment (HAVING ... > 0), diverging from the in-memory
    // default which keeps them. Now both impls match — a token with only
    // payment-reserved outputs still appears in the balances list with
    // balance 0.
    let token_outputs = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let _reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let balances = store.get_token_balances().await.unwrap();
    let entry = balances
        .iter()
        .find(|(m, _)| m.identifier == "token-1")
        .expect("token-1 must still be present even with 0 spendable balance");
    assert_eq!(entry.1, 0);
}

pub async fn test_reserve_for_swap_does_not_affect_balance(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let initial_balance = stored_token1.balance();
    assert_eq!(initial_balance, 600);

    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(200))],
            ReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let balance_after_reservation = stored_token1.balance();

    assert_eq!(balance_after_reservation, 600);
    assert_eq!(stored_token1.available.len(), 2);
    assert_eq!(stored_token1.reserved_for_payment.len(), 0);
    assert_eq!(stored_token1.reserved_for_swap.len(), 1);
    assert_eq!(stored_token1.reserved_for_swap[0].output.token_amount, 200);

    store.cancel_reservation(&reservation.id).await.unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.balance(), initial_balance);
}

pub async fn test_mixed_reservation_purposes_balance(store: &dyn TokenOutputStore) {
    let token_outputs = create_token_outputs(1, vec![100, 200, 300, 400, 500]);
    store
        .set_tokens_outputs(&token_outputs, future_refresh_start(store).await)
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let initial_balance = stored_token1.balance();
    assert_eq!(initial_balance, 1500);

    let payment_reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    let swap_reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(200))],
            ReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    let balance_after_reservations = stored_token1.balance();

    assert_eq!(balance_after_reservations, 1400);
    assert_eq!(stored_token1.available.len(), 3);
    assert_eq!(stored_token1.reserved_for_payment.len(), 1);
    assert_eq!(stored_token1.reserved_for_swap.len(), 1);

    store
        .cancel_reservation(&payment_reservation.id)
        .await
        .unwrap();
    store
        .cancel_reservation(&swap_reservation.id)
        .await
        .unwrap();

    let stored_token1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored_token1.balance(), initial_balance);
    assert_eq!(stored_token1.available.len(), 5);
    assert_eq!(stored_token1.reserved_for_payment.len(), 0);
    assert_eq!(stored_token1.reserved_for_swap.len(), 0);
}

// ==================== Race condition protection tests ====================

pub async fn test_set_tokens_outputs_skipped_during_active_swap(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    // Reserve for swap
    let _reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    // Try to set new outputs while swap is active - should be skipped
    let token1_updated = create_token_outputs(1, vec![500]);
    store
        .set_tokens_outputs(&token1_updated, future_refresh_start(store).await)
        .await
        .unwrap();

    // Verify the set was skipped - swap reservation still present
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.reserved_for_swap.len(), 2);
    assert_eq!(stored.available.len(), 0);
}

pub async fn test_set_tokens_outputs_skipped_after_swap_completes_during_refresh(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    // Reserve for swap
    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(300))],
            ReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    // Refresh starts
    let refresh_start = store.now().await.unwrap();

    // Small delay to ensure swap completes after refresh started
    platform_utils::tokio::time::sleep(Duration::from_millis(10)).await;

    // Swap completes (finalize marks spent + records swap completion)
    store.finalize_reservation(&reservation.id).await.unwrap();

    // Insert new outputs (simulating swap result)
    let token1_new = create_token_outputs(1, vec![300]);
    store.update_token_outputs(&[], &token1_new).await.unwrap();

    // Try to set with stale data - should be skipped because swap completed during refresh
    let token1_stale = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1_stale, refresh_start)
        .await
        .unwrap();

    // Verify the swap result outputs are preserved
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 1);
    assert_eq!(stored.available[0].output.token_amount, 300);
}

pub async fn test_insert_outputs_preserved_by_set_tokens_outputs(store: &dyn TokenOutputStore) {
    // Add initial outputs
    let token1 = create_token_outputs(1, vec![100]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    // Refresh starts
    let refresh_start = store.now().await.unwrap();

    // Small delay to ensure the new output is added AFTER refresh_start
    platform_utils::tokio::time::sleep(Duration::from_millis(10)).await;

    // While refresh is in progress, a new output arrives
    let token1_new = create_token_outputs(1, vec![200]);
    store.update_token_outputs(&[], &token1_new).await.unwrap();

    // Refresh completes with stale data (doesn't include the 200 output)
    let token1_stale = create_token_outputs(1, vec![100]);
    store
        .set_tokens_outputs(&token1_stale, refresh_start)
        .await
        .unwrap();

    // The 200 output should be preserved because it was added after refresh started
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 2);
    let amounts: Vec<u128> = stored
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    assert!(amounts.contains(&100));
    assert!(
        amounts.contains(&200),
        "Output added after refresh started should be preserved"
    );
}

pub async fn test_spent_outputs_not_restored_by_set_tokens_outputs(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    // Reserve output-token-1-100 for payment
    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    // Finalize (marks as spent)
    store.finalize_reservation(&reservation.id).await.unwrap();

    // Verify only 200 remains
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 1);
    assert_eq!(stored.available[0].output.token_amount, 200);

    // Simulate a stale refresh that tries to bring back the spent output
    let refresh_start = past_refresh_start(store).await;
    let token1_stale = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1_stale, refresh_start)
        .await
        .unwrap();

    // The spent 100 output should NOT be restored
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 2);
    let amounts: Vec<u128> = stored
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    assert!(amounts.contains(&200));
    assert!(amounts.contains(&300));
    assert!(
        !amounts.contains(&100),
        "Spent output should not be restored by stale refresh"
    );
}

pub async fn test_finalize_swap_marks_spent_and_tracks_completion(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    // Reserve for swap
    let reservation = store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(600))],
            ReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    // Finalize swap
    store.finalize_reservation(&reservation.id).await.unwrap();

    // Insert new outputs (simulating swap result)
    let token1_new = create_token_outputs(1, vec![600]);
    store.update_token_outputs(&[], &token1_new).await.unwrap();

    // Verify only the new output exists
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 1);
    assert_eq!(stored.available[0].output.token_amount, 600);

    // A refresh that started before the swap should be skipped
    let old_refresh = past_refresh_start(store).await;
    let token1_stale = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1_stale, old_refresh)
        .await
        .unwrap();

    // The 600 output should still be there (skipped due to swap completion)
    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 1);
    assert_eq!(stored.available[0].output.token_amount, 600);
}

/// Stores token-1 outputs of 100 and 200 and reserves the output of 100 for a payment.
async fn reserve_100_for_payment(store: &dyn TokenOutputStore) -> TokenOutputsReservation {
    store
        .set_tokens_outputs(
            &create_token_outputs(1, vec![100, 200]),
            future_refresh_start(store).await,
        )
        .await
        .unwrap();
    store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap()
}

async fn token_1_outputs(store: &dyn TokenOutputStore) -> TokenOutputsPerStatus {
    store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap()
}

async fn token_1_balance(store: &dyn TokenOutputStore) -> u128 {
    store
        .get_token_balances()
        .await
        .unwrap()
        .into_iter()
        .find(|(metadata, _)| metadata.identifier == "token-1")
        .map(|(_, balance)| balance)
        .expect("token-1 is listed")
}

fn sorted_amounts(outputs: &[TokenOutputWithPrevOut]) -> Vec<u128> {
    let mut amounts: Vec<u128> = outputs.iter().map(|o| o.output.token_amount).collect();
    amounts.sort_unstable();
    amounts
}

/// Asserts that token-1's outputs are exactly `amounts`, none of them reserved, and that its
/// balance is their sum.
async fn assert_available(store: &dyn TokenOutputStore, amounts: &[u128]) {
    let mut expected = amounts.to_vec();
    expected.sort_unstable();
    let outputs = token_1_outputs(store).await;
    assert_eq!(sorted_amounts(&outputs.available), expected);
    assert!(outputs.reserved_for_payment.is_empty());
    assert!(outputs.reserved_for_swap.is_empty());
    assert_eq!(token_1_balance(store).await, expected.iter().sum::<u128>());
}

/// The wallet reserves an output for a payment, then applies the transaction that created the
/// output.
pub async fn test_update_token_outputs_skips_reserved_output(store: &dyn TokenOutputStore) {
    let reservation = reserve_100_for_payment(store).await;

    store
        .update_token_outputs(&[], &create_token_outputs(1, vec![100, 300]))
        .await
        .unwrap();

    let outputs = token_1_outputs(store).await;
    assert_eq!(sorted_amounts(&outputs.available), vec![200, 300]);
    assert_eq!(sorted_amounts(&outputs.reserved_for_payment), vec![100]);
    assert_eq!(token_1_balance(store).await, 500);

    store.finalize_reservation(&reservation.id).await.unwrap();
    assert_available(store, &[200, 300]).await;
}

/// The wallet spends an output, then applies the transaction that created the output.
pub async fn test_update_token_outputs_skips_spent_output(store: &dyn TokenOutputStore) {
    let reservation = reserve_100_for_payment(store).await;
    store.finalize_reservation(&reservation.id).await.unwrap();

    store
        .update_token_outputs(&[], &create_token_outputs(1, vec![100, 300]))
        .await
        .unwrap();
    assert_available(store, &[200, 300]).await;

    // The spent marker survives the update, so a refresh that started before the spend still
    // skips the output.
    store
        .set_tokens_outputs(
            &create_token_outputs(1, vec![100, 200, 300]),
            past_refresh_start(store).await,
        )
        .await
        .unwrap();
    assert_available(store, &[200, 300]).await;

    // The marker also survives a refresh that started after the spend, so the store still skips
    // the output when the wallet applies the transaction after that refresh.
    store
        .set_tokens_outputs(
            &create_token_outputs(1, vec![200, 300]),
            future_refresh_start(store).await,
        )
        .await
        .unwrap();
    store
        .update_token_outputs(&[], &create_token_outputs(1, vec![100, 300]))
        .await
        .unwrap();
    assert_available(store, &[200, 300]).await;
}

pub async fn test_remove_token_outputs_by_prev_tx_ref(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200, 300]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    store
        .update_token_outputs(
            &[("tx-hash-token-1-200".to_string(), 0)],
            &TokenOutputs::default(),
        )
        .await
        .unwrap();

    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 2);
    let mut amounts: Vec<u128> = stored
        .available
        .iter()
        .map(|o| o.output.token_amount)
        .collect();
    amounts.sort_unstable();
    assert_eq!(amounts, vec![100, 300]);
}

pub async fn test_remove_token_outputs_prevents_refresh_re_add(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    store
        .update_token_outputs(
            &[("tx-hash-token-1-100".to_string(), 0)],
            &TokenOutputs::default(),
        )
        .await
        .unwrap();

    // A refresh whose start time is before the removal should not re-add it,
    // because the spent marker is newer than the refresh start.
    let old_refresh = past_refresh_start(store).await;
    let token1_refresh = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1_refresh, old_refresh)
        .await
        .unwrap();

    let stored = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(stored.available.len(), 1);
    assert_eq!(stored.available[0].output.token_amount, 200);
}

/// A reservation spanning several tokens either takes every token's outputs or
/// none of them. Here the second token cannot cover its target, so the first
/// token's outputs must be left untouched rather than stranded as reserved.
pub async fn test_multi_token_reservation_rolls_back_on_shortfall(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    let token2 = create_token_outputs(2, vec![50]);
    store
        .set_tokens_outputs(
            &merge_token_outputs([token1, token2]),
            future_refresh_start(store).await,
        )
        .await
        .unwrap();

    let result = store
        .reserve_token_outputs(
            &[
                ("token-1".to_string(), ReservationTarget::MinTotalValue(300)),
                // More than token-2 holds.
                ("token-2".to_string(), ReservationTarget::MinTotalValue(999)),
            ],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(
        result.is_err(),
        "shortfall on one token must fail the whole reservation"
    );

    // Neither token may be left holding a partial reservation.
    for token_id in ["token-1", "token-2"] {
        let stored = store
            .get_token_outputs(GetTokenOutputsFilter::Identifier(token_id))
            .await
            .unwrap();
        assert!(
            stored.reserved_for_payment.is_empty(),
            "{token_id} kept outputs reserved after a failed multi-token reservation"
        );
    }
    let stored1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert_eq!(
        stored1.available.len(),
        2,
        "token-1 outputs returned to the pool"
    );
    assert_eq!(stored1.available_balance(), 300);
}

/// The same rollback when the shortfall is on the first token listed: nothing is
/// reserved even though a later token could have been satisfied.
pub async fn test_multi_token_reservation_rolls_back_on_first_token(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![10]);
    let token2 = create_token_outputs(2, vec![500, 1000]);
    store
        .set_tokens_outputs(
            &merge_token_outputs([token1, token2]),
            future_refresh_start(store).await,
        )
        .await
        .unwrap();

    let result = store
        .reserve_token_outputs(
            &[
                ("token-1".to_string(), ReservationTarget::MinTotalValue(999)),
                ("token-2".to_string(), ReservationTarget::MinTotalValue(500)),
            ],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(result.is_err());

    let stored2 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-2"))
        .await
        .unwrap();
    assert!(
        stored2.reserved_for_payment.is_empty(),
        "token-2 reserved despite the reservation failing"
    );
    assert_eq!(stored2.available.len(), 2);
}

/// A reservation naming a token the store has never seen fails without reserving
/// the tokens it does know about.
pub async fn test_multi_token_reservation_rolls_back_on_unknown_token(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    store
        .set_tokens_outputs(&token1, future_refresh_start(store).await)
        .await
        .unwrap();

    let result = store
        .reserve_token_outputs(
            &[
                ("token-1".to_string(), ReservationTarget::MinTotalValue(100)),
                ("token-9".to_string(), ReservationTarget::MinTotalValue(1)),
            ],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(result.is_err());

    let stored1 = store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert!(stored1.reserved_for_payment.is_empty());
    assert_eq!(stored1.available.len(), 2);
}

/// A successful multi-token reservation takes every token's outputs, and
/// cancelling returns each output to its own token's pool.
pub async fn test_multi_token_reservation_cancel_restores_every_token(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    let token2 = create_token_outputs(2, vec![500, 1000]);
    store
        .set_tokens_outputs(
            &merge_token_outputs([token1, token2]),
            future_refresh_start(store).await,
        )
        .await
        .unwrap();

    let reservation = store
        .reserve_token_outputs(
            &[
                ("token-1".to_string(), ReservationTarget::MinTotalValue(100)),
                ("token-2".to_string(), ReservationTarget::MinTotalValue(500)),
            ],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    // One reservation covering both tokens.
    let reserved_tokens = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_identifier.clone())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(reserved_tokens.len(), 2, "reservation spans both tokens");

    store.cancel_reservation(&reservation.id).await.unwrap();

    for (token_id, expected) in [("token-1", 2), ("token-2", 2)] {
        let stored = store
            .get_token_outputs(GetTokenOutputsFilter::Identifier(token_id))
            .await
            .unwrap();
        assert_eq!(
            stored.available.len(),
            expected,
            "{token_id} outputs not restored by cancel"
        );
        assert!(stored.reserved_for_payment.is_empty());
    }
}

/// Finalizing a multi-token reservation spends every token's outputs, and a stale
/// refresh still reporting them must not bring any of them back.
pub async fn test_multi_token_reservation_finalize_spends_every_token(
    store: &dyn TokenOutputStore,
) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    let token2 = create_token_outputs(2, vec![500, 1000]);
    let all = merge_token_outputs([token1, token2]);
    store
        .set_tokens_outputs(&all, future_refresh_start(store).await)
        .await
        .unwrap();

    let reservation = store
        .reserve_token_outputs(
            &[
                ("token-1".to_string(), ReservationTarget::MinTotalValue(100)),
                ("token-2".to_string(), ReservationTarget::MinTotalValue(500)),
            ],
            ReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();
    let spent = reservation.token_outputs.prev_outpoints();
    assert_eq!(spent.len(), 2, "one output taken from each token");
    store.finalize_reservation(&reservation.id).await.unwrap();

    // Both tokens lost exactly their reserved output.
    for (token_id, expected) in [("token-1", 1), ("token-2", 1)] {
        let stored = store
            .get_token_outputs(GetTokenOutputsFilter::Identifier(token_id))
            .await
            .unwrap();
        assert_eq!(stored.available.len(), expected);
        assert!(stored.reserved_for_payment.is_empty());
    }

    // A refresh that started before the spend is stale, so it must not resurrect
    // either token's spent output.
    store
        .set_tokens_outputs(&all, past_refresh_start(store).await)
        .await
        .unwrap();

    for token_id in ["token-1", "token-2"] {
        let stored = store
            .get_token_outputs(GetTokenOutputsFilter::Identifier(token_id))
            .await
            .unwrap();
        for output in &stored.available {
            assert!(
                !spent.contains(&(output.prev_tx_hash.clone(), output.prev_tx_vout)),
                "{token_id} resurrected a finalized output"
            );
        }
    }
}

/// Reserving by outpoints is all-or-nothing too: one unknown outpoint fails the
/// whole call, and the outputs already taken from earlier tokens go back to their
/// pools rather than staying reserved.
pub async fn test_reserve_by_outpoints_rolls_back_on_missing(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100, 200]);
    let token2 = create_token_outputs(2, vec![500]);
    let all = merge_token_outputs([token1, token2]);
    store
        .set_tokens_outputs(&all, future_refresh_start(store).await)
        .await
        .unwrap();

    let mut outpoints = all.prev_outpoints().into_iter().collect::<Vec<_>>();
    outpoints.push(("does-not-exist".to_string(), 7));

    let result = store
        .reserve_token_outputs_by_outpoints(&outpoints, ReservationPurpose::Payment)
        .await;
    assert!(
        result.is_err(),
        "a missing outpoint must fail the reservation"
    );

    for (token_id, expected) in [("token-1", 2), ("token-2", 1)] {
        let stored = store
            .get_token_outputs(GetTokenOutputsFilter::Identifier(token_id))
            .await
            .unwrap();
        assert_eq!(
            stored.available.len(),
            expected,
            "{token_id} outputs not restored after a failed outpoint reservation"
        );
        assert!(stored.reserved_for_payment.is_empty());
    }
}

/// Outpoints spanning several tokens are reserved by one call, without being told
/// which tokens they belong to.
#[expect(clippy::similar_names)]
pub async fn test_reserve_by_outpoints_spans_tokens(store: &dyn TokenOutputStore) {
    let token1 = create_token_outputs(1, vec![100]);
    let token2 = create_token_outputs(2, vec![500]);
    let all = merge_token_outputs([token1, token2]);
    store
        .set_tokens_outputs(&all, future_refresh_start(store).await)
        .await
        .unwrap();

    let outpoints = all.prev_outpoints().into_iter().collect::<Vec<_>>();
    let reservation = store
        .reserve_token_outputs_by_outpoints(&outpoints, ReservationPurpose::Payment)
        .await
        .unwrap();

    assert_eq!(reservation.token_outputs.outputs.len(), 2);
    let tokens = reservation
        .token_outputs
        .outputs
        .iter()
        .map(|o| o.output.token_identifier.clone())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(tokens.len(), 2);
    // Metadata must cover every token the reservation holds.
    for token_id in tokens {
        assert!(
            reservation.token_outputs.metadata_for(&token_id).is_some(),
            "reservation missing metadata for {token_id}"
        );
    }
}
