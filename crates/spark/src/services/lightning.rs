use crate::address::SparkAddress;
use crate::core::Network;
use crate::operator::OperatorPool;
use crate::operator::rpc::spark::initiate_preimage_swap_request::Reason as PreimageSwapReason;
use crate::operator::rpc::spark::{
    InitiatePreimageSwapResponse, InitiatePreimageSwapV4Request, InvoiceAmount, InvoiceAmountProof,
    SecretShare, StartTransferRequest, StorePreimageShareV2Request, TransferManifest,
};
use crate::quote::{
    ManifestDenomination, QuoteError, ReceiveAmountBasis, ReceiveQuoteFee, SendManifestBucket,
    manifest_denomination, manifest_gross_sats, manifest_has_partner_markup, receive_quote_fee,
    send_issuance_digest, validate_quoted_receive_manifest, validate_quoted_send_manifest,
    verify_identity_signature,
};
use crate::services::{
    LeafKeyTweak, Preimage, ServiceError, Transfer, TransferId, TransferObserver, TransferService,
    TransferStatus, TransferType,
};
use crate::signer::{
    OperatorRecipient, PrepareLightningReceiveRequest, PrepareTransferRequest, PreparedTransfer,
    SignQuoteRequest, SparkSigner,
};
use crate::ssp::{
    CommittedReceiveQuote, CommittedSendQuote, IssuedQuote, LightningQuote,
    LightningReceiveRequestStatus, RequestLightningReceiveInput, RequestLightningSendInput,
    ServiceProvider, ServiceProviderError, SparkFeeAttributionStatus,
};
use crate::utils::preimage_swap::{SwapNodesForPreimageRequest, swap_nodes_for_preimage};
use crate::utils::secret_sharing;
use crate::utils::time::prost_timestamp_to_web_time;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::PublicKey;
use hex::ToHex;
use lightning_invoice::{Bolt11Invoice, Bolt11InvoiceDescriptionRef};
use platform_utils::time::{SystemTime, UNIX_EPOCH};
use prost::Message as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, error, warn};
use utils::amount::{msat_to_sat_ceil, msat_to_sat_floor, sat_to_msat};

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
    /// The markup of the fee quote the invoice was issued under. Unset on an
    /// unquoted invoice.
    #[serde(default)]
    pub quote_fee: Option<ReceiveQuoteFee>,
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
            quote_fee: None,
        })
    }
}

/// A receive quote that passed validation, to be attested once the invoice's
/// payment hash exists.
struct AcceptedReceiveQuote {
    issued_quote: IssuedQuote,
    /// What the invoice must be issued for: the quote's gross, or zero on an
    /// amountless one.
    invoiced_sats: u64,
    fee: ReceiveQuoteFee,
}

/// What a send quote prices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendQuoteAmount {
    /// The invoice's own amount, the fees on top.
    Invoice,
    /// What an amountless invoice is paid, the fees on top.
    Payment(u64),
    /// What the wallet spends in all. An amountless invoice is paid what is
    /// left after the fees. An invoice with its own amount is paid that, and
    /// the fees take the rest.
    Total(u64),
}

/// A send quote checked against the invoice it pays, ready to fund.
#[derive(Debug, Clone)]
pub struct QuotedLightningSend {
    pub issued_quote: IssuedQuote,
    /// The transfer the quote is single-use for: the send is keyed on it.
    pub transfer_id: TransferId,
    pub payment_hash: sha256::Hash,
    /// The payment the quote prices, which its signature binds.
    pub payment_msats: u64,
    /// `payment_msats` in sats, rounded up.
    pub amount_sats: u64,
    /// The amount of an amountless invoice, which the SSP is told again when
    /// the send is committed. `None` for an invoice that carries its own.
    pub amount_to_send: Option<u64>,
    /// What the wallet parts with: the invoice amount plus every fee, partner
    /// markup included.
    pub total_sats: u64,
    /// What to fund for each receiver, in manifest order.
    pub buckets: Vec<SendManifestBucket>,
    /// When the quote stops being committable, in seconds since the epoch.
    pub expires_at: u64,
    manifest: TransferManifest,
}

impl QuotedLightningSend {
    /// Refuses a quote past its expiry, which the SSP no longer commits.
    pub fn check_unexpired(&self) -> Result<(), QuoteError> {
        check_unexpired(self.expires_at)
    }

    /// Whether the quote carries a partner fee. Without one, quoting the send
    /// adds nothing to an unquoted one.
    pub fn carries_partner_fee(&self) -> bool {
        manifest_has_partner_markup(&self.manifest)
    }

    /// What this wallet signs as the quote's sole sender.
    pub fn sign_quote_request(&self) -> SignQuoteRequest {
        SignQuoteRequest::TransferManifest {
            serialized_manifest: self.issued_quote.serialized_manifest.clone(),
        }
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

    /// Creates a Lightning invoice paying `identity_pubkey` (this wallet when
    /// unset).
    ///
    /// With `quote_basis` set, the invoice is first priced by an SSP fee quote
    /// whose `amount_sats` is read on that basis, and this wallet attests to the
    /// quote. The invoice is unquoted only when the SSP prices no partner fee:
    /// a quote that can't be had, doesn't check out or can't be committed fails
    /// the receive, like any other SSP call it depends on.
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "the receive's terms, quoted or not, come in as one call"
    )]
    pub async fn create_lightning_invoice(
        &self,
        amount_sats: u64,
        description: Option<InvoiceDescription>,
        preimage: InvoicePreimage,
        expiry_secs: Option<u32>,
        include_spark_address: bool,
        identity_pubkey: Option<PublicKey>,
        quote_basis: Option<ReceiveAmountBasis>,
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

        let own_identity_pubkey = self.spark_signer.get_identity_public_key().await?;
        let identity_pubkey = identity_pubkey.unwrap_or(own_identity_pubkey);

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

        // A Spark fallback address would let the payer settle without the fee,
        // so a fee-bearing quote is never combined with one.
        let quote = match quote_basis {
            Some(basis) if !include_spark_address => {
                self.receive_quote(amount_sats, basis, identity_pubkey, own_identity_pubkey)
                    .await?
            }
            _ => None,
        };
        // The SSP refuses a quoted request naming anything but the manifest's gross.
        let invoiced_sats = quote
            .as_ref()
            .map_or(amount_sats, |quote| quote.invoiced_sats);
        let input = RequestLightningReceiveInput {
            receiver_identity_pubkey: Some(identity_pubkey.serialize().to_vec().encode_hex()),
            amount_sats: invoiced_sats,
            network: self.network.into(),
            payment_hash: payment_hash.encode_hex(),
            description_hash: description_hash.map(|h| h.encode_hex()),
            expiry_secs: Some(expiry.into()),
            memo: memo.clone(),
            include_spark_address,
            spark_invoice: None,
        };
        let invoice = match &quote {
            Some(quote) => {
                self.request_quoted_lightning_receive(input, quote, payment_hash)
                    .await?
            }
            None => self.ssp_client.request_lightning_receive(input).await?,
        };
        let decoded_invoice = Bolt11Invoice::from_str(&invoice.invoice.encoded_invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;

        // Must precede the preimage share store and the return: a mismatch has to
        // abort the receive before the invoice can reach a payer.
        validate_received_invoice(
            &decoded_invoice,
            payment_hash,
            self.network.into(),
            invoiced_sats,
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
                // The attestor of a quoted receive owns its preimage shares,
                // also when it attests for another payee.
                if quote.is_some() {
                    own_identity_pubkey
                } else {
                    identity_pubkey
                },
            )
            .await?;
        }

        let mut payment: LightningReceivePayment = invoice.try_into()?;
        payment.quote_fee = quote.map(|quote| quote.fee);
        Ok(payment)
    }

    /// A receive quote for `amount_sats` read on `basis`, checked before this
    /// wallet attests to it. `None` when the SSP prices no partner fee.
    async fn receive_quote(
        &self,
        amount_sats: u64,
        basis: ReceiveAmountBasis,
        payee: PublicKey,
        attestor: PublicKey,
    ) -> Result<Option<AcceptedReceiveQuote>, ServiceError> {
        // Without the hashing quotes need, nothing could be attested.
        if !cfg!(feature = "quotes") {
            return Ok(None);
        }
        let delegated_payee = (payee != attestor).then_some(payee);
        let quote = attributed_quote(&self.ssp_client, || {
            self.ssp_client.lightning_receive_quote(
                self.network.into(),
                amount_sats,
                basis,
                delegated_payee,
            )
        })
        .await?;
        let manifest = decode_manifest(&quote.issued_quote)?;
        // A quote with no partner fee adds nothing to an unquoted receive, and
        // one paying its payee the whole transfer leaves the payee's wallet no
        // share to tell its receive apart from a plain one.
        if !manifest_has_partner_markup(&manifest) {
            return Ok(None);
        }
        self.check_quote_network(&manifest)?;
        check_unexpired(quote_expiry(&manifest)?)?;
        validate_quoted_receive_manifest(&manifest, amount_sats, basis, &payee, &attestor)?;
        let invoiced_sats = match manifest_denomination(&manifest) {
            ManifestDenomination::Sats => manifest_gross_sats(&manifest)?,
            ManifestDenomination::Bps => 0,
        };
        Ok(Some(AcceptedReceiveQuote {
            issued_quote: quote.issued_quote,
            invoiced_sats,
            fee: receive_quote_fee(&manifest, &payee)?,
        }))
    }

    /// Requests the invoice under `quote`, attesting to it for `payment_hash`.
    async fn request_quoted_lightning_receive(
        &self,
        input: RequestLightningReceiveInput,
        quote: &AcceptedReceiveQuote,
        payment_hash: sha256::Hash,
    ) -> Result<crate::ssp::LightningReceiveRequest, ServiceError> {
        let signed = self
            .spark_signer
            .sign_quote(SignQuoteRequest::ReceiveAttestation {
                serialized_manifest: quote.issued_quote.serialized_manifest.clone(),
                payment_hash: payment_hash.to_byte_array(),
            })
            .await?;
        Ok(self
            .ssp_client
            .request_quoted_lightning_receive(
                input,
                &CommittedReceiveQuote {
                    issued_quote: quote.issued_quote.clone(),
                    attestor_signature: signed.signature.serialize_der().to_vec(),
                },
            )
            .await?)
    }

    /// Refuses a quote for another network.
    fn check_quote_network(&self, manifest: &TransferManifest) -> Result<(), QuoteError> {
        if manifest.network != i32::from(self.network.to_proto_network()) {
            return Err(QuoteError::invalid(format!(
                "quote is for network {}, not {}",
                manifest.network, self.network
            )));
        }
        Ok(())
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

        Ok(self
            .request_committed_lightning_send(
                transfer,
                transfer_id,
                invoice,
                amount_to_send,
                payment_hash,
                None,
            )
            .await)
    }

    /// Asks the SSP to pay a send whose preimage swap is already committed with
    /// the operators.
    ///
    /// Returns `None` when there is nothing left to pay: the transfer is gone,
    /// it settled or was released on its own, or it never committed leaves under
    /// a preimage condition. The type check is what keeps a Spark-routed send,
    /// which pays the invoice without ever involving the SSP, from being paid a
    /// second time over Lightning.
    ///
    /// A quoted send resumes with the quote it committed its leaves under: the
    /// SSP must pay it against the same split.
    pub async fn resume_lightning_send(
        &self,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
        quote: Option<&IssuedQuote>,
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

        let quote = quote.map(committed_send_quote).transpose()?;
        let lightning_send_payment = self
            .request_lightning_send(
                &transfer,
                transfer_id,
                invoice,
                amount_to_send,
                quote.as_ref(),
            )
            .await?;

        Ok(Some(PayLightningResult {
            transfer,
            lightning_send_payment: Some(lightning_send_payment),
            payment_hash,
        }))
    }

    /// Asks the SSP for a fee quote on paying `invoice` for `amount`, committing
    /// `transfer_id` when set, and checks it. A quote without a partner fee is
    /// returned even if expired: its send goes on unquoted, so a device clock
    /// ahead of the SSP's must not fail it.
    pub async fn fetch_lightning_send_quote(
        &self,
        invoice: &str,
        amount: SendQuoteAmount,
        transfer_id: Option<&TransferId>,
    ) -> Result<QuotedLightningSend, ServiceError> {
        let (amount_sats, basis) = match amount {
            SendQuoteAmount::Invoice => (None, ReceiveAmountBasis::Net),
            SendQuoteAmount::Payment(sats) => (Some(sats), ReceiveAmountBasis::Net),
            SendQuoteAmount::Total(sats) => (Some(sats), ReceiveAmountBasis::Gross),
        };
        let invoice_has_amount = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?
            .amount_milli_satoshis()
            .is_some_and(|msat| msat > 0);
        // The SSP refuses a payment amount beside the invoice's own.
        let amount_sats =
            amount_sats.filter(|_| !invoice_has_amount || basis == ReceiveAmountBasis::Gross);
        let quote = attributed_quote(&self.ssp_client, || {
            self.ssp_client.lightning_send_quote(
                invoice,
                amount_sats,
                basis,
                transfer_id.map(ToString::to_string),
            )
        })
        .await?;
        let payment_msats = quote
            .payment_msats
            .ok_or_else(|| QuoteError::invalid("the send quote names no payment"))?;
        let quoted = self
            .verify_lightning_send_quote(invoice, &quote.issued_quote, payment_msats, amount)
            .await?;
        if transfer_id.is_some_and(|id| *id != quoted.transfer_id) {
            return Err(QuoteError::invalid("the quote commits another transfer").into());
        }
        if quoted.carries_partner_fee() {
            quoted.check_unexpired()?;
        }
        Ok(quoted)
    }

    /// Checks a send quote before any leaf is funded against it: the SSP signed
    /// it for this invoice and `payment_msats`, which is the payment `amount`
    /// asks for, it is for this network, and this wallet is its sole sender.
    /// Re-run on a quote carried over from elsewhere, since only the SSP
    /// signature vouches for it. Whether it is still committable is
    /// [`QuotedLightningSend::check_unexpired`].
    pub async fn verify_lightning_send_quote(
        &self,
        invoice: &str,
        issued_quote: &IssuedQuote,
        payment_msats: u64,
        amount: SendQuoteAmount,
    ) -> Result<QuotedLightningSend, ServiceError> {
        let decoded_invoice = Bolt11Invoice::from_str(invoice)
            .map_err(|err| ServiceError::InvoiceDecodingError(err.to_string()))?;
        if decoded_invoice.network() != self.network.into() {
            return Err(ServiceError::ValidationError(
                "Invoice network does not match".to_string(),
            ));
        }
        let manifest = decode_manifest(issued_quote)?;
        let total_sats = manifest_gross_sats(&manifest)?;
        let invoice_msats = decoded_invoice
            .amount_milli_satoshis()
            .filter(|msat| *msat > 0);
        let expected_msats = match (invoice_msats, amount) {
            (Some(msats), SendQuoteAmount::Invoice) => Some(msats),
            (Some(msats), SendQuoteAmount::Payment(sats)) if sats == msat_to_sat_ceil(msats) => {
                Some(msats)
            }
            (None, SendQuoteAmount::Payment(sats)) if sats > 0 => Some(sat_to_msat(sats)),
            // An invoice with its own amount is paid exactly that: what the
            // total leaves beyond it and the fees goes to the fees.
            (_, SendQuoteAmount::Total(sats)) => {
                if total_sats != sats {
                    return Err(QuoteError::invalid(format!(
                        "the quote spends {total_sats} sats, not the {sats} asked for"
                    ))
                    .into());
                }
                invoice_msats
            }
            _ => {
                return Err(
                    QuoteError::invalid("the quoted amount does not fit the invoice").into(),
                );
            }
        };
        if expected_msats.is_some_and(|msats| msats != payment_msats) || payment_msats == 0 {
            return Err(QuoteError::invalid(format!(
                "the quote prices a payment of {payment_msats} msat"
            ))
            .into());
        }
        // An amountless invoice is paid the amount the commit names, in sats.
        let amount_to_send = match invoice_msats {
            Some(_) => None,
            None if sat_to_msat(msat_to_sat_floor(payment_msats)) == payment_msats => {
                Some(msat_to_sat_floor(payment_msats))
            }
            None => {
                return Err(
                    QuoteError::invalid("an amountless invoice is paid in whole satoshis").into(),
                );
            }
        };
        let amount_sats = msat_to_sat_ceil(payment_msats);
        let payment_hash = *decoded_invoice.payment_hash();

        verify_identity_signature(
            &send_issuance_digest(
                &issued_quote.serialized_manifest,
                &payment_hash.to_byte_array(),
                payment_msats,
            )?,
            &issued_quote.issuer_signature,
            &self.ssp_client.identity_public_key(),
        )?;
        self.check_quote_network(&manifest)?;
        let sender = self.spark_signer.get_identity_public_key().await?;
        let buckets = validate_quoted_send_manifest(&manifest, amount_sats, &sender)?;
        quoted_send_expiry(&manifest)?;

        Ok(QuotedLightningSend {
            issued_quote: issued_quote.clone(),
            transfer_id: TransferId::from_str(&manifest.transfer_id)
                .map_err(|e| QuoteError::invalid(format!("quote transfer id: {e}")))?,
            payment_hash,
            payment_msats,
            amount_sats,
            amount_to_send,
            total_sats,
            buckets,
            expires_at: quote_expiry(&manifest)?,
            manifest,
        })
    }

    /// Pays `invoice` under `quote`: each of `leaves` goes to the receiver it
    /// is paired with, which must fund every bucket of the quote exactly. This
    /// wallet signs the manifest as its sole sender, and the operators enforce
    /// the split.
    pub async fn pay_quoted_lightning_invoice(
        &self,
        invoice: &str,
        quote: &QuotedLightningSend,
        leaves: &[(LeafKeyTweak, PublicKey)],
    ) -> Result<PayLightningResult, ServiceError> {
        let request = self.prepare_quoted_lightning_send(quote, leaves);
        let prepared = self.spark_signer.prepare_transfer(request).await?;
        let manifest_hash_signature = self
            .spark_signer
            .sign_quote(quote.sign_quote_request())
            .await?
            .signature;
        self.submit_quoted_lightning_send(
            invoice,
            quote,
            leaves,
            prepared,
            &manifest_hash_signature,
        )
        .await
    }

    /// The signer request for a quoted send's key tweaks, each leaf going to
    /// the receiver it is paired with, for a signer that approves it apart.
    pub fn prepare_quoted_lightning_send(
        &self,
        quote: &QuotedLightningSend,
        leaves: &[(LeafKeyTweak, PublicKey)],
    ) -> PrepareTransferRequest {
        self.transfer_service.build_prepare_transfer_request(
            &quote.transfer_id,
            leaves.iter().map(|(leaf, receiver)| (leaf, *receiver)),
        )
    }

    /// [`pay_quoted_lightning_invoice`](Self::pay_quoted_lightning_invoice)
    /// with the key tweaks and manifest signature produced elsewhere, by a
    /// signer that approved them.
    pub async fn submit_quoted_lightning_send(
        &self,
        invoice: &str,
        quote: &QuotedLightningSend,
        leaves: &[(LeafKeyTweak, PublicKey)],
        prepared: PreparedTransfer,
        manifest_hash_signature: &bitcoin::secp256k1::ecdsa::Signature,
    ) -> Result<PayLightningResult, ServiceError> {
        // Selecting and swapping leaves takes time, so the quote may have
        // lapsed since it was checked. No margin: the SSP still commits a quote
        // that lapses after the operators hold the transfer, as a resume does.
        quote.check_unexpired()?;
        check_buckets_funded(&quote.buckets, leaves)?;
        self.notify_before_send_lightning(&quote.transfer_id, invoice, quote.amount_sats)
            .await?;

        let expiry_time = quoted_send_expiry(&quote.manifest)?;
        let transfer_request = self
            .transfer_service
            .assemble_manifest_transfer(
                &quote.transfer_id,
                leaves,
                Some(&quote.payment_hash),
                expiry_time,
                quote.manifest.clone(),
                manifest_hash_signature,
                prepared,
            )
            .await?;

        let swap = self
            .operator_pool
            .get_coordinator()
            .client
            .initiate_preimage_swap_v4(
                InitiatePreimageSwapV4Request {
                    payment_hash: quote.payment_hash.to_byte_array().to_vec(),
                    invoice_amount: Some(InvoiceAmount {
                        invoice_amount_proof: Some(InvoiceAmountProof {
                            bolt11_invoice: invoice.to_string(),
                        }),
                        value_sats: quote.amount_sats,
                    }),
                    reason: i32::from(PreimageSwapReason::Send),
                    // A send's terms are bound by the SSP's own signature over
                    // the payment hash, so it attests with an empty signature.
                    attestor_identity_public_key: self
                        .ssp_client
                        .identity_public_key()
                        .serialize()
                        .to_vec(),
                    attestor_signature: Vec::new(),
                    transfer_v3_request: Some(transfer_request),
                },
                Some(quote.transfer_id.to_string()),
            )
            .await;
        let transfer = match swap {
            Ok(response) => transfer_from_preimage_swap(response)?,
            // As on an unquoted send: the swap can commit and still lose its
            // response, and only the SSP request below finishes the send.
            Err(e) => {
                self.transfer_service
                    .recover_committed_transfer(&quote.transfer_id, e.into())
                    .await?
            }
        };

        let committed_quote = CommittedSendQuote {
            issued_quote: quote.issued_quote.clone(),
            total_sats: quote.total_sats,
        };
        Ok(self
            .request_committed_lightning_send(
                transfer,
                &quote.transfer_id,
                invoice,
                quote.amount_to_send,
                quote.payment_hash,
                Some(&committed_quote),
            )
            .await)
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

    /// Asks the SSP to pay a send the operators already hold the leaves for. A
    /// failed request is no error: that would tell the caller that nothing was
    /// sent, and a second send would pay twice or find the wallet short.
    async fn request_committed_lightning_send(
        &self,
        transfer: Transfer,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
        payment_hash: sha256::Hash,
        quote: Option<&CommittedSendQuote>,
    ) -> PayLightningResult {
        let lightning_send_payment = self
            .request_lightning_send(&transfer, transfer_id, invoice, amount_to_send, quote)
            .await
            .inspect_err(|e| {
                warn!("The request for the SSP to pay transfer {transfer_id} failed: {e:?}");
            })
            .ok();
        PayLightningResult {
            transfer,
            lightning_send_payment,
            payment_hash,
        }
    }

    async fn request_lightning_send(
        &self,
        transfer: &Transfer,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
        quote: Option<&CommittedSendQuote>,
    ) -> Result<LightningSendPayment, ServiceError> {
        let input = RequestLightningSendInput {
            encoded_invoice: invoice.to_string(),
            // The transfer id keys the request, so a repeat, whether the
            // client's own retry or a resume that cannot tell a lost response
            // from a lost request, resolves to the request the SSP already has.
            // Setting idempotency_key as well is refused outright: "Only
            // idempotency_key or user_outbound_transfer_external_id is needed".
            idempotency_key: None,
            amount_sats: amount_to_send,
            user_outbound_transfer_external_id: Some(transfer_id.to_string()),
        };
        let request = match quote {
            Some(quote) => {
                self.ssp_client
                    .request_quoted_lightning_send(input, quote)
                    .await?
            }
            None => self.ssp_client.request_lightning_send(input).await?,
        };
        let mut lightning_send_payment: LightningSendPayment = request.try_into()?;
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

/// How far past the default send expiry a manifest's own may fall, for the
/// difference between this wallet's clock and the SSP's.
const MANIFEST_EXPIRY_SKEW_SECS: u64 = 60 * 60;

/// When a quoted send's leaves come back to the sender if the SSP never settles
/// it: the expiry its manifest names, which the operators refuse any other for,
/// or the default when it names none. A manifest may not hold the leaves longer
/// than an unquoted send does.
fn quoted_send_expiry(manifest: &TransferManifest) -> Result<SystemTime, QuoteError> {
    let default = SystemTime::now()
        .checked_add(Duration::from_secs(DEFAULT_SEND_EXPIRY_SECS))
        .ok_or_else(|| QuoteError::invalid("the default send expiry is out of range"))?;
    let Some(expiry) = &manifest.transfer_expiry_time else {
        return Ok(default);
    };
    let expiry = prost_timestamp_to_web_time(expiry)
        .ok_or_else(|| QuoteError::invalid("the manifest's transfer expiry is unreadable"))?;
    if default
        .checked_add(Duration::from_secs(MANIFEST_EXPIRY_SKEW_SECS))
        .is_some_and(|limit| expiry > limit)
    {
        return Err(QuoteError::invalid(
            "the manifest holds the leaves longer than a send may",
        ));
    }
    Ok(expiry)
}

/// Whether a quote went unattributed for a reason on the partner token's side,
/// which a fresh token may resolve: none was sent, it was rejected, or it names
/// a partner the SSP doesn't know.
fn partner_token_failed(status: SparkFeeAttributionStatus) -> bool {
    matches!(
        status,
        SparkFeeAttributionStatus::NotProvided
            | SparkFeeAttributionStatus::TokenInvalid
            | SparkFeeAttributionStatus::UnknownPartner
    )
}

/// The quote `fetch` gets, asked for again after refreshing the partner token
/// when it failed. A token that still fails leaves the quote without a
/// partner fee, which is logged as an error: payments go on, but uncharged.
async fn attributed_quote<F, Fut>(
    ssp_client: &ServiceProvider,
    fetch: F,
) -> Result<LightningQuote, ServiceError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<LightningQuote, ServiceProviderError>>,
{
    let quote = fetch().await?;
    if !partner_token_failed(quote.attribution_status) {
        return Ok(quote);
    }
    ssp_client.refresh_extra_headers().await;
    let quote = fetch().await?;
    match quote.attribution_status {
        status if partner_token_failed(status) => {
            error!("The partner token was not accepted ({status:?}): no partner fee is charged");
        }
        status => debug!("A refreshed partner token was accepted: {status:?}"),
    }
    Ok(quote)
}

/// The manifest format this wallet validates.
const MANIFEST_VERSION: u32 = 1;

/// The transfer a send quote commits, read without checking the quote.
pub fn send_quote_transfer_id(issued_quote: &IssuedQuote) -> Result<TransferId, QuoteError> {
    let manifest = decode_manifest(issued_quote)?;
    TransferId::from_str(&manifest.transfer_id)
        .map_err(|e| QuoteError::invalid(format!("quote transfer id: {e}")))
}

fn decode_manifest(issued_quote: &IssuedQuote) -> Result<TransferManifest, QuoteError> {
    decode_manifest_bytes(&issued_quote.serialized_manifest)
}

/// Decodes a manifest the SSP serialized, refusing any that holds more than
/// this wallet reads. What is signed is hashed from these bytes, while the
/// operators are sent the decoded copy, so a field it doesn't know would be
/// signed unchecked and dropped from what the operators see.
fn decode_manifest_bytes(serialized: &[u8]) -> Result<TransferManifest, QuoteError> {
    let manifest = TransferManifest::decode(serialized)
        .map_err(|e| QuoteError::invalid(format!("undecodable manifest: {e}")))?;
    if manifest.version != MANIFEST_VERSION {
        return Err(QuoteError::invalid(format!(
            "unsupported manifest version {}",
            manifest.version
        )));
    }
    if manifest.encode_to_vec() != serialized {
        return Err(QuoteError::invalid(
            "manifest holds fields this wallet does not read",
        ));
    }
    Ok(manifest)
}

/// The quote a send committed its leaves under, as the SSP is asked to pay it.
fn committed_send_quote(issued_quote: &IssuedQuote) -> Result<CommittedSendQuote, QuoteError> {
    Ok(CommittedSendQuote {
        total_sats: manifest_gross_sats(&decode_manifest(issued_quote)?)?,
        issued_quote: issued_quote.clone(),
    })
}

fn check_unexpired(expires_at: u64) -> Result<(), QuoteError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if expires_at <= now {
        return Err(QuoteError::Expired);
    }
    Ok(())
}

fn quote_expiry(manifest: &TransferManifest) -> Result<u64, QuoteError> {
    manifest
        .quote_expiry_time
        .as_ref()
        .and_then(|t| u64::try_from(t.seconds).ok())
        .ok_or_else(|| QuoteError::invalid("quote has no expiry"))
}

/// Refuses leaves that do not fund each bucket exactly: the operators enforce
/// exact cover per receiver, so a mismatch would strand the leaves at prepare.
fn check_buckets_funded(
    buckets: &[SendManifestBucket],
    leaves: &[(LeafKeyTweak, PublicKey)],
) -> Result<(), QuoteError> {
    let mut funded: Vec<(PublicKey, u64)> = Vec::new();
    for (leaf, receiver) in leaves {
        match funded.iter_mut().find(|(key, _)| key == receiver) {
            Some((_, sats)) => *sats = sats.saturating_add(leaf.node.value),
            None => funded.push((*receiver, leaf.node.value)),
        }
    }
    let exact = funded.len() == buckets.len()
        && buckets.iter().all(|bucket| {
            funded.iter().any(|(key, sats)| {
                *key == bucket.receiver_identity_public_key && *sats == bucket.amount_sats
            })
        });
    if exact {
        Ok(())
    } else {
        Err(QuoteError::invalid(
            "the leaves do not fund each of the quote's receivers exactly",
        ))
    }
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
#[cfg(feature = "quotes")]
mod quoted_payment_tests;

#[cfg(test)]
mod preimage_scalar_tests;
