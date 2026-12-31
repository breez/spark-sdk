//! External (foreign) high-level Spark signer trait.
//!
//! Mirrors `spark_wallet::SparkSigner` using FFI-compatible types so an
//! integrator can implement the Spark flow-signing surface directly.
//! The SDK wraps an implementation in
//! [`ExternalSparkSignerAdapter`](super::ExternalSparkSignerAdapter) to obtain a
//! native `spark_wallet::SparkSigner`.

use crate::error::SignerError;

use super::external_spark_types::{
    ExternalFrostJob, ExternalFrostShareResult, ExternalPrepareClaimRequest,
    ExternalPrepareLightningReceiveRequest, ExternalPrepareStaticDepositClaimRequest,
    ExternalPrepareStaticDepositRequest, ExternalPrepareTokenTransactionRequest,
    ExternalPrepareTransferRequest, ExternalPreparedClaim, ExternalPreparedLightningReceive,
    ExternalPreparedStaticDeposit, ExternalPreparedStaticDepositClaim,
    ExternalPreparedTokenTransaction, ExternalPreparedTransfer, ExternalSignQuoteRequest,
    ExternalSignSparkInvoiceRequest, ExternalSignStaticDepositRefundRequest,
    ExternalSignWatchtowerExitRecoveryRequest, ExternalSignedQuote, ExternalSignedSparkInvoice,
    ExternalStartStaticDepositRefundRequest, ExternalStartWatchtowerExitRecoveryRequest,
    ExternalStartedStaticDepositRefund, ExternalStartedWatchtowerExitRecovery,
};
use super::external_types::{
    EcdsaSignatureBytes, ExternalFrostSignature, ExternalTreeNodeId, PublicKeyBytes,
    SchnorrSignatureBytes,
};

/// FFI-compatible mirror of `spark_wallet::SparkSigner`.
#[cfg_attr(
    feature = "uniffi",
    uniffi::export(with_foreign, async_runtime = "tokio")
)]
#[macros::async_trait]
pub trait ExternalSparkSigner: Send + Sync {
    /// The wallet identity public key (33 bytes compressed).
    async fn get_identity_public_key(&self) -> Result<PublicKeyBytes, SignerError>;

    /// The public key of the leaf signing key derived from `leaf_id`.
    async fn get_public_key_for_leaf(
        &self,
        leaf_id: ExternalTreeNodeId,
    ) -> Result<PublicKeyBytes, SignerError>;

    /// Whether this signer is backed by a remote service, so its operations are
    /// network round-trips rather than local computation. Local signers return
    /// false; a hosted signer like Turnkey returns true. With a remote signer the
    /// SDK skips redundant calls, e.g. re-deriving keys for leaves it has already
    /// verified, and does not support the watchtower fee ladder. The SDK reads it
    /// once, when it is built.
    fn is_remote(&self) -> bool {
        false
    }

    /// Whether `prepare_transfer` can send the leaves of one transfer to
    /// different receivers, honouring each leaf's `receiver_public_key`. A
    /// signer that cannot is never asked to: its Lightning sends carry no
    /// partner fee. Only a Rust or JavaScript (not React Native) signer may
    /// leave it out, which means false. The SDK reads it once, when it is built.
    fn supports_split_transfers(&self) -> bool {
        false
    }

    /// Whether [`sign_frost`](Self::sign_frost) can sign jobs whose
    /// `adaptor_v2` is set, with version 2 adaptor signing. The SDK only sets it
    /// for a signer that returns true. The SDK reads it once, when it is built.
    fn supports_adaptor_v2(&self) -> bool;

    /// The static-deposit signing public key at `index`.
    async fn get_static_deposit_public_key(
        &self,
        index: u32,
    ) -> Result<PublicKeyBytes, SignerError>;

    /// ECDSA-sign a server authentication challenge with the identity key.
    async fn sign_authentication_challenge(
        &self,
        challenge: Vec<u8>,
    ) -> Result<EcdsaSignatureBytes, SignerError>;

    /// ECDSA-sign an arbitrary user message with the identity key.
    async fn sign_message(&self, message: Vec<u8>) -> Result<EcdsaSignatureBytes, SignerError>;

    /// Schnorr-sign `sighash` to spend a tree leaf's P2TR refund output as a
    /// BIP341 key-path spend (empty script tree), with the leaf signing key
    /// derived from `leaf_id`.
    async fn sign_leaf_refund_spend(
        &self,
        leaf_id: ExternalTreeNodeId,
        sighash: Vec<u8>,
    ) -> Result<SchnorrSignatureBytes, SignerError>;

    /// Produce FROST shares for a batch of jobs.
    async fn sign_frost(
        &self,
        jobs: Vec<ExternalFrostJob>,
    ) -> Result<Vec<ExternalFrostShareResult>, SignerError>;

    /// Prepare an outbound transfer (key-tweak + packages + payload signature).
    async fn prepare_transfer(
        &self,
        request: ExternalPrepareTransferRequest,
    ) -> Result<ExternalPreparedTransfer, SignerError>;

    /// Claim an inbound transfer (key-tweak step).
    async fn prepare_claim(
        &self,
        request: ExternalPrepareClaimRequest,
    ) -> Result<ExternalPreparedClaim, SignerError>;

    /// Prepare a Lightning receive (in-enclave preimage + Feldman split).
    async fn prepare_lightning_receive(
        &self,
        request: ExternalPrepareLightningReceiveRequest,
    ) -> Result<ExternalPreparedLightningReceive, SignerError>;

    /// Prepare a static deposit (export secret to SSP + FROST-sign tree txs).
    async fn prepare_static_deposit(
        &self,
        request: ExternalPrepareStaticDepositRequest,
    ) -> Result<ExternalPreparedStaticDeposit, SignerError>;

    /// Begin a static-deposit refund (user-commits-first).
    ///
    /// The implementation keeps the nonce behind the returned commitment until
    /// [`sign_static_deposit_refund`](Self::sign_static_deposit_refund)
    /// consumes it, and signs with it once: signing twice under one nonce leaks
    /// the signing share.
    async fn start_static_deposit_refund(
        &self,
        request: ExternalStartStaticDepositRefundRequest,
    ) -> Result<ExternalStartedStaticDepositRefund, SignerError>;

    /// Finish a static-deposit refund (aggregate into the final signature).
    async fn sign_static_deposit_refund(
        &self,
        request: ExternalSignStaticDepositRefundRequest,
    ) -> Result<ExternalFrostSignature, SignerError>;

    /// Begin the recovery of a watchtower-exited leaf: return the public key of
    /// the leaf's signing key (derived from `leaf_id`), a fresh FROST nonce
    /// commitment, and the identity key's ECDSA signature over the SHA-256 hash
    /// of `user_statement`.
    ///
    /// The implementation keeps the nonce behind the returned commitment until
    /// [`sign_watchtower_exit_recovery`](Self::sign_watchtower_exit_recovery)
    /// consumes it, and signs with it once: signing twice under one nonce leaks
    /// the signing share.
    async fn start_watchtower_exit_recovery(
        &self,
        request: ExternalStartWatchtowerExitRecoveryRequest,
    ) -> Result<ExternalStartedWatchtowerExitRecovery, SignerError>;

    /// Finish the recovery: sign with the leaf's signing key under the nonce
    /// committed by `start_watchtower_exit_recovery`, and aggregate the
    /// operators' shares into the final signature.
    async fn sign_watchtower_exit_recovery(
        &self,
        request: ExternalSignWatchtowerExitRecoveryRequest,
    ) -> Result<ExternalFrostSignature, SignerError>;

    /// Schnorr-sign a Spark invoice (sats or tokens) with the identity key.
    async fn sign_spark_invoice(
        &self,
        request: ExternalSignSparkInvoiceRequest,
    ) -> Result<ExternalSignedSparkInvoice, SignerError>;

    /// Schnorr-sign a token-transaction digest with the identity key.
    async fn prepare_token_transaction(
        &self,
        request: ExternalPrepareTokenTransactionRequest,
    ) -> Result<ExternalPreparedTokenTransaction, SignerError>;

    /// Prepare a static-deposit claim (export secret in the clear + sign).
    async fn prepare_static_deposit_claim(
        &self,
        request: ExternalPrepareStaticDepositClaimRequest,
    ) -> Result<ExternalPreparedStaticDepositClaim, SignerError>;

    /// ECDSA-sign a fee-bearing payment's quote with the identity key. Sign the
    /// digest [`quote_signing_digest`](crate::quote_signing_digest) computes
    /// from `request`, as is: unlike [`sign_message`](Self::sign_message), it
    /// is not hashed again.
    async fn sign_quote(
        &self,
        request: ExternalSignQuoteRequest,
    ) -> Result<ExternalSignedQuote, SignerError>;
}
