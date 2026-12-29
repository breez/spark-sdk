use std::cmp::Reverse;
use std::str::FromStr;

use bitcoin::hashes::sha256;
use spark_wallet::{Preimage, TransferId, WalletTransfer};
use tracing::warn;

use crate::{
    ClaimHtlcPaymentRequest, ClaimHtlcPaymentResponse, FetchHtlcPaymentsRequest,
    FetchHtlcPaymentsResponse, HtlcPayment,
    error::SdkError,
    models::{Payment, adaptors::own_amount_sat},
    persist::ObjectCacheRepository,
    sdk::BreezSdk,
};

pub(super) async fn claim_htlc_payment(
    sdk: &BreezSdk,
    request: ClaimHtlcPaymentRequest,
) -> Result<ClaimHtlcPaymentResponse, SdkError> {
    let preimage = Preimage::from_hex(&request.preimage)
        .map_err(|_| SdkError::InvalidInput("Invalid preimage".to_string()))?;
    let transfer_id = request
        .transfer_id
        .as_deref()
        .map(TransferId::from_str)
        .transpose()
        .map_err(|e| SdkError::InvalidInput(format!("Invalid transfer id: {e}")))?;
    let payment_hash = preimage.compute_hash();

    let claimable_htlc_transfers = sdk
        .spark_wallet
        .list_claimable_htlc_transfers(Some(&payment_hash.to_string()), None)
        .await?;
    let cache = ObjectCacheRepository::new(sdk.storage.clone());
    let min_amount_sats = match request.min_amount_sats {
        Some(min_amount_sats) => Some(min_amount_sats),
        None => cache.fetch_hodl_invoice_amount(&payment_hash).await?,
    };
    let htlc = claimable_htlc(
        &claimable_htlc_transfers,
        payment_hash,
        transfer_id.as_ref(),
        min_amount_sats,
    )?;

    let transfer = sdk
        .spark_wallet
        .claim_htlc(&preimage, Some(&htlc.id))
        .await?;
    let payment: Payment = transfer.try_into()?;

    // Insert the payment into storage to make it immediately available for listing
    sdk.storage.apply_payment_update(payment.clone()).await?;
    if let Err(e) = cache.delete_hodl_invoice_amount(&payment_hash).await {
        warn!("Failed to delete the amount of a claimed HODL invoice: {e}");
    }

    Ok(ClaimHtlcPaymentResponse { payment })
}

fn claimable_htlc<'a>(
    claimable: &'a [WalletTransfer],
    payment_hash: sha256::Hash,
    transfer_id: Option<&TransferId>,
    min_amount_sats: Option<u64>,
) -> Result<&'a WalletTransfer, SdkError> {
    let transfer = claimable
        .iter()
        .find(|t| {
            t.htlc_preimage_request
                .as_ref()
                .is_some_and(|p| p.payment_hash == payment_hash)
        })
        .ok_or_else(|| {
            SdkError::InvalidInput("No claimable HTLC with the given payment hash".to_string())
        })?;
    if let Some(transfer_id) = transfer_id
        && transfer.id != *transfer_id
    {
        return Err(SdkError::InvalidInput(format!(
            "The claimable HTLC with the given payment hash is {}, not {transfer_id}",
            transfer.id
        )));
    }
    let own_amount_sats = own_amount_sat(transfer);
    if let Some(min_amount_sats) = min_amount_sats
        && own_amount_sats < min_amount_sats
    {
        return Err(SdkError::InvalidInput(format!(
            "The claimable HTLC with the given payment hash pays this wallet {own_amount_sats} \
             sats, less than the minimum of {min_amount_sats} sats"
        )));
    }
    Ok(transfer)
}

pub(super) async fn fetch_htlc_payments(
    sdk: &BreezSdk,
    request: FetchHtlcPaymentsRequest,
) -> Result<FetchHtlcPaymentsResponse, SdkError> {
    let payment_hash = sha256::Hash::from_str(&request.payment_hash)
        .map_err(|e| SdkError::InvalidInput(format!("Invalid payment hash: {e}")))?;
    let transfers = sdk
        .spark_wallet
        .list_htlc_transfers(&payment_hash.to_string())
        .await?;
    Ok(FetchHtlcPaymentsResponse {
        payments: htlc_payments(&transfers)?,
    })
}

fn htlc_payments(transfers: &[WalletTransfer]) -> Result<Vec<HtlcPayment>, SdkError> {
    let mut payments = transfers
        .iter()
        .map(HtlcPayment::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    payments.sort_by_key(|payment| Reverse(payment.timestamp));
    Ok(payments)
}

#[cfg(test)]
mod tests {
    use bitcoin::hashes::Hash;
    use macros::test_all;
    use platform_utils::time::SystemTime;
    use spark_wallet::{
        PreimageRequest, PreimageRequestStatus, PublicKey, Transfer, TransferReceiver,
        TransferStatus, TransferType,
    };

    use super::*;
    use crate::{PaymentType, SparkHtlcStatus};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn pk(fill_byte: u8) -> PublicKey {
        let mut bytes = [fill_byte; 33];
        bytes[0] = 2;
        PublicKey::from_slice(&bytes).unwrap()
    }

    const OURS: u8 = 1;
    const OTHER: u8 = 7;
    const FEE_PAYEE: u8 = 9;

    fn received_htlc(payment_hash: sha256::Hash, created_time: u64) -> WalletTransfer {
        htlc(
            payment_hash,
            created_time,
            pk(OTHER),
            pk(OURS),
            PreimageRequestStatus::WaitingForPreimage,
        )
    }

    fn htlc(
        payment_hash: sha256::Hash,
        created_time: u64,
        sender: PublicKey,
        receiver: PublicKey,
        status: PreimageRequestStatus,
    ) -> WalletTransfer {
        wallet_transfer(
            htlc_transfer(created_time, sender, receiver),
            payment_hash,
            status,
        )
    }

    fn htlc_transfer(created_time: u64, sender: PublicKey, receiver: PublicKey) -> Transfer {
        Transfer {
            id: TransferId::generate(),
            sender_identity_public_key: sender,
            receiver_identity_public_key: receiver,
            status: TransferStatus::SenderKeyTweakPending,
            total_value: 1_000,
            expiry_time: None,
            leaves: Vec::new(),
            created_time: Some(created_time),
            updated_time: Some(created_time),
            transfer_type: TransferType::PreimageSwap,
            spark_invoice: None,
            receivers: vec![TransferReceiver {
                id: String::new(),
                identity_public_key: receiver,
                amount_sats: 1_000,
                completed: false,
            }],
        }
    }

    /// Adds a second receiver that gets `amount_sats` on top of what `transfer` pays.
    fn with_fee_payee(mut transfer: Transfer, amount_sats: u64) -> Transfer {
        transfer.total_value = transfer.total_value.saturating_add(amount_sats);
        transfer.receivers.push(TransferReceiver {
            id: String::new(),
            identity_public_key: pk(FEE_PAYEE),
            amount_sats,
            completed: false,
        });
        transfer
    }

    fn wallet_transfer(
        transfer: Transfer,
        payment_hash: sha256::Hash,
        status: PreimageRequestStatus,
    ) -> WalletTransfer {
        WalletTransfer::from_transfer(
            transfer,
            None,
            Some(PreimageRequest {
                payment_hash,
                status,
                created_time: SystemTime::now(),
                expiry_time: SystemTime::now(),
                preimage: None,
            }),
            pk(OURS),
            pk(2),
        )
    }

    #[test_all]
    fn an_htlc_can_be_claimed_without_a_minimum() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let claimable = [received_htlc(payment_hash, 100)];

        let htlc = claimable_htlc(&claimable, payment_hash, None, None).unwrap();

        assert_eq!(htlc.id, claimable[0].id);
    }

    #[test_all]
    fn a_payment_hash_without_a_claimable_htlc_is_rejected() {
        let claimable = [received_htlc(sha256::Hash::hash(b"another preimage"), 100)];

        let result = claimable_htlc(&claimable, sha256::Hash::hash(b"preimage"), None, None);

        assert!(
            matches!(result, Err(SdkError::InvalidInput(_))),
            "{result:?}"
        );
    }

    #[test_all]
    fn naming_the_claimable_htlc_is_accepted() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let claimable = [received_htlc(payment_hash, 100)];

        let htlc = claimable_htlc(&claimable, payment_hash, Some(&claimable[0].id), None).unwrap();

        assert_eq!(htlc.id, claimable[0].id);
    }

    #[test_all]
    fn naming_another_transfer_is_rejected() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let claimable = [received_htlc(payment_hash, 100)];
        let other = TransferId::generate();

        let result = claimable_htlc(&claimable, payment_hash, Some(&other), None);

        assert!(
            matches!(result, Err(SdkError::InvalidInput(_))),
            "{result:?}"
        );
    }

    #[test_all]
    fn an_htlc_below_the_minimum_is_rejected() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let claimable = [received_htlc(payment_hash, 100)];

        for transfer_id in [None, Some(&claimable[0].id)] {
            let result = claimable_htlc(&claimable, payment_hash, transfer_id, Some(1_001));

            assert!(
                matches!(&result, Err(SdkError::InvalidInput(msg))
                    if msg.contains("1000") && msg.contains("1001")),
                "{result:?}"
            );
        }
    }

    #[test_all]
    fn an_htlc_of_at_least_the_minimum_can_be_claimed() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let claimable = [received_htlc(payment_hash, 100)];

        for amount in [999, 1_000] {
            let htlc = claimable_htlc(&claimable, payment_hash, None, Some(amount)).unwrap();

            assert_eq!(htlc.id, claimable[0].id);
        }
    }

    #[test_all]
    fn only_what_this_wallet_gets_counts_toward_the_minimum() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let transfer = with_fee_payee(htlc_transfer(100, pk(OTHER), pk(OURS)), 9_000);
        let status = PreimageRequestStatus::WaitingForPreimage;
        let claimable = [wallet_transfer(transfer, payment_hash, status)];

        let enough = claimable_htlc(&claimable, payment_hash, None, Some(1_000));
        let too_little = claimable_htlc(&claimable, payment_hash, None, Some(1_001));

        assert!(enough.is_ok(), "{enough:?}");
        assert!(
            matches!(&too_little, Err(SdkError::InvalidInput(msg))
                if msg.contains("1000") && msg.contains("1001") && !msg.contains("10000")),
            "{too_little:?}"
        );
    }

    #[test_all]
    fn htlc_payments_are_listed_newest_first() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let older = received_htlc(payment_hash, 100);
        let newer = received_htlc(payment_hash, 200);
        let expected = [newer.id.to_string(), older.id.to_string()];

        let payments = htlc_payments(&[older, newer]).unwrap();

        let ids: Vec<String> = payments.into_iter().map(|p| p.id).collect();
        assert_eq!(ids, expected);
    }

    #[test_all]
    fn a_received_htlc_keeps_its_id_amount_and_htlc_details() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let transfer = received_htlc(payment_hash, 100);

        let payments = htlc_payments(std::slice::from_ref(&transfer)).unwrap();

        let [payment] = payments.as_slice() else {
            panic!("expected one payment, got {}", payments.len());
        };
        assert_eq!(payment.id, transfer.id.to_string());
        assert_eq!(payment.payment_type, PaymentType::Receive);
        assert_eq!(payment.amount_sats, 1_000);
        assert_eq!(payment.timestamp, 100);
        assert_eq!(payment.htlc_details.payment_hash, payment_hash.to_string());
        assert_eq!(
            payment.htlc_details.status,
            SparkHtlcStatus::WaitingForPreimage
        );
        assert_eq!(payment.htlc_details.preimage, None);
    }

    #[test_all]
    fn an_htlc_that_also_pays_a_fee_shows_what_the_wallet_gets_or_sends() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        // (case, sender, receiver, expected)
        let cases = [
            ("received", pk(OTHER), pk(OURS), 1_000),
            ("sent", pk(OURS), pk(OTHER), 1_020),
        ];
        for (case, sender, receiver, expected) in cases {
            let status = PreimageRequestStatus::WaitingForPreimage;
            let transfer = with_fee_payee(htlc_transfer(100, sender, receiver), 20);
            let transfer = wallet_transfer(transfer, payment_hash, status);

            let payments = htlc_payments(&[transfer]).unwrap();

            assert_eq!(payments[0].amount_sats, expected, "{case}");
        }
    }

    #[test_all]
    fn an_htlc_this_wallet_sent_is_a_send() {
        let transfer = htlc(
            sha256::Hash::hash(b"preimage"),
            100,
            pk(OURS),
            pk(OTHER),
            PreimageRequestStatus::Returned,
        );

        let payments = htlc_payments(&[transfer]).unwrap();

        assert_eq!(payments[0].payment_type, PaymentType::Send);
        assert_eq!(payments[0].htlc_details.status, SparkHtlcStatus::Returned);
    }

    #[test_all]
    fn an_unrecognized_htlc_status_is_an_error() {
        let transfer = htlc(
            sha256::Hash::hash(b"preimage"),
            100,
            pk(OTHER),
            pk(OURS),
            PreimageRequestStatus::Unknown,
        );

        assert!(htlc_payments(&[transfer]).is_err());
    }
}
