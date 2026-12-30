use super::*;
use crate::SendOnchainFeeQuote;
use chrono::Utc;
use macros::test_all;
use platform_utils::time::SystemTime;
use spark_wallet::{
    BitcoinNetwork, CoopExitFeeQuote, CoopExitSpeedFeeQuote, CurrencyAmount, CurrencyUnit,
    LightningInvoice, LightningReceiveRequest, LightningReceiveRequestStatus, LightningSendRequest,
    LightningSendRequestStatus, PublicKey, SparkCoopExitRequestStatus, SspTransfer, Transfer,
    TransferId, TransferReceiver,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_a_provider_quote_is_never_an_estimate() {
    // What keeps a real quote distinguishable from a locally derived one.
    // Marking it an estimate would give it an estimate's fee headroom and
    // stop it being refreshed near expiry.
    let speed = || CoopExitSpeedFeeQuote {
        user_fee_sat: 750,
        l1_broadcast_fee_sat: 960,
    };
    let quote: SendOnchainFeeQuote = CoopExitFeeQuote {
        id: "SparkCoopExitFeeQuote:test".to_string(),
        expires_at: 1_787_907_773,
        speed_fast: speed(),
        speed_medium: speed(),
        speed_slow: speed(),
    }
    .into();

    assert!(!quote.is_estimate);
    assert_eq!(quote.id, "SparkCoopExitFeeQuote:test");
    assert_eq!(quote.expires_at, 1_787_907_773);
}

fn pk(fill_byte: u8) -> PublicKey {
    let mut bytes = [fill_byte; 33];
    bytes[0] = 2;
    PublicKey::from_slice(&bytes).unwrap()
}

/// A completed transfer created now, sent from `sender` to `receiver_key`.
fn transfer(sender: PublicKey, receiver_key: PublicKey, transfer_type: TransferType) -> Transfer {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: sender,
        receiver_identity_public_key: receiver_key,
        status: TransferStatus::Completed,
        total_value: 1_010,
        expiry_time: None,
        leaves: Vec::new(),
        created_time: Some(now),
        updated_time: Some(now),
        transfer_type,
        spark_invoice: None,
        receivers: Vec::new(),
    }
}

/// A 10,200 sat payment the SSP split between `payee` and `fee_payee`.
fn fee_bearing_transfer(ssp: PublicKey, payee: PublicKey, fee_payee: PublicKey) -> Transfer {
    let receiver = |identity_public_key, amount_sats| TransferReceiver {
        id: String::new(),
        identity_public_key,
        amount_sats,
        completed: false,
    };
    let mut raw = transfer(ssp, payee, TransferType::PreimageSwap);
    raw.total_value = 10_200;
    raw.receivers = vec![receiver(payee, 10_000), receiver(fee_payee, 200)];
    raw
}

fn waiting_preimage_request() -> PreimageRequest {
    use bitcoin::hashes::{Hash, sha256};

    PreimageRequest {
        payment_hash: sha256::Hash::hash(b"preimage"),
        status: PreimageRequestStatus::WaitingForPreimage,
        created_time: SystemTime::now(),
        expiry_time: SystemTime::now(),
        preimage: None,
    }
}

const SPEC_INVOICE: &str = "lnbc2500u1pvjluezsp5zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zyg3zygspp5qqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqqqsyqcyq5rqwzqfqypqdq5xysxxatsyp3k7enxv4jsxqzpu9qrsgquk0rl77nj30yxdy8j9vdx85fkpmdla2087ne0xh8nhedh8w27kyke0lp53ut353s06fv3qfegext0eh0ymjpf39tuven09sam30g4vgpfna3rh";

#[test_all]
fn a_lightning_receive_that_also_pays_a_fee_records_what_the_wallet_gets() {
    let (ssp, ours, fee_payee) = (pk(2), pk(1), pk(7));
    let amount = CurrencyAmount {
        original_value: 10_200,
        original_unit: CurrencyUnit::Satoshi,
        preferred_currency_unit: CurrencyUnit::Satoshi,
        preferred_currency_value_rounded: 10_200,
    };
    let request = LightningReceiveRequest {
        id: "request".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        network: BitcoinNetwork::Regtest,
        lightning_request_status: LightningReceiveRequestStatus::TransferCompleted,
        invoice: LightningInvoice {
            encoded_invoice: SPEC_INVOICE.to_string(),
            bitcoin_network: BitcoinNetwork::Regtest,
            payment_hash: "0001020304050607080900010203040506070809000102030405060708090102"
                .to_string(),
            amount: amount.clone(),
            created_at: Utc::now(),
            invoice_expired_at: Utc::now(),
            memo: None,
        },
        transfer: None,
        lightning_receive_payment_preimage: None,
    };
    let wallet_transfer = WalletTransfer::from_transfer(
        fee_bearing_transfer(ssp, ours, fee_payee),
        Some(SspTransfer {
            total_amount: amount,
            spark_id: None,
            user_request: Some(SspUserRequest::LightningReceiveRequest(request)),
        }),
        Some(waiting_preimage_request()),
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.payment_type, PaymentType::Receive);
    assert_eq!(payment.method, PaymentMethod::Lightning);
    assert!(matches!(
        payment.details,
        Some(PaymentDetails::Lightning { .. })
    ));
    assert_eq!(payment.amount, 10_000);
    assert_eq!(payment.fees, 200);
}

#[test_all]
fn a_receive_without_an_ssp_request_records_what_the_wallet_gets() {
    let (ssp, ours, other, fee_payee) = (pk(2), pk(1), pk(7), pk(9));
    // (case, sender, has details)
    let cases = [("spark htlc", other, true), ("lightning", ssp, false)];
    for (case, sender, has_details) in cases {
        let wallet_transfer = WalletTransfer::from_transfer(
            fee_bearing_transfer(sender, ours, fee_payee),
            None,
            Some(waiting_preimage_request()),
            ours,
            ssp,
        );

        let payment = Payment::try_from(wallet_transfer).unwrap();

        assert_eq!(payment.payment_type, PaymentType::Receive, "{case}");
        assert_eq!(payment.details.is_some(), has_details, "{case}");
        assert_eq!(payment.amount, 10_000, "{case}");
        assert_eq!(payment.fees, 0, "{case}");
    }
}

#[test_all]
fn a_sent_transfer_that_pays_part_back_records_its_total() {
    let (ssp, ours, other) = (pk(2), pk(1), pk(7));
    let mut raw = transfer(ours, other, TransferType::Transfer);
    raw.total_value = 1_000;
    raw.receivers = vec![
        TransferReceiver {
            id: String::new(),
            identity_public_key: other,
            amount_sats: 800,
            completed: false,
        },
        TransferReceiver {
            id: String::new(),
            identity_public_key: ours,
            amount_sats: 200,
            completed: false,
        },
    ];

    let payment =
        Payment::try_from(WalletTransfer::from_transfer(raw, None, None, ours, ssp)).unwrap();

    assert_eq!(payment.payment_type, PaymentType::Send);
    assert_eq!(payment.amount, 1_000);
}

#[test_all]
fn a_spark_receive_records_what_the_wallet_gets_of_a_larger_transfer() {
    let (ssp, ours, sender, other) = (pk(2), pk(1), pk(7), pk(9));
    let part = |identity_public_key, amount_sats| TransferReceiver {
        id: String::new(),
        identity_public_key,
        amount_sats,
        completed: false,
    };
    // (case, the receiver the deprecated field names, the receivers listed)
    let cases = [
        ("listed alone", ours, vec![part(ours, 1)]),
        (
            "listed last",
            ours,
            vec![part(other, 1_000_000), part(ours, 1)],
        ),
        (
            "named by the list only",
            other,
            vec![part(other, 1_000_000), part(ours, 1)],
        ),
    ];
    for (case, named_receiver, receivers) in cases {
        let mut raw = transfer(sender, named_receiver, TransferType::Transfer);
        raw.total_value = 1_000_001;
        raw.receivers = receivers;

        let payment =
            Payment::try_from(WalletTransfer::from_transfer(raw, None, None, ours, ssp)).unwrap();

        assert_eq!(payment.payment_type, PaymentType::Receive, "{case}");
        assert_eq!(payment.method, PaymentMethod::Spark, "{case}");
        assert_eq!(payment.status, PaymentStatus::Completed, "{case}");
        assert_eq!(payment.amount, 1, "{case}");
        assert_eq!(payment.fees, 0, "{case}");
    }
}

#[test_all]
fn a_receive_completes_once_this_wallet_claims_its_part() {
    let (ssp, ours, sender, other) = (pk(2), pk(1), pk(7), pk(9));
    let part = |identity_public_key, amount_sats, completed| TransferReceiver {
        id: String::new(),
        identity_public_key,
        amount_sats,
        completed,
    };
    // (case, the receivers listed, the status expected)
    let cases = [
        (
            "nobody claimed",
            vec![part(ours, 1_000, false), part(other, 1, false)],
            PaymentStatus::Pending,
        ),
        (
            "only the other receiver claimed",
            vec![part(ours, 1_000, false), part(other, 1, true)],
            PaymentStatus::Pending,
        ),
        (
            "only this wallet claimed",
            vec![part(ours, 1_000, true), part(other, 1, false)],
            PaymentStatus::Completed,
        ),
        (
            "this wallet claimed and is listed alone",
            vec![part(ours, 1_000, true)],
            PaymentStatus::Completed,
        ),
    ];
    for (case, receivers, expected) in cases {
        let mut raw = transfer(sender, ours, TransferType::Transfer);
        raw.status = TransferStatus::SenderKeyTweaked;
        raw.total_value = 1_001;
        raw.receivers = receivers;

        let payment =
            Payment::try_from(WalletTransfer::from_transfer(raw, None, None, ours, ssp)).unwrap();

        assert_eq!(payment.status, expected, "{case}");
        assert_eq!(payment.amount, 1_000, "{case}");
    }
}

#[test_all]
fn a_spark_receive_with_no_receivers_listed_records_the_total() {
    let (ssp, ours, sender) = (pk(2), pk(1), pk(7));
    let raw = transfer(sender, ours, TransferType::Transfer);

    let payment =
        Payment::try_from(WalletTransfer::from_transfer(raw, None, None, ours, ssp)).unwrap();

    assert_eq!(payment.payment_type, PaymentType::Receive);
    assert_eq!(payment.status, PaymentStatus::Completed);
    assert_eq!(payment.amount, 1_010);
}

#[test_all]
fn a_lightning_send_whose_details_fail_to_map_is_pending_with_its_amount() {
    let (ours, ssp) = (pk(1), pk(2));
    let request = LightningSendRequest {
        id: "request".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        network: BitcoinNetwork::Regtest,
        encoded_invoice: "not an invoice".to_string(),
        fee: CurrencyAmount {
            original_value: 10,
            original_unit: CurrencyUnit::Satoshi,
            preferred_currency_unit: CurrencyUnit::Satoshi,
            preferred_currency_value_rounded: 10,
        },
        idempotency_key: "key".to_string(),
        status: LightningSendRequestStatus::LightningPaymentSucceeded,
        transfer: None,
        lightning_send_payment_preimage: None,
    };
    let wallet_transfer = WalletTransfer::from_transfer(
        transfer(ours, ssp, TransferType::PreimageSwap),
        Some(SspTransfer {
            total_amount: request.fee.clone(),
            spark_id: None,
            user_request: Some(SspUserRequest::LightningSendRequest(request)),
        }),
        None,
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert!(payment.details.is_none());
    assert_eq!(payment.method, PaymentMethod::Lightning);
    assert_eq!(payment.payment_type, PaymentType::Send);
    // Pending so reconciliation re-fetches it until its details map.
    assert_eq!(payment.status, PaymentStatus::Pending);
    assert_eq!(payment.amount, 1_000);
    assert_eq!(payment.fees, 10);
}

#[test_all]
fn a_spark_transfer_with_an_invalid_invoice_is_a_pending_payment() {
    let (ours, other, ssp) = (pk(1), pk(7), pk(2));
    let mut raw = transfer(other, ours, TransferType::Transfer);
    raw.spark_invoice = Some("not an invoice".to_string());
    let wallet_transfer = WalletTransfer::from_transfer(raw, None, None, ours, ssp);

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert!(payment.details.is_none());
    assert_eq!(payment.method, PaymentMethod::Spark);
    assert_eq!(payment.payment_type, PaymentType::Receive);
    assert_eq!(payment.status, PaymentStatus::Pending);
    assert_eq!(payment.amount, 1_010);
}

#[test_all]
fn a_spark_htlc_with_an_unknown_preimage_status_is_pending_without_details() {
    use bitcoin::hashes::{Hash, sha256};

    let (ours, other, ssp) = (pk(1), pk(7), pk(2));
    let preimage_request = PreimageRequest {
        payment_hash: sha256::Hash::hash(b"preimage"),
        status: PreimageRequestStatus::Unknown,
        created_time: SystemTime::now(),
        expiry_time: SystemTime::now(),
        preimage: None,
    };
    let wallet_transfer = WalletTransfer::from_transfer(
        transfer(other, ours, TransferType::PreimageSwap),
        None,
        Some(preimage_request),
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    // No HTLC details, so an `htlc_status` filter can't list it as claimable.
    assert!(payment.details.is_none());
    assert_eq!(payment.method, PaymentMethod::Spark);
    assert_eq!(payment.status, PaymentStatus::Pending);
}

#[test_all]
fn an_unknown_preimage_status_with_a_known_preimage_is_preimage_shared() {
    use bitcoin::hashes::{Hash, sha256};

    let preimage_request = PreimageRequest {
        payment_hash: sha256::Hash::hash(b"preimage"),
        status: PreimageRequestStatus::Unknown,
        created_time: SystemTime::now(),
        expiry_time: SystemTime::now(),
        preimage: None,
    };
    let preimage = "00".repeat(32);

    let details = htlc_details_from_preimage_request(&preimage_request, Some(&preimage)).unwrap();

    assert_eq!(details.status, SparkHtlcStatus::PreimageShared);
    assert_eq!(details.preimage, Some(preimage));
}

/// BOLT11's specification example: 2500u, so `250_000` sats.
// A fee-bearing send also pays partner fee payees, which the SSP's own fee
// does not cover: everything sent beyond the invoice amount is fees.
#[test_all]
fn a_send_pays_the_invoice_amount_and_the_rest_is_fees() {
    assert_eq!(
        lightning_send_fee_and_amount(252_000, 251_000, 1_500, SPEC_INVOICE),
        (2_000, 250_000)
    );
    // Unquoted, the result is unchanged.
    assert_eq!(
        lightning_send_fee_and_amount(251_500, 251_500, 1_500, SPEC_INVOICE),
        (1_500, 250_000)
    );
}

#[test_all]
fn an_amountless_send_pays_what_the_ssp_received_less_its_fee() {
    // Unquoted, the SSP receives everything.
    assert_eq!(
        lightning_send_fee_and_amount(10_500, 10_500, 500, "not an invoice"),
        (500, 10_000)
    );
    // Quoted, the partner fee payees receive the rest: 3_068 sent, the SSP
    // received 3_017 of it and kept 17.
    assert_eq!(
        lightning_send_fee_and_amount(3_068, 3_017, 17, "not an invoice"),
        (68, 3_000)
    );
}

/// A Lightning send to the SSP that the operators hold leaves for, with the
/// transfer in `status`.
fn committed_lightning_send(status: TransferStatus) -> WalletTransfer {
    use bitcoin::hashes::{Hash, sha256};

    let (ours, ssp) = (pk(1), pk(2));
    let mut raw = transfer(ours, ssp, TransferType::PreimageSwap);
    raw.status = status;
    let preimage_request = PreimageRequest {
        payment_hash: sha256::Hash::hash(b"preimage"),
        status: PreimageRequestStatus::WaitingForPreimage,
        created_time: SystemTime::now(),
        expiry_time: SystemTime::now(),
        preimage: None,
    };
    WalletTransfer::from_transfer(raw, None, Some(preimage_request), ours, ssp)
}

const BOLT11: &str = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";

#[test_all]
fn a_lightning_send_whose_ssp_request_failed_is_pending_with_its_invoice() {
    let wallet_transfer = committed_lightning_send(TransferStatus::SenderKeyTweakPending);
    let id = wallet_transfer.id.to_string();

    let payment = Payment::from_committed_lightning_send(wallet_transfer, BOLT11, 1_000).unwrap();

    assert_eq!(payment.id, id);
    assert_eq!(payment.payment_type, PaymentType::Send);
    assert_eq!(payment.method, PaymentMethod::Lightning);
    assert_eq!(payment.status, PaymentStatus::Pending);
    // The transfer moved 1,010 sats: the amount and the fee.
    assert_eq!(payment.amount, 1_000);
    assert_eq!(payment.fees, 10);
    let Some(PaymentDetails::Lightning {
        invoice,
        htlc_details,
        ..
    }) = payment.details
    else {
        panic!("expected lightning details");
    };
    assert_eq!(invoice, BOLT11);
    assert_eq!(htlc_details.status, SparkHtlcStatus::WaitingForPreimage);
    assert!(htlc_details.preimage.is_none());
}

#[test_all]
fn a_lightning_send_whose_leaves_came_back_is_failed() {
    let wallet_transfer = committed_lightning_send(TransferStatus::Returned);

    let payment = Payment::from_committed_lightning_send(wallet_transfer, BOLT11, 1_000).unwrap();

    assert_eq!(payment.status, PaymentStatus::Failed);
}

fn coop_exit(withdrawal_address: &str, raw_coop_exit_transaction: &str) -> CoopExitRequest {
    CoopExitRequest {
        id: "request".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        network: BitcoinNetwork::Regtest,
        fee: CurrencyAmount::default(),
        withdrawal_address: withdrawal_address.to_string(),
        l1_broadcast_fee: CurrencyAmount::default(),
        exit_status: SparkCoopExitRequestStatus::Succeeded,
        exit_expired_at: Utc::now(),
        raw_connector_transaction: String::new(),
        raw_coop_exit_transaction: raw_coop_exit_transaction.to_string(),
        coop_exit_txid: "exit_txid".to_string(),
        transfer: None,
    }
}

fn regtest_address(key: PublicKey) -> Address {
    Address::p2wpkh(
        &bitcoin::CompressedPublicKey(key),
        bitcoin::Network::Regtest,
    )
}

fn exit_transaction_hex(addresses: &[&Address]) -> String {
    let transaction = Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn::default()],
        output: addresses
            .iter()
            .map(|address| bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: address.script_pubkey(),
            })
            .collect(),
    };
    bitcoin::consensus::encode::serialize_hex(&transaction)
}

#[test_all]
fn a_withdrawal_carries_its_address_and_the_index_of_its_payout_output() {
    let (ours, ssp) = (pk(1), pk(2));
    let address = regtest_address(pk(7));
    let raw_transaction = exit_transaction_hex(&[&regtest_address(ssp), &address]);
    let wallet_transfer = WalletTransfer::from_transfer(
        transfer(ours, ssp, TransferType::CooperativeExit),
        Some(SspTransfer {
            total_amount: CurrencyAmount::default(),
            spark_id: None,
            user_request: Some(SspUserRequest::CoopExitRequest(coop_exit(
                &address.to_string(),
                &raw_transaction,
            ))),
        }),
        None,
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    let Some(PaymentDetails::Withdraw {
        tx_id,
        vout,
        destination_address,
    }) = payment.details
    else {
        panic!("expected withdraw details, got {:?}", payment.details);
    };
    assert_eq!(tx_id, "exit_txid");
    assert_eq!(vout, 1);
    assert_eq!(destination_address, address.to_string());
}

#[test_all]
fn a_withdrawal_without_a_payout_output_has_no_details() {
    let (ours, ssp) = (pk(1), pk(2));
    let address = regtest_address(pk(7));
    let raw_transaction = exit_transaction_hex(&[&regtest_address(ssp)]);
    let wallet_transfer = WalletTransfer::from_transfer(
        transfer(ours, ssp, TransferType::CooperativeExit),
        Some(SspTransfer {
            total_amount: CurrencyAmount::default(),
            spark_id: None,
            user_request: Some(SspUserRequest::CoopExitRequest(coop_exit(
                &address.to_string(),
                &raw_transaction,
            ))),
        }),
        None,
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.method, PaymentMethod::Withdraw);
    assert!(payment.details.is_none(), "{:?}", payment.details);
}

#[test_all]
fn no_output_index_without_an_output_to_the_withdrawal_address() {
    let address = regtest_address(pk(7));
    let raw_transaction = exit_transaction_hex(&[&regtest_address(pk(2))]);

    let vout = withdrawal_vout(&coop_exit(&address.to_string(), &raw_transaction));

    assert_eq!(vout, None);
}

#[test_all]
fn the_payout_to_a_silent_payment_address_is_output_zero() {
    let address = SilentPaymentAddress::new(pk(1), pk(7), SparkNetwork::Regtest);
    let raw_transaction = exit_transaction_hex(&[&regtest_address(pk(2))]);

    let vout = withdrawal_vout(&coop_exit(&address.to_string(), &raw_transaction));

    assert_eq!(vout, Some(0));
}

#[test_all]
fn no_output_index_when_the_exit_transaction_does_not_decode() {
    let address = SilentPaymentAddress::new(pk(1), pk(7), SparkNetwork::Regtest);

    let vout = withdrawal_vout(&coop_exit(&address.to_string(), "not a transaction"));

    assert_eq!(vout, None);
}

fn receiver(key: PublicKey, amount_sats: u64, completed: bool) -> TransferReceiver {
    TransferReceiver {
        id: String::new(),
        identity_public_key: key,
        amount_sats,
        completed,
    }
}

/// A 10,200 sat payment the SSP split between the payee, `fee_payee` and
/// itself, with only `fee_payee`'s share claimed so far.
fn payment_split_with_the_ssp(ssp: PublicKey, payee: PublicKey, fee_payee: PublicKey) -> Transfer {
    let mut raw = transfer(ssp, payee, TransferType::PreimageSwap);
    raw.status = TransferStatus::SenderKeyTweaked;
    raw.total_value = 10_200;
    raw.receivers = vec![
        receiver(payee, 10_000, false),
        receiver(fee_payee, 170, true),
        receiver(ssp, 30, false),
    ];
    raw
}

#[test_all]
fn a_claimed_fee_share_is_a_completed_receive_of_the_share() {
    let (ssp, payee, ours) = (pk(2), pk(7), pk(1));
    let wallet_transfer = WalletTransfer::from_transfer(
        payment_split_with_the_ssp(ssp, payee, ours),
        None,
        None,
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.payment_type, PaymentType::Receive);
    assert_eq!(payment.status, PaymentStatus::Completed);
    assert_eq!(payment.amount, 170);
    assert_eq!(payment.fees, 0);
    assert_eq!(payment.method, PaymentMethod::Spark);
}

/// The payee's claimed share of a receive whose SSP request the wallet
/// could not look up: it is kept pending, not read as a fee share.
#[test_all]
fn a_share_whose_ssp_request_is_unknown_is_not_a_fee_share() {
    let (ssp, payee, fee_payee) = (pk(2), pk(1), pk(7));
    for (ours, share) in [(payee, 10_000), (fee_payee, 170)] {
        let mut raw = payment_split_with_the_ssp(ssp, payee, fee_payee);
        for receiver in &mut raw.receivers {
            receiver.completed = true;
        }
        let mut wallet_transfer = WalletTransfer::from_transfer(raw, None, None, ours, ssp);
        wallet_transfer.user_request_unknown = true;

        let payment = Payment::try_from(wallet_transfer).unwrap();

        assert_eq!(payment.status, PaymentStatus::Pending);
        assert_eq!(payment.amount, share, "only this wallet's share reaches it");
    }
}

/// A share this wallet holds the HTLC for is the payee's own receive.
#[test_all]
fn a_share_with_this_wallets_htlc_is_not_a_fee_share() {
    use bitcoin::hashes::{Hash, sha256};

    let (ssp, ours, fee_payee) = (pk(2), pk(1), pk(7));
    let preimage_request = PreimageRequest {
        payment_hash: sha256::Hash::hash(b"preimage"),
        status: PreimageRequestStatus::WaitingForPreimage,
        created_time: SystemTime::now(),
        expiry_time: SystemTime::now(),
        preimage: None,
    };
    let mut raw = payment_split_with_the_ssp(ssp, ours, fee_payee);
    for receiver in &mut raw.receivers {
        receiver.completed = true;
    }
    let wallet_transfer =
        WalletTransfer::from_transfer(raw, None, Some(preimage_request), ours, ssp);

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.status, PaymentStatus::Pending);
}

/// The payee's side of a fee-bearing receive another wallet attested for,
/// such as an LNURL server: the operators keep its HTLC with the attestor.
#[test_all]
fn a_receive_attested_for_the_payee_completes_once_its_share_is_claimed() {
    let (ssp, ours, fee_payee) = (pk(2), pk(1), pk(7));
    let mut raw = payment_split_with_the_ssp(ssp, ours, fee_payee);
    for receiver in &mut raw.receivers {
        if receiver.identity_public_key == ours {
            receiver.completed = true;
        }
    }
    let amount = CurrencyAmount {
        original_value: 10_200,
        original_unit: CurrencyUnit::Satoshi,
        preferred_currency_unit: CurrencyUnit::Satoshi,
        preferred_currency_value_rounded: 10_200,
    };
    let request = LightningReceiveRequest {
        id: "request".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        network: BitcoinNetwork::Regtest,
        lightning_request_status: LightningReceiveRequestStatus::TransferCompleted,
        invoice: LightningInvoice {
            encoded_invoice: SPEC_INVOICE.to_string(),
            bitcoin_network: BitcoinNetwork::Regtest,
            payment_hash: "0001020304050607080900010203040506070809000102030405060708090102"
                .to_string(),
            amount: amount.clone(),
            created_at: Utc::now(),
            invoice_expired_at: Utc::now(),
            memo: None,
        },
        transfer: None,
        lightning_receive_payment_preimage: Some("11".repeat(32)),
    };
    let wallet_transfer = WalletTransfer::from_transfer(
        raw,
        Some(SspTransfer {
            total_amount: amount,
            spark_id: None,
            user_request: Some(SspUserRequest::LightningReceiveRequest(request)),
        }),
        None,
        ours,
        ssp,
    );

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.status, PaymentStatus::Completed);
    assert_eq!(payment.method, PaymentMethod::Lightning);
    assert_eq!(payment.amount, 10_000);
    assert_eq!(payment.fees, 200);
    let Some(PaymentDetails::Lightning { htlc_details, .. }) = payment.details else {
        panic!("expected Lightning details, got {:?}", payment.details);
    };
    assert_eq!(htlc_details.status, SparkHtlcStatus::PreimageShared);
}

#[test_all]
fn an_unclaimed_fee_share_is_pending() {
    let (ssp, payee, ours) = (pk(2), pk(7), pk(1));
    let mut raw = payment_split_with_the_ssp(ssp, payee, ours);
    raw.receivers[1].completed = false;
    let wallet_transfer = WalletTransfer::from_transfer(raw, None, None, ours, ssp);

    let payment = Payment::try_from(wallet_transfer).unwrap();

    assert_eq!(payment.status, PaymentStatus::Pending);
    assert_eq!(payment.amount, 170);
}

#[test_all]
fn a_transfer_with_one_receiver_is_not_a_fee_share() {
    let (ours, other, ssp) = (pk(1), pk(7), pk(2));
    let mut raw = transfer(other, ours, TransferType::Transfer);
    raw.receivers = vec![receiver(ours, 1_010, true)];
    let wallet_transfer = WalletTransfer::from_transfer(raw, None, None, ours, ssp);

    assert!(wallet_transfer.own_share.is_none());
    assert_eq!(Payment::try_from(wallet_transfer).unwrap().amount, 1_010);
}
