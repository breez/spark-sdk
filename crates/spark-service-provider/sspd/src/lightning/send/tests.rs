use super::*;
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use bitcoin::{Amount, OutPoint, TxIn, TxOut, Witness, absolute, transaction};

fn pubkey(byte: u8) -> PublicKey {
    let secp = Secp256k1::new();
    PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[byte; 32]).expect("secret"))
}

fn tx_paying_to(script_pubkey: ScriptBuf) -> Transaction {
    Transaction {
        version: transaction::Version::TWO,
        lock_time: absolute::LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig: ScriptBuf::new(),
            // Irrelevant to the HTLC output match: the timeout lives in the
            // output script.
            sequence: Sequence::from_height(1970),
            witness: Witness::new(),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey,
        }],
    }
}

#[test]
fn fee_policy_combines_base_and_proportional() {
    let policy = LightningSendFeePolicy {
        base_sats: 5,
        ppm: 2_000,
    };
    assert_eq!(policy.fee_for(1_000_000), 2_005);
    assert_eq!(policy.fee_for(0), 5);
}

#[test]
fn idempotency_returns_same_request_and_rejects_reuse() {
    let transfer_id = TransferId::generate();
    let caller = pubkey(1);
    let record = || LightningSendRecord {
        id: "s1".to_string(),
        user_identity_public_key: pubkey(1),
        encoded_invoice: "inv-A".to_string(),
        payment_hash: sha256::Hash::from_byte_array([9u8; 32]),
        amount_sats: 1_000,
        fee_sats: 10,
        user_transfer_id: transfer_id.clone(),
        htlc_address: "bcrt1phtlc".to_string(),
        idempotency_key: Some("key-1".to_string()),
        ln_payment_id: None,
        preimage: None,
        payment_status: SendPaymentStatus::Pending,
        leaves_claimed: false,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };

    assert!(idempotent_send_or_conflict(record(), &caller, &transfer_id, "inv-A").is_ok());

    assert!(matches!(
        idempotent_send_or_conflict(record(), &caller, &TransferId::generate(), "inv-A"),
        Err(LightningSendError::RequestConflict)
    ));
    assert!(matches!(
        idempotent_send_or_conflict(record(), &caller, &transfer_id, "inv-B"),
        Err(LightningSendError::RequestConflict)
    ));
    assert!(matches!(
        idempotent_send_or_conflict(record(), &pubkey(2), &transfer_id, "inv-A"),
        Err(LightningSendError::RequestConflict)
    ));
}

#[test]
fn a_fraction_of_a_sat_is_rounded_up() {
    assert_eq!(send_amount_sats(Some(1_000_001), Some(5)).unwrap(), 1_001);
    assert_eq!(send_amount_sats(Some(1_000_000), None).unwrap(), 1_000);
    assert_eq!(send_amount_sats(None, Some(5)).unwrap(), 5);
    assert!(matches!(
        send_amount_sats(None, None),
        Err(LightningSendError::AmountRequired)
    ));
    assert!(matches!(
        send_amount_sats(None, Some(0)),
        Err(LightningSendError::AmountRequired)
    ));
}

#[test]
fn the_route_fits_before_the_transfer_expires() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let expiring_in =
        |time: Duration| Some((now + time).duration_since(UNIX_EPOCH).unwrap().as_secs());

    assert_eq!(fit_to_expiry(2_080, None, now).unwrap(), 2_080);
    assert_eq!(fit_to_expiry(2_080, Some(0), now).unwrap(), 2_080);
    let sixty_days = Duration::from_hours(60 * 24);
    assert_eq!(
        fit_to_expiry(2_080, expiring_in(sixty_days), now).unwrap(),
        2_080
    );

    let ten_slow_blocks = PREIMAGE_REVEAL_MARGIN + SLOW_BLOCK_INTERVAL * 10;
    assert_eq!(
        fit_to_expiry(2_080, expiring_in(ten_slow_blocks), now).unwrap(),
        10
    );

    assert!(matches!(
        fit_to_expiry(2_080, expiring_in(PREIMAGE_REVEAL_MARGIN), now),
        Err(SendValidationError::ExpiresTooSoon)
    ));
    assert!(matches!(
        fit_to_expiry(2_080, Some(1), now),
        Err(SendValidationError::ExpiresTooSoon)
    ));
}

#[test]
fn a_default_send_transfer_fits_most_routes() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let sixteen_days = (now + Duration::from_hours(16 * 24))
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(
        fit_to_expiry(MAX_ROUTE_CLTV_BLOCKS, Some(sixteen_days), now).unwrap(),
        720
    );
    assert_eq!(
        fit_to_expiry(MAX_ROUTE_CLTV_BLOCKS, None, now).unwrap(),
        MAX_ROUTE_CLTV_BLOCKS
    );
}

#[test]
fn a_leaf_needing_renewal_is_refused() {
    let refund = |timelock: u16| Transaction {
        input: vec![TxIn {
            sequence: Sequence::from_height(timelock),
            ..TxIn::default()
        }],
        ..tx_paying_to(ScriptBuf::new())
    };
    assert!(!refund_timelock_survives_claim(None));
    assert!(!refund_timelock_survives_claim(Some(&refund(100))));
    assert!(!refund_timelock_survives_claim(Some(&refund(199))));
    assert!(refund_timelock_survives_claim(Some(&refund(200))));
}

#[test]
fn a_different_htlc_timeout_changes_the_output() {
    let ssp = pubkey(1);
    let user = pubkey(2);
    let hash = sha256::Hash::hash(b"payment");
    let net = spark::Network::Regtest;

    let expected = create_htlc_taproot_address(
        &hash,
        &ssp,
        Sequence::from_height(EXPECTED_HTLC_TIMELOCK_BLOCKS),
        &user,
        net,
    )
    .expect("reconstruct");
    let shorter =
        create_htlc_taproot_address(&hash, &ssp, Sequence::from_height(1_000), &user, net)
            .expect("reconstruct");
    assert_ne!(expected, shorter);
}

#[test]
fn matching_output_passes_and_mismatch_fails_closed() {
    let ssp = pubkey(1);
    let user = pubkey(2);
    let hash = sha256::Hash::hash(b"payment");
    let net = spark::Network::Regtest;

    let expected = create_htlc_taproot_address(
        &hash,
        &ssp,
        Sequence::from_height(EXPECTED_HTLC_TIMELOCK_BLOCKS),
        &user,
        net,
    )
    .expect("reconstruct");
    let wrong = create_htlc_taproot_address(&hash, &ssp, Sequence::from_height(1_000), &user, net)
        .expect("reconstruct");

    check_refund_output(&tx_paying_to(expected.clone()), &expected).expect("should match");
    assert!(matches!(
        check_refund_output(&tx_paying_to(wrong), &expected),
        Err(SendValidationError::UnexpectedHtlc)
    ));
}
