use super::super::quoted_send_fixtures::{QUOTED, offline_sdk};
use super::*;
use crate::{persist::ObjectCacheRepository, signer::EcdsaSignatureBytes};

/// An invoice for 11 sats.
const BOLT11: &str = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";

/// The next sync records what the invoice asks for, and counts what was paid on
/// top of it as fees.
#[tokio::test]
async fn a_client_signed_overpayment_is_recorded_at_the_invoice_amount() {
    let sdk = offline_sdk().await;
    let prepare_transfer = ExternalPrepareTransferRequest {
        transfer_id: QUOTED.to_string(),
        receiver_public_key: Vec::new(),
        leaves: Vec::new(),
        operator_recipients: Vec::new(),
        threshold: 1,
    };
    let signed = ExternalPreparedTransfer {
        operator_packages: Vec::new(),
        new_leaf_keys: Vec::new(),
        transfer_user_signature: EcdsaSignatureBytes { bytes: Vec::new() },
    };

    // It cannot be published offline, which leaves its record for the next sync.
    let result = send_signed(
        &sdk,
        &prepare_transfer,
        &signed,
        BOLT11,
        16,
        25,
        FeePolicy::FeesExcluded,
        None,
    )
    .await;

    assert!(result.is_err());
    let records = ObjectCacheRepository::new(sdk.storage.clone())
        .fetch_pending_lightning_sends()
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].amount_sats, Some(16));
    assert_eq!(records[0].displayed_amount, 11);
    sdk.disconnect().await.unwrap();
}
