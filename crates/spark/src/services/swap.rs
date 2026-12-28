use std::{str::FromStr, sync::Arc, time::Duration};

use bitcoin::consensus::serialize;
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use platform_utils::time::SystemTime;
use platform_utils::tokio;
use rand::rngs::OsRng;
use tracing::{debug, warn};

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
    services::{LeafKeyTweak, ServiceError, SigningResult, Transfer, TransferId, TransferService},
    signer::{
        AggregateFrostRequest, FrostAdaptor, PrepareTransferRequest, PreparedTransfer, SparkSigner,
    },
    ssp::{RequestSwapInput, ServiceProvider, ServiceProviderError, UserLeafInput},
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

pub struct Swap {
    network: Network,
    operator_pool: Arc<OperatorPool>,
    spark_signer: Arc<dyn SparkSigner>,
    ssp_client: Arc<ServiceProvider>,
    transfer_service: Arc<TransferService>,
}

// PROBE for issue 1548. Not for merging.
static PROBE_LAST_SWAP_TRANSFER_ID: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn probe_die_at(stage: &str) -> bool {
    std::env::var("PROBE_DIE_AT").is_ok_and(|v| v == stage)
}

async fn probe_die_if(stage: &str) {
    if probe_die_at(stage) {
        println!("PROBE swap stops for good at stage {stage}");
        std::future::pending::<()>().await;
    }
}

impl Swap {
    /// PROBE: the id of the last swap transfer this process made.
    pub fn probe_last_swap_transfer_id() -> Option<String> {
        PROBE_LAST_SWAP_TRANSFER_ID
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    async fn probe_operator_lookup(&self, label: &str, what: &str, transfer_id: &str) {
        let Ok(identity) = self.spark_signer.get_identity_public_key().await else {
            println!("PROBE {label} operators {what} {transfer_id}: no identity key");
            return;
        };
        let result = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                participant: Some(Participant::SenderOrReceiverIdentityPublicKey(
                    identity.serialize().to_vec(),
                )),
                transfer_ids: vec![transfer_id.to_string()],
                network: self.network.to_proto_network() as i32,
                ..Default::default()
            })
            .await;
        match result {
            Ok(response) if response.transfers.is_empty() => {
                println!("PROBE {label} operators {what} {transfer_id}: NOT FOUND");
            }
            Ok(response) => {
                for t in response.transfers {
                    let raw_status = t.status;
                    let raw_type = t.r#type;
                    let expiry = t.expiry_time.as_ref().map(|e| e.seconds);
                    let created = t.created_time.as_ref().map(|e| e.seconds);
                    let updated = t.updated_time.as_ref().map(|e| e.seconds);
                    let leaves = t.leaves.len();
                    let converted = Transfer::try_from(t)
                        .map(|c| format!("status={:?} type={:?}", c.status, c.transfer_type))
                        .unwrap_or_else(|e| format!("unconvertible: {e:?}"));
                    println!(
                        "PROBE {label} operators {what} {transfer_id}: {converted} raw_status={raw_status} raw_type={raw_type} leaves={leaves} created={created:?} updated={updated:?} expiry={expiry:?}"
                    );
                }
            }
            Err(e) => println!("PROBE {label} operators {what} {transfer_id}: ERROR {e:?}"),
        }
    }

    /// PROBE: prints what the operators and the provider say about a swap's primary
    /// transfer, and about its counter transfer when the provider names one.
    pub async fn probe_lookup(&self, label: &str, transfer_id: &str) {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        println!("PROBE {label} lookup at unix={now} for primary {transfer_id}");
        self.probe_operator_lookup(label, "primary", transfer_id)
            .await;
        match self
            .ssp_client
            .get_transfers(vec![transfer_id.to_string()])
            .await
        {
            Ok(transfers) if transfers.is_empty() => {
                println!("PROBE {label} provider lookup {transfer_id}: NOT FOUND");
            }
            Ok(transfers) => {
                for t in transfers {
                    let mut inbound = None;
                    let summary = match &t.user_request {
                        Some(crate::ssp::SspUserRequest::LeavesSwapRequest(r)) => {
                            inbound = r.inbound_transfer.as_ref().and_then(|i| i.spark_id.clone());
                            format!(
                                "LeavesSwapRequest id={} status={:?} inbound={:?} outbound={:?} expires={:?}",
                                r.id,
                                r.swap_status,
                                inbound,
                                r.outbound_transfer
                                    .as_ref()
                                    .and_then(|o| o.spark_id.clone()),
                                r.swap_expired_at
                            )
                        }
                        Some(other) => format!("other user request: {other:?}"),
                        None => "no user request".to_string(),
                    };
                    println!(
                        "PROBE {label} provider lookup {transfer_id}: spark_id={:?} {summary}",
                        t.spark_id
                    );
                    if let Some(inbound) = inbound {
                        self.probe_operator_lookup(label, "counter", &inbound).await;
                    }
                }
            }
            Err(e) => println!("PROBE {label} provider lookup {transfer_id}: ERROR {e:?}"),
        }
    }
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

    /// Swaps the specified leaves for new leaves with the target amounts. Returns claimed leaves that should be inserted into the tree.
    /// If no target amounts are provided, the leaves will be swapped for an optimized set of leaves.
    pub async fn swap_leaves(
        &self,
        leaves: &[LeafKeyTweak],
        maybe_target_amounts: Option<Vec<u64>>,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        let prepare_transfer = self.prepare_swap(leaves, maybe_target_amounts.clone())?;
        let transfer_id = prepare_transfer.transfer_id.clone();
        let prepared = self.spark_signer.prepare_transfer(prepare_transfer).await?;
        self.submit_swap(transfer_id, leaves, maybe_target_amounts, prepared)
            .await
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

        // PROBE: a version 4 id, as a web store reservation id would be.
        let transfer_id = if std::env::var("PROBE_V4_ID").is_ok_and(|v| v == "1") {
            let id = TransferId::from_str(&uuid::Uuid::new_v4().to_string())
                .map_err(|e| ServiceError::Generic(format!("probe id: {e:?}")))?;
            println!("PROBE swap uses a version 4 transfer id {id}");
            id
        } else {
            TransferId::generate()
        };
        let receiver_public_key = self.ssp_client.identity_public_key();

        Ok(self.transfer_service.build_transfer_approval_request(
            &transfer_id,
            leaves,
            &receiver_public_key,
        ))
    }

    #[expect(clippy::too_many_lines)]
    pub async fn submit_swap(
        &self,
        transfer_id: TransferId,
        leaves: &[LeafKeyTweak],
        maybe_target_amounts: Option<Vec<u64>>,
        prepared: PreparedTransfer,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        let leaf_sum: u64 = leaves.iter().map(|leaf| leaf.node.value).sum();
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

        // PROBE
        let probe_id = transfer_id.to_string();
        if let Ok(mut last) = PROBE_LAST_SWAP_TRANSFER_ID.lock() {
            *last = Some(probe_id.clone());
        }
        self.probe_lookup("before_initiate", &probe_id).await;
        probe_die_if("before_initiate").await;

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

        // PROBE
        self.probe_lookup("after_initiate", &probe_id).await;
        probe_die_if("after_initiate").await;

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

        // TODO: Validate the amounts in swap_response match the leaf sum, and the target amounts are met.
        let inbound_transfer_id = swap_response
            .inbound_transfer
            .and_then(|t| t.spark_id)
            .ok_or(ServiceError::Generic(
                "inbound transfer spark_id missing".to_string(),
            ))?;

        // PROBE
        println!(
            "PROBE after_ssp the provider's answer names counter transfer {inbound_transfer_id}"
        );
        self.probe_lookup("after_ssp", &probe_id).await;
        probe_die_if("after_ssp").await;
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

        let claimed_nodes = match self
            .transfer_service
            .claim_transfer(&inbound_transfer, None)
            .await
        {
            Ok(nodes) => nodes,
            Err(e) => {
                // The swap was already initiated — the SO has the original leaves.
                // Return empty so the caller finalizes the reservation (marks old
                // leaves as spent). The counter-swap output will be picked up by
                // claim_pending_transfers or refresh_leaves.
                warn!("Failed to claim counter-swap transfer, returning empty: {e:?}");
                vec![]
            }
        };

        // PROBE
        println!("PROBE after_claim claimed {} leaves", claimed_nodes.len());
        self.probe_lookup("after_claim", &probe_id).await;
        probe_die_if("after_claim").await;
        if std::env::var("PROBE_SETTLE_SECS").is_ok() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            self.probe_lookup("after_claim_5s", &probe_id).await;
        }

        Ok(claimed_nodes)
    }
}
