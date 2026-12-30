use crate::address::SparkAddress;
use crate::core::Network;
use crate::operator::OperatorPool;
use crate::operator::rpc::spark::{
    InitiatePreimageSwapResponse, SecretShare, StartTransferRequest, StorePreimageShareV2Request,
};
use crate::services::{
    LeafKeyTweak, Preimage, ServiceError, Transfer, TransferId, TransferObserver, TransferService,
    TransferStatus, TransferType,
};
use crate::signer::{
    OperatorRecipient, PrepareLightningReceiveRequest, PrepareTransferRequest, PreparedTransfer,
    SparkSigner,
};
use crate::ssp::{
    LightningReceiveRequestStatus, RequestLightningReceiveInput, RequestLightningSendInput,
    ServiceProvider,
};
use crate::utils::preimage_swap::{SwapNodesForPreimageRequest, swap_nodes_for_preimage};
use crate::utils::secret_sharing;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::PublicKey;
use hex::ToHex;
use lightning_invoice::{Bolt11Invoice, Bolt11InvoiceDescriptionRef};
use platform_utils::time::SystemTime;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, warn};
use utils::amount::{msat_to_sat_ceil, sat_to_msat};

use super::models::LightningSendRequestStatus;

const DEFAULT_RECEIVE_EXPIRY_SECS: u32 = 60 * 60 * 24 * 30; // 30 days
const DEFAULT_SEND_EXPIRY_SECS: u64 = 60 * 60 * 24 * 16; // 16 days
const RECEIVER_IDENTITY_PUBLIC_KEY_SHORT_CHANNEL_ID: u64 = 17_592_187_092_992_000_001;

/// Splits `preimage` into verifiable secret shares, encrypts each for its operator,
/// and stores them at the coordinator under its payment hash. Storing the shares is
/// what makes an invoice a normal (non-HODL) invoice: with the shares present, the
/// operators reconstruct the preimage during the receiver-side `Reason::Receive`
/// preimage swap and return it atomically with the leaf transfer (a HODL invoice
/// has no shares, so the operators front the leaves and hold for the preimage).
///
/// `invoice_string` is the bolt11 the operators validate the swap amount against;
/// `identity_pubkey` is the share owner (the receiver), which the operators check
/// against the swap's receiver.
pub async fn store_preimage_shares(
    operator_pool: &OperatorPool,
    split_secret_threshold: u32,
    preimage: &Preimage,
    invoice_string: String,
    identity_pubkey: PublicKey,
) -> Result<(), ServiceError> {
    let encrypted_shares =
        encrypt_preimage_shares(operator_pool, split_secret_threshold, preimage)?;
    store_encrypted_preimage_shares(
        operator_pool,
        split_secret_threshold,
        preimage.compute_hash(),
        encrypted_shares,
        invoice_string,
        identity_pubkey,
    )
    .await
}

/// One ECIES-encrypted share of `preimage` per operator, keyed by the operator's
/// identifier.
fn encrypt_preimage_shares(
    operator_pool: &OperatorPool,
    split_secret_threshold: u32,
    preimage: &Preimage,
) -> Result<HashMap<String, Vec<u8>>, ServiceError> {
    let shares = secret_sharing::split_secret_with_proofs(
        &preimage_scalar(preimage)?,
        split_secret_threshold as usize,
        operator_pool.len(),
    )?;

    operator_pool
        .get_all_operators()
        .zip(shares)
        .map(|(operator, share)| {
            let secret_share_proto = SecretShare {
                secret_share: share.secret_share.share.to_bytes().to_vec(),
                proofs: share
                    .proofs
                    .iter()
                    .map(|p| p.to_sec1_bytes().to_vec())
                    .collect(),
            };
            let encrypted = ::utils::ecies::encrypt(
                &operator.identity_public_key.serialize_uncompressed(),
                &secret_share_proto.encode_to_vec(),
            )
            .map_err(|e| ServiceError::Generic(format!("ECIES encryption failed: {e}")))?;
            Ok((hex::encode(operator.identifier.serialize()), encrypted))
        })
        .collect()
}

/// The operators rebuild the preimage from its shares as a secp256k1 scalar.
fn preimage_scalar(preimage: &Preimage) -> Result<k256::Scalar, ServiceError> {
    secret_sharing::from_bytes_to_scalar(&preimage.to_vec())
        .ok()
        .filter(|scalar| *scalar != k256::Scalar::ZERO)
        .ok_or_else(|| {
            ServiceError::InvalidInput(
                "preimage must be nonzero and below the secp256k1 group order".to_string(),
            )
        })
}

async fn store_encrypted_preimage_shares(
    operator_pool: &OperatorPool,
    split_secret_threshold: u32,
    payment_hash: sha256::Hash,
    encrypted_preimage_shares: HashMap<String, Vec<u8>>,
    invoice_string: String,
    identity_pubkey: PublicKey,
) -> Result<(), ServiceError> {
    operator_pool
        .get_coordinator()
        .client
        .store_preimage_share_v2(StorePreimageShareV2Request {
            payment_hash: payment_hash.to_byte_array().to_vec(),
            encrypted_preimage_shares,
            threshold: split_secret_threshold,
            invoice_string,
            user_identity_public_key: identity_pubkey.serialize().to_vec(),
        })
        .await
        .map_err(|e: crate::operator::rpc::OperatorRpcError| {
            ServiceError::PreimageShareStoreFailed(e.to_string())
        })?;
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum InvoiceDescription {
    Memo(String),
    DescriptionHash([u8; 32]),
}

impl InvoiceDescription {
    fn into_memo_and_description_hash(self) -> (Option<String>, Option<[u8; 32]>) {
        match self {
            InvoiceDescription::Memo(memo) => (Some(memo), None),
            InvoiceDescription::DescriptionHash(hash) => (None, Some(hash)),
        }
    }
}

/// The preimage of a new Lightning invoice, and who holds it.
#[derive(Debug, Clone)]
pub enum InvoicePreimage {
    /// The signer generates the preimage. The operators receive its shares, so the
    /// SSP can settle a payment while the receiver is offline.
    FromSigner,
    /// A preimage the receiver supplies. The operators receive its shares, as with a
    /// signer-generated preimage.
    FromCaller(Preimage),
    /// The hash of a preimage the receiver keeps. The operators receive no shares,
    /// so the SSP holds the HTLC until the receiver provides the preimage, or until
    /// the HTLC expires.
    Hodl(sha256::Hash),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LightningSendPayment {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub network: Network,
    pub encoded_invoice: String,
    pub fee_sat: u64,
    pub idempotency_key: String,
    pub status: LightningSendStatus,
    pub transfer_id: Option<TransferId>,
    pub payment_preimage: Option<String>,
}

/// The amounts of a Lightning send, named so the two cannot trade places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightningSendAmounts {
    /// The sats to pay. Unset pays the invoice's own amount; an invoice without
    /// one needs it.
    pub amount_sat: Option<u64>,
    /// The most the payer pays the provider in fees. Unset accepts any fee.
    pub max_fee_sat: Option<u64>,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize)]
pub enum LightningSendStatus {
    Created,
    UserTransferValidationFailed,
    LightningPaymentInitiated,
    LightningPaymentFailed,
    LightningPaymentSucceeded,
    PreimageProvided,
    PreimageProvidingFailed,
    TransferCompleted,
    TransferFailed,
    PendingUserSwapReturn,
    UserSwapReturned,
    UserSwapReturnFailed,
    RequestValidated,
    Unknown,
}

impl From<LightningSendRequestStatus> for LightningSendStatus {
    fn from(value: LightningSendRequestStatus) -> Self {
        match value {
            LightningSendRequestStatus::Created => LightningSendStatus::Created,
            LightningSendRequestStatus::RequestValidated => LightningSendStatus::RequestValidated,
            LightningSendRequestStatus::LightningPaymentInitiated => {
                LightningSendStatus::LightningPaymentInitiated
            }
            LightningSendRequestStatus::UserTransferValidationFailed => {
                LightningSendStatus::UserTransferValidationFailed
            }
            LightningSendRequestStatus::LightningPaymentFailed => {
                LightningSendStatus::LightningPaymentFailed
            }
            LightningSendRequestStatus::LightningPaymentSucceeded => {
                LightningSendStatus::LightningPaymentSucceeded
            }
            LightningSendRequestStatus::PreimageProvided => LightningSendStatus::PreimageProvided,
            LightningSendRequestStatus::PreimageProvidingFailed => {
                LightningSendStatus::PreimageProvidingFailed
            }
            LightningSendRequestStatus::TransferCompleted => LightningSendStatus::TransferCompleted,
            LightningSendRequestStatus::TransferFailed => LightningSendStatus::TransferFailed,
            LightningSendRequestStatus::PendingUserSwapReturn => {
                LightningSendStatus::PendingUserSwapReturn
            }
            LightningSendRequestStatus::UserSwapReturned => LightningSendStatus::UserSwapReturned,
            LightningSendRequestStatus::UserSwapReturnFailed => {
                LightningSendStatus::UserSwapReturnFailed
            }
            LightningSendRequestStatus::Unknown => LightningSendStatus::Unknown,
        }
    }
}

impl TryFrom<crate::ssp::LightningSendRequest> for LightningSendPayment {
    type Error = ServiceError;

    fn try_from(value: crate::ssp::LightningSendRequest) -> Result<Self, Self::Error> {
        let transfer_id = match &value.transfer {
            Some(transfer) => match &transfer.spark_id {
                Some(id) => Some(TransferId::from_str(id).map_err(|_| {
                    ServiceError::SSPswapError("Invalid transfer id format".to_string())
                })?),
                None => None,
            },
            None => None,
        };
        Ok(Self {
            id: value.id,
            created_at: value.created_at.timestamp(),
            updated_at: value.updated_at.timestamp(),
            network: value.network.into(),
            encoded_invoice: value.encoded_invoice,
            fee_sat: value
                .fee
                .as_sats()
                .map_err(|_| ServiceError::Generic("Failed to parse fee".to_string()))?,
            idempotency_key: value.idempotency_key,
            status: value.status.into(),
            transfer_id,
            payment_preimage: value.lightning_send_payment_preimage,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LightningReceivePayment {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub network: Network,
    pub status: LightningReceiveRequestStatus,
    pub invoice: String,
    pub transfer_id: Option<TransferId>,
    pub transfer_amount_sat: Option<u64>,
    pub payment_preimage: Option<String>,
}

impl TryFrom<crate::ssp::LightningReceiveRequest> for LightningReceivePayment {
    type Error = ServiceError;

    fn try_from(value: crate::ssp::LightningReceiveRequest) -> Result<Self, Self::Error> {
        let transfer_id = match &value.transfer {
            Some(transfer) => match &transfer.spark_id {
                Some(id) => Some(TransferId::from_str(id).map_err(|_| {
                    ServiceError::SSPswapError("Invalid transfer id format".to_string())
                })?),
                None => None,
            },
            None => None,
        };
        Ok(Self {
            id: value.id,
            created_at: value.created_at.timestamp(),
            updated_at: value.updated_at.timestamp(),
            network: value.network.into(),
            status: value.lightning_request_status,
            invoice: value.invoice.encoded_invoice,
            transfer_id,
            transfer_amount_sat: match value.transfer {
                Some(t) => Some(
                    t.total_amount
                        .as_sats()
                        .map_err(|_| ServiceError::Generic("Failed to parse fee".to_string()))?,
                ),
                None => None,
            },
            payment_preimage: value.lightning_receive_payment_preimage,
        })
    }
}

pub struct PayLightningResult {
    pub transfer: Transfer,
    /// Unset when the request for the SSP to pay failed. The operators hold the
    /// leaves for it by then, and `resume_lightning_send` asks again.
    pub lightning_send_payment: Option<LightningSendPayment>,
    pub payment_hash: sha256::Hash,
}

/// Verify an SSP-returned receive invoice commits to the parameters we requested.
///
/// A swapped payment hash is settled by whoever holds its preimage (the SSP),
/// leaving the receiver uncredited. The operators reject a hash that disagrees
/// with the invoice in `store_preimage_share_v2`, but HODL invoices store no
/// share and so reach no operator: there this is the only hash check. Amount,
/// network and description hash are validated nowhere else.
///
/// Memo and expiry only warn: neither is critical, so a future SSP bug degrades
/// them rather than blocking the receive outright.
fn validate_received_invoice(
    decoded_invoice: &Bolt11Invoice,
    payment_hash: sha256::Hash,
    network: bitcoin::Network,
    amount_sats: u64,
    description_hash: Option<[u8; 32]>,
    memo: Option<&str>,
    expiry_secs: u32,
) -> Result<(), ServiceError> {
    if *decoded_invoice.payment_hash() != payment_hash {
        return Err(ServiceError::ValidationError(
            "SSP invoice payment hash does not match the requested hash".to_string(),
        ));
    }
    if decoded_invoice.network() != network {
        return Err(ServiceError::ValidationError(
            "SSP invoice network does not match the requested network".to_string(),
        ));
    }
    // A zero request asks for an amountless invoice, so a fixed amount is as much
    // of a mismatch as the wrong one: it pins the payer to an amount we never asked for.
    let expected_amount_msats = (amount_sats > 0).then(|| sat_to_msat(amount_sats));
    if decoded_invoice.amount_milli_satoshis() != expected_amount_msats {
        return Err(ServiceError::ValidationError(
            "SSP invoice amount does not match the requested amount".to_string(),
        ));
    }
    if let Some(expected) = description_hash
        && !matches!(
            decoded_invoice.description(),
            Bolt11InvoiceDescriptionRef::Hash(h) if h.0.to_byte_array() == expected
        )
    {
        return Err(ServiceError::ValidationError(
            "SSP invoice description hash does not match the requested hash".to_string(),
        ));
    }
    // Compare the raw string: `UntrustedString`'s `Display` sanitizes control
    // characters, so it would report a mismatch for an identical memo.
    if let Some(memo) = memo
        && !matches!(
            decoded_invoice.description(),
            Bolt11InvoiceDescriptionRef::Direct(d) if d.as_inner().0 == memo
        )
    {
        warn!("SSP invoice description does not match the requested memo");
    }
    let expiry = decoded_invoice.expiry_time();
    if expiry != Duration::from_secs(u64::from(expiry_secs)) {
        warn!("SSP invoice expiry {expiry:?} does not match the requested {expiry_secs}s");
    }
    Ok(())
}

/// Verify the Spark address embedded in an SSP-returned receive invoice is ours,
/// and is there only if we asked for one.
///
/// A payer that finds an address here transfers to it directly and settles nothing
/// over Lightning, so an injected address is paid instead of us with no payment
/// hash, preimage or operator involved to catch it. The address rides in a route
/// hint, so an invoice correct in every other respect can still carry one.
fn validate_received_spark_address(
    spark_address: Option<&SparkAddress>,
    include_spark_address: bool,
    identity_pubkey: PublicKey,
) -> Result<(), ServiceError> {
    match (spark_address, include_spark_address) {
        (Some(_), false) => Err(ServiceError::ValidationError(
            "SSP invoice carries a Spark address that was not requested".to_string(),
        )),
        (Some(address), true) if address.identity_public_key != identity_pubkey => {
            Err(ServiceError::ValidationError(
                "SSP invoice Spark address does not match our identity".to_string(),
            ))
        }
        (None, true) => Err(ServiceError::ValidationError(
            "SSP invoice is missing the requested Spark address".to_string(),
        )),
        _ => Ok(()),
    }
}

pub struct LightningService {
    operator_pool: Arc<OperatorPool>,
    ssp_client: Arc<ServiceProvider>,
    network: Network,
    spark_signer: Arc<dyn SparkSigner>,
    transfer_service: Arc<TransferService>,
    split_secret_threshold: u32,
    transfer_observer: Option<Arc<dyn TransferObserver>>,
}

impl LightningService {
    pub fn new(
        operator_pool: Arc<OperatorPool>,
        ssp_client: Arc<ServiceProvider>,
        network: Network,
        spark_signer: Arc<dyn SparkSigner>,
        transfer_service: Arc<TransferService>,
        split_secret_threshold: u32,
        transfer_observer: Option<Arc<dyn TransferObserver>>,
    ) -> Self {
        LightningService {
            operator_pool,
            ssp_client,
            network,
            spark_signer,
            transfer_service,
            split_secret_threshold,
            transfer_observer,
        }
    }

    /// Builds the operator-recipient list for share-encryption from the pool.
    fn operator_recipients(&self) -> Vec<OperatorRecipient> {
        self.operator_pool
            .get_all_operators()
            .map(|op| OperatorRecipient {
                id: op.id,
                identifier: op.identifier,
                public_key: op.identity_public_key,
            })
            .collect()
    }

    pub async fn create_lightning_invoice(
        &self,
        amount_sats: u64,
        description: Option<InvoiceDescription>,
        preimage: InvoicePreimage,
        expiry_secs: Option<u32>,
        include_spark_address: bool,
        identity_pubkey: Option<PublicKey>,
    ) -> Result<LightningReceivePayment, ServiceError> {
        // Validate expiry_secs does not exceed i32::MAX (server limitation)
        if let Some(expiry) = expiry_secs
            && expiry > i32::MAX as u32
        {
            return Err(ServiceError::ValidationError(format!(
                "expiry_secs {} exceeds maximum allowed value of {}",
                expiry,
                i32::MAX
            )));
        }

        let identity_pubkey = match identity_pubkey {
            Some(pk) => pk,
            None => self.spark_signer.get_identity_public_key().await?,
        };

        let (payment_hash, encrypted_preimage_shares) = match preimage {
            // The signer generates the preimage in-enclave (it never leaves),
            // returning its hash plus the per-operator encrypted preimage shares.
            InvoicePreimage::FromSigner => {
                let prepared = self
                    .spark_signer
                    .prepare_lightning_receive(PrepareLightningReceiveRequest {
                        operator_recipients: self.operator_recipients(),
                        threshold: self.split_secret_threshold,
                    })
                    .await?;
                let encrypted_preimage_shares = prepared
                    .operator_preimage_packages
                    .into_iter()
                    .map(|p| {
                        (
                            hex::encode(p.operator_identifier.serialize()),
                            p.encrypted_package,
                        )
                    })
                    .collect();
                (
                    sha256::Hash::from_byte_array(prepared.payment_hash),
                    Some(encrypted_preimage_shares),
                )
            }
            InvoicePreimage::FromCaller(preimage) => (
                preimage.compute_hash(),
                Some(encrypt_preimage_shares(
                    &self.operator_pool,
                    self.split_secret_threshold,
                    &preimage,
                )?),
            ),
            InvoicePreimage::Hodl(payment_hash) => (payment_hash, None),
        };

        let expiry = expiry_secs.unwrap_or(DEFAULT_RECEIVE_EXPIRY_SECS);

        let (memo, description_hash) = match description {
            Some(desc) => desc.into_memo_and_description_hash(),
            None => (None, None),
        };

        let invoice = self
            .ssp_client
            .request_lightning_receive(RequestLightningReceiveInput {
                receiver_identity_pubkey: Some(identity_pubkey.serialize().to_vec().encode_hex()),
                amount_sats,
                network: self.network.into(),
                payment_hash: payment_hash.encode_hex(),
                description_hash: description_hash.map(|h| h.encode_hex()),
                expiry_secs: Some(expiry.into()),
                memo: memo.clone(),
                include_spark_address,
                spark_invoice: None,
            })
            .await?;
        let decoded_invoice = Bolt11Invoice::from_str(&invoice.invoice.encoded_invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;

        // Must precede the preimage share store and the return: a mismatch has to
        // abort the receive before the invoice can reach a payer.
        validate_received_invoice(
            &decoded_invoice,
            payment_hash,
            self.network.into(),
            amount_sats,
            description_hash,
            memo.as_deref(),
            expiry,
        )?;
        validate_received_spark_address(
            self.extract_spark_address(&decoded_invoice).as_ref(),
            include_spark_address,
            identity_pubkey,
        )?;

        if let Some(encrypted_preimage_shares) = encrypted_preimage_shares {
            store_encrypted_preimage_shares(
                &self.operator_pool,
                self.split_secret_threshold,
                payment_hash,
                encrypted_preimage_shares,
                invoice.invoice.encoded_invoice.clone(),
                identity_pubkey,
            )
            .await?;
        }

        invoice.try_into()
    }

    pub async fn pay_lightning_invoice(
        &self,
        invoice: &str,
        amount_to_send: Option<u64>,
        leaves: &[LeafKeyTweak],
        transfer_id: Option<TransferId>,
    ) -> Result<PayLightningResult, ServiceError> {
        let unwrapped_transfer_id = transfer_id.unwrap_or_else(TransferId::generate);
        self.send_lightning_inner(
            &unwrapped_transfer_id,
            leaves,
            invoice,
            amount_to_send,
            None,
        )
        .await
    }

    async fn send_lightning_inner(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        invoice: &str,
        amount_to_send: Option<u64>,
        prepared: Option<PreparedTransfer>,
    ) -> Result<PayLightningResult, ServiceError> {
        let ssp_identity_public_key = self.ssp_client.identity_public_key();
        #[allow(clippy::arithmetic_side_effects)] // now plus a constant expiry
        let expiry_time = SystemTime::now() + Duration::from_secs(DEFAULT_SEND_EXPIRY_SECS);
        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;
        let amount_sats = get_invoice_amount_sats(&decoded_invoice, amount_to_send)?;
        let payment_hash = *decoded_invoice.payment_hash();

        self.notify_before_send_lightning(transfer_id, invoice, amount_sats)
            .await?;

        let prepared_transfer_request = match prepared {
            Some(prepared) => {
                self.transfer_service
                    .assemble_transfer_request_with_prepared(
                        transfer_id,
                        leaves,
                        &ssp_identity_public_key,
                        Some(&payment_hash),
                        Some(expiry_time),
                        None,
                        prepared,
                    )
                    .await?
            }
            None => {
                self.transfer_service
                    .prepare_transfer_request(
                        transfer_id,
                        leaves,
                        &ssp_identity_public_key,
                        Some(&payment_hash),
                        Some(expiry_time),
                        None,
                    )
                    .await?
            }
        };

        let initiate_preimage_swap_res = self
            .initiate_lightning_preimage_swap(
                &payment_hash,
                invoice,
                amount_sats,
                prepared_transfer_request.transfer_request,
            )
            .await;

        let transfer: Transfer = match initiate_preimage_swap_res {
            Ok(initiate_preimage_swap) => transfer_from_preimage_swap(initiate_preimage_swap)?,
            // The preimage swap can commit server-side and still lose its response. Bind
            // the recovered transfer rather than returning it: only request_lightning_send
            // finishes the send, and nothing else advances a WaitingForPreimage transfer
            // before it expires. Recover even for an id generated here: the query also
            // matches our own sender key, so it resolves only to this call's transfer,
            // and it is the last chance to finish the send. The operator commit is the
            // first effectful step, and the invoice it pays exists nowhere server-side.
            Err(e) => {
                self.transfer_service
                    .recover_committed_transfer(transfer_id, e)
                    .await?
            }
        };

        // The operators hold the leaves for this send from here on. An error would
        // tell the caller that nothing was sent, and a second send would pay twice
        // or find the wallet short.
        let lightning_send_payment = self
            .request_lightning_send(&transfer, transfer_id, invoice, amount_to_send)
            .await
            .inspect_err(|e| {
                warn!("The request for the SSP to pay transfer {transfer_id} failed: {e:?}");
            })
            .ok();

        Ok(PayLightningResult {
            transfer,
            lightning_send_payment,
            payment_hash,
        })
    }

    /// Asks the SSP to pay a send whose preimage swap is already committed with
    /// the operators.
    ///
    /// Returns `None` when there is nothing left to pay: the transfer is gone,
    /// it settled or was released on its own, or it never committed leaves under
    /// a preimage condition. The type check is what keeps a Spark-routed send,
    /// which pays the invoice without ever involving the SSP, from being paid a
    /// second time over Lightning.
    pub async fn resume_lightning_send(
        &self,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
    ) -> Result<Option<PayLightningResult>, ServiceError> {
        let Some(transfer) = self.transfer_service.query_transfer(transfer_id).await? else {
            return Ok(None);
        };
        if !is_resumable_send(transfer.transfer_type, transfer.status) {
            debug!(
                "Not resuming transfer {transfer_id}: type {:?}, status {}",
                transfer.transfer_type, transfer.status
            );
            return Ok(None);
        }

        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;
        let payment_hash = *decoded_invoice.payment_hash();

        let lightning_send_payment = self
            .request_lightning_send(&transfer, transfer_id, invoice, amount_to_send)
            .await?;

        Ok(Some(PayLightningResult {
            transfer,
            lightning_send_payment: Some(lightning_send_payment),
            payment_hash,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn initiate_lightning_preimage_swap(
        &self,
        payment_hash: &sha256::Hash,
        invoice: &str,
        amount_sats: u64,
        transfer_request: StartTransferRequest,
    ) -> Result<InitiatePreimageSwapResponse, ServiceError> {
        let receiver_pubkey = self.ssp_client.identity_public_key();
        swap_nodes_for_preimage(
            &self.operator_pool,
            SwapNodesForPreimageRequest {
                receiver_pubkey: &receiver_pubkey,
                payment_hash,
                invoice_str: Some(invoice),
                amount_sats,
                fee_sats: 0,
                is_inbound_payment: false,
                transfer_request,
            },
        )
        .await
    }

    async fn request_lightning_send(
        &self,
        transfer: &Transfer,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
    ) -> Result<LightningSendPayment, ServiceError> {
        let mut lightning_send_payment: LightningSendPayment = self
            .ssp_client
            .request_lightning_send(RequestLightningSendInput {
                encoded_invoice: invoice.to_string(),
                // The transfer id keys the request, so a repeat, whether the
                // client's own retry or a resume that cannot tell a lost response
                // from a lost request, resolves to the request the SSP already has.
                // Setting idempotency_key as well is refused outright: "Only
                // idempotency_key or user_outbound_transfer_external_id is needed".
                idempotency_key: None,
                amount_sats: amount_to_send,
                user_outbound_transfer_external_id: Some(transfer_id.to_string()),
            })
            .await?
            .try_into()?;
        if lightning_send_payment.transfer_id.is_none() {
            lightning_send_payment.transfer_id = Some(transfer.id.clone());
        }

        Ok(lightning_send_payment)
    }

    pub fn prepare_lightning_send(
        &self,
        leaves: &[LeafKeyTweak],
        transfer_id: Option<TransferId>,
    ) -> PrepareTransferRequest {
        let ssp_identity_public_key = self.ssp_client.identity_public_key();
        let transfer_id = transfer_id.unwrap_or_else(TransferId::generate);
        self.transfer_service.build_transfer_approval_request(
            &transfer_id,
            leaves,
            &ssp_identity_public_key,
        )
    }

    async fn notify_before_send_lightning(
        &self,
        transfer_id: &TransferId,
        invoice: &str,
        amount_sats: u64,
    ) -> Result<(), ServiceError> {
        if let Some(transfer_observer) = &self.transfer_observer {
            transfer_observer
                .before_send_lightning_payment(transfer_id, invoice, amount_sats)
                .await?;
        }
        Ok(())
    }

    pub async fn submit_lightning_send(
        &self,
        transfer_id: TransferId,
        leaves: &[LeafKeyTweak],
        invoice: &str,
        amount_to_send: Option<u64>,
        approved_transfer: PreparedTransfer,
    ) -> Result<PayLightningResult, ServiceError> {
        self.send_lightning_inner(
            &transfer_id,
            leaves,
            invoice,
            amount_to_send,
            Some(approved_transfer),
        )
        .await
    }

    pub async fn validate_payment(
        &self,
        invoice: &str,
        amounts: LightningSendAmounts,
        prefer_spark: bool,
    ) -> Result<(u64, Option<SparkAddress>), ServiceError> {
        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;

        if decoded_invoice.network() != self.network.into() {
            return Err(ServiceError::ValidationError(
                "Invoice network does not match".to_string(),
            ));
        }

        // get the invoice amount in sats, then validate the amount
        let to_pay_sat = get_invoice_amount_sats(&decoded_invoice, amounts.amount_sat)?;
        if prefer_spark && let Some(receiver_address) = self.extract_spark_address(&decoded_invoice)
        {
            return Ok((to_pay_sat, Some(receiver_address)));
        }

        let fee_estimate = self
            .ssp_client
            .get_lightning_send_fee_estimate(invoice, Some(to_pay_sat))
            .await?;

        let fee_sat = fee_estimate
            .as_sats()
            .map_err(|_| ServiceError::Generic("Failed to parse fee".to_string()))?;
        if let Some(max_fee_sat) = amounts.max_fee_sat
            && fee_sat > max_fee_sat
        {
            return Err(ServiceError::ValidationError(format!(
                "Fee exceeds maximum allowed fee {fee_sat} > {max_fee_sat}",
            )));
        }

        Ok((fee_sat.saturating_add(to_pay_sat), None))
    }

    pub fn extract_spark_address_from_invoice(
        &self,
        invoice: &str,
    ) -> Result<Option<SparkAddress>, ServiceError> {
        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;
        Ok(self.extract_spark_address(&decoded_invoice))
    }

    fn extract_spark_address(&self, decoded_invoice: &Bolt11Invoice) -> Option<SparkAddress> {
        for route_hint in decoded_invoice.route_hints() {
            for node in route_hint.0 {
                if node.short_channel_id == RECEIVER_IDENTITY_PUBLIC_KEY_SHORT_CHANNEL_ID {
                    return Some(SparkAddress::new(node.src_node_id, self.network, None));
                }
            }
        }
        None
    }

    pub async fn fetch_lightning_send_fee_estimate(
        &self,
        invoice: &str,
        amount_to_send: Option<u64>,
    ) -> Result<u64, ServiceError> {
        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;
        let amount_sat = get_invoice_amount_sats(&decoded_invoice, amount_to_send)?;
        self.ssp_client
            .get_lightning_send_fee_estimate(invoice, Some(amount_sat))
            .await?
            .as_sats()
            .map_err(|_| ServiceError::Generic("Failed to parse fee".to_string()))
    }

    pub async fn get_lightning_send_payment(
        &self,
        id: &str,
    ) -> Result<Option<LightningSendPayment>, ServiceError> {
        let res = self.ssp_client.get_lightning_send_request(id).await?;

        match res {
            Some(request) => Ok(Some(request.try_into()?)),
            None => Ok(None),
        }
    }

    pub async fn get_lightning_receive_payment(
        &self,
        id: &str,
    ) -> Result<Option<LightningReceivePayment>, ServiceError> {
        let res = self.ssp_client.get_lightning_receive_request(id).await?;

        match res {
            Some(request) => Ok(Some(request.try_into()?)),
            None => Ok(None),
        }
    }
}

/// Whether a send still has leaves committed under a preimage condition that
/// only the SSP can settle.
///
/// The type check carries the weight: a Spark-routed send pays the invoice
/// without the SSP ever being involved, so asking the SSP to pay it would pay
/// the same invoice twice.
fn is_resumable_send(transfer_type: TransferType, status: TransferStatus) -> bool {
    transfer_type == TransferType::PreimageSwap
        && !matches!(
            status,
            TransferStatus::Completed | TransferStatus::Expired | TransferStatus::Returned
        )
}

fn transfer_from_preimage_swap(
    response: InitiatePreimageSwapResponse,
) -> Result<Transfer, ServiceError> {
    response
        .transfer
        .ok_or(ServiceError::SSPswapError(
            "Swap response did not contain a transfer".to_string(),
        ))?
        .try_into()
}

fn get_invoice_amount_sats(
    invoice: &Bolt11Invoice,
    amount_to_send: Option<u64>,
) -> Result<u64, ServiceError> {
    // amount: an amountless invoice reads as zero, which needs `amount_to_send` below.
    let invoice_amount_sats = msat_to_sat_ceil(invoice.amount_milli_satoshis().unwrap_or_default());
    let to_pay_sat = amount_to_send.unwrap_or(invoice_amount_sats);
    if to_pay_sat == 0 {
        return Err(ServiceError::ValidationError(
            "Amount must be provided for 0 amount invoice".to_string(),
        ));
    }
    if to_pay_sat < invoice_amount_sats {
        return Err(ServiceError::ValidationError(
            "Amount must not be less than the invoice amount".to_string(),
        ));
    }

    Ok(to_pay_sat)
}

#[cfg(test)]
mod validate_received_invoice_tests;

#[cfg(test)]
mod get_invoice_amount_sats_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preimage_scalar_tests;
