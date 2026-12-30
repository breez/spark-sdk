use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use chrono::Utc;
use macros::test_all;
use spark::services::{
    PreimageRequestStatus, Transfer, TransferId, TransferReceiver, TransferStatus, TransferType,
};
use spark::ssp::{
    BitcoinNetwork, CurrencyAmount, CurrencyUnit, LightningInvoice, LightningReceiveRequest,
    LightningReceiveRequestStatus, SspTransfer, SspUserRequest,
};

use super::{TransferShare, WalletTransfer};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const OURS: u8 = 1;
const SSP: u8 = 2;
const FEE_PAYEE: u8 = 3;

fn pk(seed: u8) -> PublicKey {
    SecretKey::from_slice(&[seed; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

fn unclaimed(amount_sat: u64) -> TransferShare {
    TransferShare {
        amount_sat,
        claimed: false,
    }
}

/// A 1,000 sat transfer the SSP sent, as the wallet of `OURS` sees it.
fn received(parts: &[(u8, u64)]) -> WalletTransfer {
    let transfer = Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: pk(SSP),
        receiver_identity_public_key: pk(OURS),
        status: TransferStatus::SenderKeyTweakPending,
        total_value: 1_000,
        expiry_time: None,
        leaves: Vec::new(),
        created_time: None,
        updated_time: None,
        transfer_type: TransferType::PreimageSwap,
        spark_invoice: None,
        receivers: parts
            .iter()
            .map(|(seed, amount_sats)| TransferReceiver {
                id: String::new(),
                identity_public_key: pk(*seed),
                amount_sats: *amount_sats,
                completed: false,
            })
            .collect(),
    };
    WalletTransfer::from_transfer(transfer, None, None, pk(OURS), pk(SSP))
}

#[test_all]
fn a_wallet_sees_its_own_share_of_a_split_transfer() {
    for parts in [
        [(OURS, 800), (FEE_PAYEE, 200)],
        [(FEE_PAYEE, 200), (OURS, 800)],
    ] {
        let transfer = received(&parts);

        assert_eq!(transfer.own_share, Some(unclaimed(800)));
        assert_eq!(transfer.total_value_sat, 1_000);
        assert_eq!(
            transfer.claimed().own_share.map(|share| share.claimed),
            Some(true)
        );
    }
}

#[test_all]
fn a_wallet_listed_alone_sees_its_own_share_of_a_larger_transfer() {
    let transfer = received(&[(OURS, 800)]);

    assert_eq!(transfer.own_share, Some(unclaimed(800)));
    assert_eq!(transfer.total_value_sat, 1_000);
}

#[test_all]
fn a_wallet_that_gets_the_whole_transfer_has_no_share() {
    assert_eq!(received(&[]).own_share, None);
    assert_eq!(received(&[(OURS, 1_000)]).own_share, None);
}

#[test_all]
fn a_wallet_that_is_no_receiver_has_no_share() {
    assert_eq!(received(&[(FEE_PAYEE, 1_000)]).own_share, None);
}

fn split_transfer(ssp: PublicKey, payee: PublicKey, ours: PublicKey) -> Transfer {
    let receiver = |identity_public_key, amount_sats| TransferReceiver {
        id: String::new(),
        identity_public_key,
        amount_sats,
        completed: false,
    };
    Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: ssp,
        receiver_identity_public_key: payee,
        status: TransferStatus::SenderKeyTweaked,
        total_value: 10_200,
        expiry_time: None,
        leaves: Vec::new(),
        created_time: None,
        updated_time: None,
        transfer_type: TransferType::PreimageSwap,
        spark_invoice: None,
        receivers: vec![
            receiver(payee, 10_000),
            receiver(ours, 170),
            receiver(ssp, 30),
        ],
    }
}

const PAYMENT_HASH: &str = "0001020304050607080900010203040506070809000102030405060708090102";

fn lightning_receive(status: TransferStatus) -> WalletTransfer {
    let (ssp, ours, partner) = (pk(2), pk(1), pk(3));
    let mut raw = split_transfer(ssp, ours, partner);
    raw.status = status;
    raw.expiry_time = Some(1_800_000_000);
    let amount = CurrencyAmount {
        original_value: 10_200,
        original_unit: CurrencyUnit::Satoshi,
        preferred_currency_unit: CurrencyUnit::Satoshi,
        preferred_currency_value_rounded: 10_200,
    };
    let request = LightningReceiveRequest {
        id: String::new(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        network: BitcoinNetwork::Regtest,
        lightning_request_status: LightningReceiveRequestStatus::InvoiceCreated,
        invoice: LightningInvoice {
            encoded_invoice: String::new(),
            bitcoin_network: BitcoinNetwork::Regtest,
            payment_hash: PAYMENT_HASH.to_string(),
            amount: amount.clone(),
            created_at: Utc::now(),
            invoice_expired_at: Utc::now(),
            memo: None,
        },
        transfer: None,
        lightning_receive_payment_preimage: None,
    };
    let ssp_transfer = SspTransfer {
        total_amount: amount,
        spark_id: None,
        user_request: Some(SspUserRequest::LightningReceiveRequest(request)),
    };
    WalletTransfer::from_transfer(raw, Some(ssp_transfer), None, ours, ssp)
}

#[test_all]
fn a_receive_waiting_for_its_preimage_is_found_by_payment_hash() {
    let held = lightning_receive(TransferStatus::SenderKeyTweakPending)
        .into_held_receive(PAYMENT_HASH)
        .unwrap();

    let request = held.htlc_preimage_request.unwrap();
    assert_eq!(request.payment_hash.to_string(), PAYMENT_HASH);
    assert_eq!(request.status, PreimageRequestStatus::WaitingForPreimage);
    assert_eq!(Some(request.expiry_time), held.expiry_time);
}

#[test_all]
fn only_a_waiting_receive_with_the_payment_hash_is_held() {
    assert!(
        lightning_receive(TransferStatus::SenderKeyTweakPending)
            .into_held_receive(&"11".repeat(32))
            .is_none()
    );
    assert!(
        lightning_receive(TransferStatus::SenderKeyTweaked)
            .into_held_receive(PAYMENT_HASH)
            .is_none()
    );
}

#[test_all]
fn a_wallet_that_only_created_the_invoice_is_not_involved() {
    let transfer = lightning_receive(TransferStatus::SenderKeyTweakPending);

    for wallet in [pk(1), pk(2), pk(3)] {
        assert!(transfer.involves(&wallet));
    }
    assert!(!transfer.involves(&pk(9)));
}
