use base64::Engine;
use bitcoin::hashes::{Hash, sha256};
use breez_sdk_common::lnurl::{
    error::LnurlError,
    pay::{AesSuccessActionDataResult, SuccessAction, SuccessActionProcessed},
};
use spark_wallet::SparkWallet;
use std::{str::FromStr, sync::Arc};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use x509_cert::Certificate;
use x509_cert::der::{Decode, asn1::ObjectIdentifier};

use crate::{
    PaymentDetails, WaitForPaymentIdentifier,
    error::SdkError,
    events::{EventListener, SdkEvent},
    models::Payment,
    persist::{Storage, UpdateWatchedAddressPayload},
    utils::deposit_address_watch::now_secs,
    utils::payments::update_balances,
};

/// Looks up the payment matching `identifier` from storage, if present.
///
/// Used as a fast-path check by `wait_for_incoming_payment` — if the
/// payment is already there and complete, callers can short-circuit
/// before starting a poll loop.
/// Returns `Ok(None)` when the row doesn't exist; surfaces real storage
/// errors so callers can bubble them rather than mask them.
pub(crate) async fn maybe_get_payment_from_storage(
    storage: &dyn Storage,
    identifier: &WaitForPaymentIdentifier,
) -> Result<Option<Payment>, SdkError> {
    match identifier {
        WaitForPaymentIdentifier::PaymentId(payment_id) => {
            Ok(storage.get_payment_by_id(payment_id.clone()).await.ok())
        }
        WaitForPaymentIdentifier::LightningReceive { invoice, .. } => {
            Ok(storage.get_payment_by_invoice(invoice.clone()).await?)
        }
    }
}

pub(crate) struct BalanceWatcher {
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
}

impl BalanceWatcher {
    pub(crate) fn new(spark_wallet: Arc<SparkWallet>, storage: Arc<dyn Storage>) -> Self {
        Self {
            spark_wallet,
            storage,
        }
    }
}

#[macros::async_trait]
impl EventListener for BalanceWatcher {
    async fn on_event(&self, event: SdkEvent) {
        match event {
            SdkEvent::PaymentSucceeded { .. } | SdkEvent::ClaimedDeposits { .. } => {
                match update_balances(self.spark_wallet.clone(), self.storage.clone()).await {
                    Ok(_) => info!("Balance updated successfully"),
                    Err(e) => error!("Failed to update balance: {e:?}"),
                }
            }
            _ => {}
        }
    }
}

pub(crate) struct InternalEventListener {
    tx: mpsc::Sender<SdkEvent>,
}

impl InternalEventListener {
    #[allow(unused)]
    pub fn new(tx: mpsc::Sender<SdkEvent>) -> Self {
        Self { tx }
    }
}

#[macros::async_trait]
impl EventListener for InternalEventListener {
    async fn on_event(&self, event: SdkEvent) {
        let _ = self.tx.send(event).await;
    }
}

pub(crate) fn process_success_action(
    payment: &Payment,
    success_action: Option<&SuccessAction>,
) -> Result<Option<SuccessActionProcessed>, LnurlError> {
    let Some(success_action) = success_action else {
        return Ok(None);
    };

    let data = match success_action {
        SuccessAction::Aes { data } => data,
        SuccessAction::Message { data } => {
            return Ok(Some(SuccessActionProcessed::Message { data: data.clone() }));
        }
        SuccessAction::Url { data } => {
            return Ok(Some(SuccessActionProcessed::Url { data: data.clone() }));
        }
    };

    let Some(PaymentDetails::Lightning { htlc_details, .. }) = &payment.details else {
        return Err(LnurlError::general(format!(
            "Invalid payment type: expected type `PaymentDetails::Lightning`, got payment details {:?}.",
            payment.details
        )));
    };

    let Some(preimage) = &htlc_details.preimage else {
        return Ok(None);
    };

    let preimage =
        sha256::Hash::from_str(preimage).map_err(|_| LnurlError::general("Invalid preimage"))?;
    let preimage = preimage.as_byte_array();
    let result: AesSuccessActionDataResult = match (data, preimage).try_into() {
        Ok(data) => AesSuccessActionDataResult::Decrypted { data },
        Err(e) => AesSuccessActionDataResult::ErrorStatus {
            reason: e.to_string(),
        },
    };

    Ok(Some(SuccessActionProcessed::Aes { result }))
}

/// Decrypts the success action of an LNURL send that a sync found, so a
/// recovered payment shows the same message as one that returned normally.
///
/// The LNURL info of a send is saved before sending, without the processed
/// success action, because decrypting an AES action needs the preimage. When
/// the send returns, it fills that in itself. When the send was lost to a
/// network error, the payment only reaches storage through a sync, and this
/// fills it in from the saved raw action instead.
///
/// Returns whether it wrote anything. Errors are logged, never returned: the
/// payment itself is already stored.
pub(crate) async fn fill_lnurl_success_action(
    storage: &Arc<dyn Storage>,
    payment_id: &str,
) -> bool {
    let payment = match storage.get_payment_by_id(payment_id.to_string()).await {
        Ok(payment) => payment,
        Err(e) => {
            warn!("Failed to read payment {payment_id} to fill its success action: {e:?}");
            return false;
        }
    };
    let Some(PaymentDetails::Lightning {
        lnurl_pay_info: Some(lnurl_pay_info),
        ..
    }) = &payment.details
    else {
        return false;
    };
    if lnurl_pay_info.processed_success_action.is_some() {
        return false;
    }
    let Some(raw_success_action) = &lnurl_pay_info.raw_success_action else {
        return false;
    };
    let processed = match process_success_action(&payment, Some(&raw_success_action.clone().into()))
    {
        Ok(Some(processed)) => processed,
        Ok(None) => return false,
        Err(e) => {
            warn!("Failed to process the success action of payment {payment_id}: {e:?}");
            return false;
        }
    };
    let lnurl_pay_info = crate::LnurlPayInfo {
        processed_success_action: Some(processed.into()),
        ..lnurl_pay_info.clone()
    };
    if let Err(e) = storage
        .insert_payment_metadata(
            payment_id.to_string(),
            crate::PaymentMetadata {
                lnurl_pay_info: Some(lnurl_pay_info),
                ..Default::default()
            },
        )
        .await
    {
        warn!("Failed to store the success action of payment {payment_id}: {e:?}");
        return false;
    }
    info!("Filled in the success action of recovered payment {payment_id}");
    true
}

// OID 2.5.4.3 = commonName
const OID_COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");

fn decode_breez_api_key_cert(api_key: &str) -> Result<Certificate, SdkError> {
    let api_key_decoded = base64::engine::general_purpose::STANDARD
        .decode(api_key.as_bytes())
        .map_err(|err| {
            SdkError::Generic(format!(
                "Could not base64 decode the Breez API key: {err:?}"
            ))
        })?;
    Certificate::from_der(&api_key_decoded)
        .map_err(|err| SdkError::Generic(format!("Invalid certificate for Breez API key: {err:?}")))
}

pub(crate) fn validate_breez_api_key(api_key: &str) -> Result<(), SdkError> {
    let cert = decode_breez_api_key_cert(api_key)?;

    let issuer = cert
        .tbs_certificate
        .issuer
        .0
        .iter()
        .flat_map(|rdn| rdn.0.iter())
        .find(|atv| atv.oid == OID_COMMON_NAME)
        .and_then(|atv| str::from_utf8(atv.value.value()).ok());
    match issuer {
        Some(common_name) => {
            if !common_name.starts_with("Breez") {
                return Err(SdkError::Generic(
                    "Invalid certificate found for Breez API key: issuer mismatch. Please confirm that the certificate's origin is trusted"
                        .to_string()
                ));
            }
        }
        _ => {
            return Err(SdkError::Generic(
                "Could not parse Breez API key certificate: issuer is invalid or not found."
                    .to_string(),
            ));
        }
    }

    Ok(())
}

/// The partner's id: the API key certificate's serial in lowercase hex
/// without leading zeros. `None` for a key that doesn't decode or a serial of
/// zero or below.
pub(crate) fn partner_id(api_key: &str) -> Option<String> {
    let cert = decode_breez_api_key_cert(api_key).ok()?;
    partner_id_from_serial(cert.tbs_certificate.serial_number.as_bytes())
}

/// `serial` is the DER integer content: big-endian two's complement.
fn partner_id_from_serial(serial: &[u8]) -> Option<String> {
    if serial.first().is_none_or(|b| b & 0x80 != 0) {
        return None;
    }
    let hex = hex::encode(serial);
    let hex = hex.trim_start_matches('0');
    if hex.is_empty() {
        return None;
    }
    Some(hex.to_string())
}

/// Returns a static deposit address, and starts watching it on-chain for
/// deposits still in the mempool.
///
/// When `new_address` is `true`, rotates to a fresh address (archives the
/// old one). The SO request creates one when no address exists yet.
///
/// When `new_address` is `false`, returns the existing address via
/// generate (which creates one on first call).
pub(crate) async fn get_deposit_address(
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    new_address: bool,
) -> Result<String, SdkError> {
    let address = if new_address {
        spark_wallet
            .rotate_static_deposit_address()
            .await?
            .to_string()
    } else {
        spark_wallet
            .generate_static_deposit_address()
            .await?
            .to_string()
    };
    watch_deposit_address(storage, &address).await;
    Ok(address)
}

/// Starts (or restarts) the on-chain watch on a deposit address about to be
/// handed out. Failures are logged, never propagated: the watch only makes a
/// deposit claimable a confirmation sooner, so it must not fail issuing the
/// address a payer is waiting for.
async fn watch_deposit_address(storage: &Arc<dyn Storage>, address: &str) {
    let Some(issued_at) = now_secs() else {
        warn!("Not watching deposit address {address}: the system clock is unusable");
        return;
    };
    if let Err(e) = storage
        .update_watched_deposit_address(
            address.to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at },
        )
        .await
    {
        error!("Failed to watch deposit address {address}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use macros::test_all;

    use super::{partner_id, partner_id_from_serial};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    /// Self-signed, serial 17749916839830091 (`0x3f0f749007e24b`).
    const TEST_CERT: &str = "MIIBdDCCARmgAwIBAgIHPw90kAfiSzAKBggqhkjOPQQDAjAXMRUwEwYDVQQDDAxUZXN0IFBhcnRuZXIwHhcNMjYwOTI5MTExMTIxWhcNMzYwOTI2MTExMTIxWjAXMRUwEwYDVQQDDAxUZXN0IFBhcnRuZXIwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAR3fCMa/dUTWirY4lWDghTBHNpTGwBIGb5mADnkaW6rkFOoSL5a/b9Ezo5QX2n8E8At37Bj/g5btO399N7f3I91o1AwTjAdBgNVHQ4EFgQUSERuHJQdsI/QHAY8EKEBaSeotZYwHwYDVR0jBBgwFoAUSERuHJQdsI/QHAY8EKEBaSeotZYwDAYDVR0TAQH/BAIwADAKBggqhkjOPQQDAgNJADBGAiEAhkEIcH7ZkK9RL/dX+ux9yKQk+YintD8fsQ2lmqhg+JUCIQCHajjJoy+771zOTtJSVjs15z+mA4l5E1p5PeOgYBXl8g==";

    /// Vectors shared with the partner portal's derivation tests, which
    /// prefix them with `breez_` for the Orchestra affiliate id.
    #[test_all]
    fn partner_id_matches_the_portal_vectors() {
        let max_serial = [[0x7f].as_slice(), &[0xff; 19]].concat();
        let cases: [(&[u8], &str); 4] = [
            (&[0x01], "1"),
            (&[0x00, 0xff], "ff"),
            (
                &[0x3f, 0x0f, 0x74, 0x90, 0x07, 0xe2, 0x4b],
                "3f0f749007e24b",
            ),
            (&max_serial, "7fffffffffffffffffffffffffffffffffffffff"),
        ];
        for (serial, expected) in cases {
            assert_eq!(partner_id_from_serial(serial).as_deref(), Some(expected));
        }
    }

    #[test_all]
    fn partner_id_is_none_for_a_serial_of_zero_or_below() {
        for serial in [&[][..], &[0x00], &[0x00, 0x00], &[0x80], &[0xff, 0x01]] {
            assert_eq!(partner_id_from_serial(serial), None, "{serial:?}");
        }
    }

    #[test_all]
    fn partner_id_is_derived_from_the_api_key_certificate() {
        assert_eq!(partner_id(TEST_CERT).as_deref(), Some("3f0f749007e24b"));
    }

    #[test_all]
    fn partner_id_is_none_for_an_undecodable_key() {
        assert_eq!(partner_id("not base64!"), None);
        assert_eq!(partner_id("aGVsbG8="), None);
    }
}
