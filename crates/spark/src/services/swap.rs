use std::{str::FromStr, sync::Arc, time::Duration};

use bitcoin::consensus::serialize;
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use platform_utils::time::SystemTime;
use platform_utils::tokio;
use rand::rngs::OsRng;
use tracing::{debug, error, warn};

use crate::bitcoin::sighash_from_tx;
use crate::{
    Network,
    operator::{
        OperatorPool,
        rpc::spark::{
            AdaptorPublicKeyPackage, InitiateSwapPrimaryTransferRequest, TransferFilter,
            transfer_filter::Participant,
        },
    },
    services::{
        ClaimedLeaves, LeafKeyTweak, ServiceError, SigningResult, Transfer, TransferId,
        TransferService,
    },
    signer::{
        AggregateFrostRequest, FrostAdaptor, PrepareTransferRequest, PreparedTransfer, SparkSigner,
    },
    ssp::{
        LeavesSwapRequest, RequestSwapInput, ServiceProvider, ServiceProviderError, UserLeafInput,
    },
    tree::{TreeNode, TreeNodeId},
    utils::{backoff_delay_ms, frost::aggregate_frost, transactions::first_output},
};

const SWAP_EXPIRY_DURATION: Duration = Duration::from_secs(2 * 60);

const SSP_REQUEST_SWAP_MAX_ATTEMPTS: u32 = 5;
const SSP_REQUEST_SWAP_BASE_DELAY_MS: u64 = 100;
const SSP_REQUEST_SWAP_MAX_DELAY_MS: u64 = 3000;

fn is_retryable_ssp_error(error: &ServiceProviderError) -> bool {
    matches!(error, ServiceProviderError::Network { .. })
}

/// Swaps leaves with the service provider. A trait so that a test can stand in
/// for the provider.
#[macros::async_trait]
pub trait LeafSwapper: Send + Sync {
    /// Swaps `leaves` for leaves of `target_amounts`, or of the provider's
    /// choice when unset. An error means the provider did not confirm taking
    /// `leaves`: the caller may put them back in the pool, and a refresh drops
    /// any the provider took after all.
    async fn swap_leaves(
        &self,
        leaves: &[LeafKeyTweak],
        target_amounts: Option<Vec<u64>>,
    ) -> Result<SwapOutcome, ServiceError>;
}

/// What a swap came to once the service provider took the leaves it was
/// given. Those leaves are spent whichever variant this is.
#[derive(Debug)]
pub enum SwapOutcome {
    /// The provider's counter transfer, claimed and holding the value owed.
    Swapped(SwappedLeaves),
    /// The counter transfer could not be read or claimed now. The claim of
    /// pending transfers takes it later.
    Unclaimed(ServiceError),
    /// The counter transfer was claimed but does not hold the value owed.
    NotConserved(NotConserved),
}

impl SwapOutcome {
    /// [`SwapOutcome::Swapped`] when `received` holds `owed_sats`, otherwise
    /// [`SwapOutcome::NotConserved`].
    pub fn checked(owed_sats: u64, received: Vec<TreeNode>) -> Self {
        match SwappedLeaves::check(owed_sats, received) {
            Ok(swapped) => Self::Swapped(swapped),
            Err(not_conserved) => Self::NotConserved(not_conserved),
        }
    }
}

/// Leaves a swap returned that add up to exactly the value owed for the
/// leaves given. Only [`SwappedLeaves::check`] builds one.
#[derive(Clone, Debug)]
pub struct SwappedLeaves(Vec<TreeNode>);

impl SwappedLeaves {
    /// Takes `received` as the swap's output when it adds up to `owed_sats`.
    /// Their denominations are not checked: the provider may split one target
    /// amount across several leaves, so whether a target can be made from them
    /// is for the caller, who knows how it will spend them.
    pub fn check(owed_sats: u64, received: Vec<TreeNode>) -> Result<Self, NotConserved> {
        let received_sats = received
            .iter()
            .try_fold(0u64, |sum, leaf| sum.checked_add(leaf.value));
        if received_sats == Some(owed_sats) {
            return Ok(Self(received));
        }
        Err(NotConserved {
            claimed: received,
            owed_sats,
            received_sats: received_sats.unwrap_or(u64::MAX),
        })
    }

    pub fn into_leaves(self) -> Vec<TreeNode> {
        self.0
    }
}

/// Leaves a swap returned that do not add up to the value owed for the leaves
/// given. They belong to this wallet all the same.
#[derive(Debug)]
pub struct NotConserved {
    pub claimed: Vec<TreeNode>,
    pub owed_sats: u64,
    /// `u64::MAX` when the values overflow it.
    pub received_sats: u64,
}

impl NotConserved {
    pub fn to_error(&self) -> ServiceError {
        ServiceError::SwapNotConserved {
            owed_sats: self.owed_sats,
            received_sats: self.received_sats,
        }
    }
}

pub struct Swap {
    network: Network,
    operator_pool: Arc<OperatorPool>,
    spark_signer: Arc<dyn SparkSigner>,
    ssp_client: Arc<ServiceProvider>,
    transfer_service: Arc<TransferService>,
}

impl Swap {
    pub fn new(
        network: Network,
        operator_pool: Arc<OperatorPool>,
        spark_signer: Arc<dyn SparkSigner>,
        ssp_client: Arc<ServiceProvider>,
        transfer_service: Arc<TransferService>,
    ) -> Self {
        Swap {
            network,
            operator_pool,
            spark_signer,
            ssp_client,
            transfer_service,
        }
    }

    #[expect(clippy::needless_pass_by_value)]
    pub fn prepare_swap(
        &self,
        leaves: &[LeafKeyTweak],
        maybe_target_amounts: Option<Vec<u64>>,
    ) -> Result<PrepareTransferRequest, ServiceError> {
        debug!(
            "Starting swap for {} leaves, with target amounts: {:?}",
            leaves.len(),
            maybe_target_amounts
        );
        if leaves.is_empty() {
            return Err(ServiceError::Generic("no leaves to swap".to_string()));
        }

        if let Some(target_amounts) = &maybe_target_amounts {
            if target_amounts.is_empty() {
                return Err(ServiceError::InvalidAmount);
            }
            if target_amounts.contains(&0) {
                return Err(ServiceError::InvalidAmount);
            }
        }

        let leaf_sum: u64 = leaves.iter().map(|leaf| leaf.node.value).sum();

        let target_sum: u64 = maybe_target_amounts
            .as_ref()
            .map_or(leaf_sum, |target_amounts| target_amounts.iter().sum());

        if leaf_sum < target_sum {
            return Err(ServiceError::InsufficientFunds);
        }

        let transfer_id = TransferId::generate();
        let receiver_public_key = self.ssp_client.identity_public_key();

        Ok(self.transfer_service.build_transfer_approval_request(
            &transfer_id,
            leaves,
            &receiver_public_key,
        ))
    }

    /// Submits a swap of `leaves` once their transfer to the provider is signed
    /// as `prepared`. The outcome and errors are those of
    /// [`LeafSwapper::swap_leaves`].
    #[expect(clippy::too_many_lines)]
    pub async fn submit_swap(
        &self,
        transfer_id: TransferId,
        leaves: &[LeafKeyTweak],
        maybe_target_amounts: Option<Vec<u64>>,
        prepared: PreparedTransfer,
    ) -> Result<SwapOutcome, ServiceError> {
        let leaf_sum = leaves
            .iter()
            .try_fold(0u64, |sum, leaf| sum.checked_add(leaf.node.value))
            .ok_or(ServiceError::InvalidAmount)?;
        let expiry_time =
            SystemTime::now()
                .checked_add(SWAP_EXPIRY_DURATION)
                .ok_or(ServiceError::Generic(
                    "failed to compute swap expiry time".to_string(),
                ))?;
        let receiver_public_key = self.ssp_client.identity_public_key();
        let secp = Secp256k1::new();
        let cpfp_adaptor_private_key = SecretKey::new(&mut OsRng);
        let cpfp_adaptor_public_key = PublicKey::from_secret_key(&secp, &cpfp_adaptor_private_key);
        let cpfp_adaptor = FrostAdaptor {
            public_key: cpfp_adaptor_public_key,
            v2: self.spark_signer.supports_adaptor_v2(),
        };

        let mut prepared_transfer_request = self
            .transfer_service
            .assemble_transfer_request_with_prepared(
                &transfer_id,
                leaves,
                &receiver_public_key,
                None,
                Some(expiry_time),
                Some(cpfp_adaptor),
                prepared,
            )
            .await?;

        // For swap v3, direct transactions should not be provided - clear them from the transfer package
        if let Some(ref mut transfer_package) =
            prepared_transfer_request.transfer_request.transfer_package
        {
            transfer_package.direct_leaves_to_send.clear();
            transfer_package.direct_from_cpfp_leaves_to_send.clear();
        }

        let leaf_ids_for_log: Vec<String> = leaves.iter().map(|l| l.node.id.to_string()).collect();
        debug!(
            "leaf_lifecycle swap_rpc_initiate: transfer_id={} leaf_ids={:?}",
            transfer_id, leaf_ids_for_log
        );

        let rpc_result = self
            .operator_pool
            .get_coordinator()
            .client
            .initiate_swap_primary_transfer(InitiateSwapPrimaryTransferRequest {
                transfer: Some(prepared_transfer_request.transfer_request),
                adaptor_public_keys: Some(AdaptorPublicKeyPackage {
                    adaptor_public_key: cpfp_adaptor_public_key.serialize().to_vec(),
                    // Direct adaptor keys are not used for swap v3
                    direct_adaptor_public_key: Vec::new(),
                    direct_from_cpfp_adaptor_public_key: Vec::new(),
                    adaptor_v2: cpfp_adaptor.v2,
                }),
            })
            .await;

        let response = match rpc_result {
            Ok(r) => {
                debug!(
                    "leaf_lifecycle swap_rpc_success: transfer_id={} leaf_ids={:?}",
                    transfer_id, leaf_ids_for_log
                );
                r
            }
            Err(e) => {
                warn!(
                    "leaf_lifecycle swap_rpc_error: transfer_id={} leaf_ids={:?} error={:?}",
                    transfer_id, leaf_ids_for_log, e
                );
                return Err(e.into());
            }
        };

        let _transfer = response.transfer.ok_or(ServiceError::Generic(
            "response missing transfer".to_string(),
        ))?;

        // Build user_leaves for SSP request by aggregating FROST signatures with the signing
        // results from the RPC response. This produces the adaptor signatures needed by the SSP.
        let mut user_leaves = Vec::new();
        for signing_result in &response.signing_results {
            let leaf_id = TreeNodeId::from_str(&signing_result.leaf_id)
                .map_err(|_| ServiceError::Generic("invalid leaf_id in signing result".into()))?;

            // Find the matching SignedTx from prepared transfer
            let signed_tx = prepared_transfer_request
                .cpfp_signed_txs
                .iter()
                .find(|tx| tx.node_id == leaf_id)
                .ok_or_else(|| {
                    ServiceError::Generic(format!(
                        "No signed tx found for leaf_id: {}",
                        signing_result.leaf_id
                    ))
                })?;

            // Find the matching LeafKeyTweak to get the signing key
            let leaf_key_tweak = leaves
                .iter()
                .find(|l| l.node.id == leaf_id)
                .ok_or_else(|| {
                    ServiceError::Generic(format!(
                        "No leaf key tweak found for leaf_id: {}",
                        signing_result.leaf_id
                    ))
                })?;

            // Parse the verifying key from the signing result
            let verifying_key = PublicKey::from_slice(&signing_result.verifying_key)
                .map_err(|_| ServiceError::InvalidPublicKey)?;

            // Parse the signing result from the RPC response
            let refund_signing_result = signing_result
                .refund_tx_signing_result
                .as_ref()
                .ok_or_else(|| {
                    ServiceError::Generic("missing refund_tx_signing_result".to_string())
                })?;
            let signing_result_data: SigningResult = refund_signing_result.try_into()?;

            // The refund transaction spends the node transaction's output 0, so
            // that is the prevout the sighash commits to.
            let sighash = sighash_from_tx(
                &signed_tx.tx,
                0,
                first_output(&leaf_key_tweak.node.node_tx)?,
            )?;

            // Aggregate the user's already-produced FROST share (signed during
            // `prepare_transfer_request`, bound to `self_nonce_commitment`) with
            // the statechain shares, under the adaptor public key. This is pure
            // public math — no re-signing, so no signing key is needed here.
            let adaptor_signature = aggregate_frost(AggregateFrostRequest {
                message: sighash.as_byte_array(),
                statechain_signatures: signing_result_data.signature_shares,
                statechain_public_keys: signing_result_data.public_keys,
                verifying_key: &verifying_key,
                statechain_commitments: signing_result_data.signing_commitments,
                self_commitment: &signed_tx.self_nonce_commitment,
                public_key: &signed_tx.signing_public_key,
                self_signature: &signed_tx.user_signature,
                adaptor: Some(cpfp_adaptor),
            })
            .map_err(|e| ServiceError::Generic(format!("FROST aggregation failed: {e}")))?;

            user_leaves.push(UserLeafInput {
                leaf_id: leaf_id.to_string(),
                raw_unsigned_refund_transaction: hex::encode(serialize(&signed_tx.tx)),
                // Direct transactions are not used for swap v3
                direct_raw_unsigned_refund_transaction: None,
                direct_from_cpfp_raw_unsigned_refund_transaction: None,
                adaptor_added_signature: hex::encode(adaptor_signature.serialize().map_err(
                    |e| ServiceError::Generic(format!("Failed to serialize signature: {e}")),
                )?),
                direct_adaptor_added_signature: None,
                direct_from_cpfp_adaptor_added_signature: None,
            });
        }

        let request_swap_input = RequestSwapInput {
            adaptor_pubkey: hex::encode(cpfp_adaptor_public_key.serialize()),
            total_amount_sats: leaf_sum,
            target_amount_sats: maybe_target_amounts
                .clone()
                .unwrap_or_else(|| vec![leaf_sum]),
            fee_sats: 0, // TODO: Request fee estimate from SSP
            user_leaves,
            user_outbound_transfer_external_id: transfer_id.to_string(),
        };
        let owed_sats = request_swap_input
            .total_amount_sats
            .checked_sub(request_swap_input.fee_sats)
            .ok_or(ServiceError::InvalidAmount)?;

        let swap_response = {
            let mut attempt: u32 = 1;
            loop {
                match self
                    .ssp_client
                    .request_swap(request_swap_input.clone())
                    .await
                {
                    Ok(r) => break r,
                    Err(e)
                        if attempt < SSP_REQUEST_SWAP_MAX_ATTEMPTS
                            && is_retryable_ssp_error(&e) =>
                    {
                        let delay_ms = backoff_delay_ms(
                            SSP_REQUEST_SWAP_BASE_DELAY_MS,
                            attempt,
                            SSP_REQUEST_SWAP_MAX_DELAY_MS,
                        );
                        warn!(
                            "leaf_lifecycle swap_ssp_retry: transfer_id={} attempt={}/{} delay_ms={} error={:?}",
                            transfer_id, attempt, SSP_REQUEST_SWAP_MAX_ATTEMPTS, delay_ms, e
                        );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        attempt = attempt.saturating_add(1);
                    }
                    Err(e) => {
                        warn!(
                            "leaf_lifecycle swap_ssp_error_after_initiate: transfer_id={} leaf_ids={:?} attempt={}/{} error={:?}",
                            transfer_id,
                            leaf_ids_for_log,
                            attempt,
                            SSP_REQUEST_SWAP_MAX_ATTEMPTS,
                            e
                        );
                        return Err(e.into());
                    }
                }
            }
        };

        let outcome = match self.claim_counter_transfer(swap_response).await {
            Ok(claimed) => SwapOutcome::checked(owed_sats, claimed.into_leaves()),
            Err(e) => {
                warn!(
                    "leaf_lifecycle swap_claim_failed: transfer_id={transfer_id} leaf_ids={leaf_ids_for_log:?} error={e:?}"
                );
                SwapOutcome::Unclaimed(e)
            }
        };
        if let SwapOutcome::NotConserved(not_conserved) = &outcome {
            error!(
                "leaf_lifecycle swap_not_conserved: transfer_id={transfer_id} leaf_ids={leaf_ids_for_log:?} owed_sats={} received_sats={} received={:?}",
                not_conserved.owed_sats,
                not_conserved.received_sats,
                not_conserved
                    .claimed
                    .iter()
                    .map(|leaf| (leaf.id.to_string(), leaf.value))
                    .collect::<Vec<_>>()
            );
        }
        Ok(outcome)
    }

    /// Claims the transfer the provider sent back for a swap it accepted.
    async fn claim_counter_transfer(
        &self,
        swap_response: LeavesSwapRequest,
    ) -> Result<ClaimedLeaves, ServiceError> {
        let inbound_transfer_id = swap_response
            .inbound_transfer
            .and_then(|t| t.spark_id)
            .ok_or(ServiceError::Generic(
                "inbound transfer spark_id missing".to_string(),
            ))?;
        let identity_public_key = self
            .spark_signer
            .get_identity_public_key()
            .await?
            .serialize()
            .to_vec();
        let transfers = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                participant: Some(Participant::ReceiverIdentityPublicKey(identity_public_key)),
                transfer_ids: vec![inbound_transfer_id],
                network: self.network.to_proto_network() as i32,
                ..Default::default()
            })
            .await?;

        let inbound_transfer = transfers
            .transfers
            .into_iter()
            .next()
            .ok_or(ServiceError::Generic("transfer not found".to_string()))?;
        let inbound_transfer = Transfer::try_from(inbound_transfer)?;

        self.transfer_service
            .claim_transfer(&inbound_transfer, None)
            .await
    }
}

#[macros::async_trait]
impl LeafSwapper for Swap {
    async fn swap_leaves(
        &self,
        leaves: &[LeafKeyTweak],
        target_amounts: Option<Vec<u64>>,
    ) -> Result<SwapOutcome, ServiceError> {
        let prepare_transfer = self.prepare_swap(leaves, target_amounts.clone())?;
        let transfer_id = prepare_transfer.transfer_id.clone();
        let prepared = self.spark_signer.prepare_transfer(prepare_transfer).await?;
        self.submit_swap(transfer_id, leaves, target_amounts, prepared)
            .await
    }
}

#[cfg(test)]
mod tests {
    use macros::test_all;

    use super::*;
    use crate::tree::tests::create_test_tree_node;

    fn leaves(values: &[u64]) -> Vec<TreeNode> {
        values
            .iter()
            .enumerate()
            .map(|(i, value)| create_test_tree_node(&format!("leaf-{i}"), *value))
            .collect()
    }

    fn not_conserved(outcome: SwapOutcome) -> NotConserved {
        match outcome {
            SwapOutcome::NotConserved(not_conserved) => not_conserved,
            other => panic!("expected a swap that is not conserved, got {other:?}"),
        }
    }

    /// The provider splits a target amount into powers of two, so only the
    /// value is held against the swap.
    #[test_all]
    fn a_swap_returning_the_value_owed_is_swapped() {
        let received = leaves(&[2_048, 512, 256, 128, 32, 16, 8]);

        let swapped = SwappedLeaves::check(3_000, received.clone()).unwrap();

        assert_eq!(swapped.into_leaves(), received);
    }

    #[test_all]
    fn a_swap_one_sat_short_is_not_conserved() {
        let received = leaves(&[2_048, 951]);

        let not_conserved = not_conserved(SwapOutcome::checked(3_000, received.clone()));

        assert_eq!(
            not_conserved.claimed, received,
            "the leaves stay the wallet's"
        );
        assert!(matches!(
            not_conserved.to_error(),
            ServiceError::SwapNotConserved {
                owed_sats: 3_000,
                received_sats: 2_999
            }
        ));
    }

    #[test_all]
    fn a_swap_returning_more_or_nothing_is_not_conserved() {
        let more = not_conserved(SwapOutcome::checked(3_000, leaves(&[2_048, 953])));
        assert_eq!(more.received_sats, 3_001);

        let nothing = not_conserved(SwapOutcome::checked(3_000, Vec::new()));
        assert_eq!(nothing.received_sats, 0);
    }

    #[test_all]
    fn leaf_values_that_overflow_are_not_conserved() {
        let overflow = not_conserved(SwapOutcome::checked(1, leaves(&[u64::MAX, 2])));
        assert_eq!(overflow.received_sats, u64::MAX);
    }
}
