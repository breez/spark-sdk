use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use macros::test_all;
use spark::services::{Transfer, TransferId, TransferReceiver, TransferStatus, TransferType};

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

#[test_all]
fn a_wallet_that_only_created_the_invoice_is_not_involved() {
    let transfer = received(&[(OURS, 800), (FEE_PAYEE, 200)]);

    for wallet in [OURS, SSP, FEE_PAYEE] {
        assert!(transfer.involves(&pk(wallet)));
    }
    assert!(!transfer.involves(&pk(9)));
}
