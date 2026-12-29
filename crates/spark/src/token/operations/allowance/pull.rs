use std::collections::HashSet;

use bitcoin::secp256k1::{PublicKey, schnorr};
use platform_utils::time::SystemTime;
use prost::Message as _;
use tonic::{Code, Status};
use tonic_types::StatusExt;
use tracing::warn;
use uuid::Uuid;

use crate::{
    Network,
    address::SparkAddress,
    operator::rpc::{
        QueryAllTokenOutputsRequest,
        multisig::KeyedSignature,
        spark_token::{
            AllowanceSignature, BroadcastTransactionRequest, BroadcastTransactionResponse,
            CommitStatus, OutputWithPreviousTransactionData, PartialTokenTransaction,
            QueryTokenAllowancesRequest, SignatureWithIndex, TokenAllowanceInfo,
            TokenAllowanceStatus as ProtoAllowanceStatus, TokenOutputStatus,
            partial_token_transaction::TokenInputs, signature_with_index::AuthoritySignatures,
        },
    },
    services::{ServiceError, TokenTransaction, TokenTransactionStatus},
    signer::TokenTransactionKind,
    token::{
        MAX_TOKEN_TX_OUTPUTS, PreparedTokenPull, PullReceiver, ReservationTarget, TokenAllowance,
        TokenAllowanceFailure, TokenAllowanceStatus, TokenOutput, TokenOutputServiceError,
        TokenOutputWithPrevOut, TokensConfig, bech32m_decode_token_id,
        operations::transactions::unix_micros, select_token_outputs_from,
    },
};

use super::{
    error::{classify_allowance_error, operator_status},
    model::PULL_VALIDITY_SECONDS,
    service::{TokenAllowanceService, now_millis},
};

const MAX_PULL_RECEIVERS: usize = MAX_TOKEN_TX_OUTPUTS - 1;

impl TokenAllowanceService {
    pub async fn prepare_token_pull(
        &self,
        payer: PublicKey,
        token_identifier: &str,
        receivers: Vec<PullReceiver>,
    ) -> Result<PreparedTokenPull, ServiceError> {
        let spender = self.spark_signer.get_identity_public_key().await?;
        if payer == spender {
            return Err(ServiceError::InvalidInput(
                "the payer must differ from this wallet".to_string(),
            ));
        }
        let total = validate_pull_receivers(&receivers, payer)?;
        let raw_token_id = bech32m_decode_token_id(token_identifier, Some(self.network))?;
        let info = self
            .find_pull_allowance(payer, spender, &raw_token_id)
            .await?;
        let now_secs = now_millis()? / 1000;
        let allowance = TokenAllowance::from_info(&info, self.network, now_secs)?;
        check_pull_against_allowance(&allowance, &receivers, now_secs)?;
        let (free, pending) = self.fetch_payer_outputs(payer, &raw_token_id).await?;
        let selected = select_token_outputs_from(
            token_identifier,
            pull_candidates(free, pending, total),
            ReservationTarget::MinTotalValue(total),
            None,
        )
        .map_err(|e| match e {
            TokenOutputServiceError::InsufficientFunds { .. } => {
                TokenAllowanceFailure::PayerInsufficientFunds
                    .into_error("the payer's balance can't cover the pull")
            }
            other => other.into(),
        })?;
        build_pull(PullBuildParams {
            allowance_id: allowance.id,
            allowance_expiry_time: allowance.expiry_time,
            payer,
            token_identifier,
            receivers,
            selected,
            network: self.network,
            operator_identity_public_keys: self
                .operator_pool
                .get_all_operators()
                .map(|o| o.identity_public_key.serialize().to_vec())
                .collect(),
            tokens_config: &self.tokens_config,
            now: SystemTime::now(),
        })
    }

    pub async fn sign_and_broadcast_token_pull(
        &self,
        prepared: &PreparedTokenPull,
    ) -> Result<TokenTransaction, ServiceError> {
        let signature = self
            .sign(
                TokenTransactionKind::AllowanceSpend,
                prepared.spend_digest()?,
            )
            .await?;
        self.broadcast_token_pull(prepared, &signature).await
    }

    pub async fn broadcast_token_pull(
        &self,
        prepared: &PreparedTokenPull,
        signature: &schnorr::Signature,
    ) -> Result<TokenTransaction, ServiceError> {
        let spender = self.spark_signer.get_identity_public_key().await?;
        let request = build_pull_broadcast_request(prepared, spender, signature)?;
        let window_passed = now_millis()? / 1000 >= prepared.window_end();
        let response = self
            .operator_pool
            .get_coordinator()
            .client
            .broadcast_transaction(request)
            .await
            .map_err(|e| classify_pull_error(e.into(), window_passed))?;
        if response.commit_status() != CommitStatus::CommitFinalized {
            warn!(
                "Pull {} broadcast returned {:?}; committed operators: {:?}, \
                 uncommitted operators: {:?}",
                hex::encode(&prepared.partial_token_transaction_hash),
                response.commit_status(),
                response
                    .commit_progress
                    .as_ref()
                    .map(|p| &p.committed_operator_public_keys),
                response
                    .commit_progress
                    .as_ref()
                    .map(|p| &p.uncommitted_operator_public_keys),
            );
        }
        pull_transaction(response, prepared.created_timestamp, self.network)
    }

    async fn find_pull_allowance(
        &self,
        payer: PublicKey,
        spender: PublicKey,
        raw_token_id: &[u8],
    ) -> Result<TokenAllowanceInfo, ServiceError> {
        let active = self.query_pair(payer, spender, raw_token_id, false).await?;
        let records = if active.is_empty() {
            self.query_pair(payer, spender, raw_token_id, true).await?
        } else {
            active
        };
        choose_pull_allowance(records)
    }

    async fn fetch_payer_outputs(
        &self,
        payer: PublicKey,
        raw_token_id: &[u8],
    ) -> Result<(Vec<TokenOutputWithPrevOut>, Vec<TokenOutputWithPrevOut>), ServiceError> {
        let outputs = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_token_outputs(QueryAllTokenOutputsRequest {
                owner_public_keys: vec![payer.serialize().to_vec()],
                token_identifiers: vec![raw_token_id.to_vec()],
                network: self.network.to_proto_network() as i32,
                ..Default::default()
            })
            .await?;
        let (pending, free): (Vec<_>, Vec<_>) = outputs.into_iter().partition(is_pending_outbound);
        let network = self.network;
        let convert = |outputs: Vec<OutputWithPreviousTransactionData>| {
            outputs
                .into_iter()
                .map(|o| (o, network).try_into())
                .collect::<Result<Vec<TokenOutputWithPrevOut>, ServiceError>>()
        };
        Ok((convert(free)?, convert(pending)?))
    }

    pub(super) async fn query_pair(
        &self,
        owner: PublicKey,
        spender: PublicKey,
        raw_token_id: &[u8],
        include_inactive: bool,
    ) -> Result<Vec<TokenAllowanceInfo>, ServiceError> {
        self.query(
            QueryTokenAllowancesRequest {
                owner_public_key: Some(owner.serialize().to_vec()),
                spender_public_key: Some(spender.serialize().to_vec()),
                token_identifier: Some(raw_token_id.to_vec()),
                include_inactive,
                ..Default::default()
            },
            usize::MAX,
        )
        .await
    }
}

fn choose_pull_allowance(
    records: Vec<TokenAllowanceInfo>,
) -> Result<TokenAllowanceInfo, ServiceError> {
    let latest_active_first = records.into_iter().max_by_key(|info| {
        (
            info.status() == ProtoAllowanceStatus::Active,
            info.allowance_payload
                .as_ref()
                .map_or(0, |p| p.owner_provided_timestamp),
        )
    });
    let Some(info) = latest_active_first else {
        return Err(TokenAllowanceFailure::NotFound
            .into_error("no token allowance from this payer for this token"));
    };
    match info.status() {
        ProtoAllowanceStatus::Active | ProtoAllowanceStatus::Exhausted => Ok(info),
        ProtoAllowanceStatus::Revoked => {
            Err(TokenAllowanceFailure::Revoked.into_error("the token allowance was revoked"))
        }
        ProtoAllowanceStatus::Expired => {
            Err(TokenAllowanceFailure::Expired.into_error("the token allowance has expired"))
        }
        ProtoAllowanceStatus::Unspecified => Err(TokenAllowanceFailure::NotFound
            .into_error("no token allowance from this payer for this token")),
    }
}

fn is_pending_outbound(output: &OutputWithPreviousTransactionData) -> bool {
    output.output.as_ref().and_then(|o| o.status) == Some(TokenOutputStatus::PendingOutbound as i32)
}

fn pull_transaction(
    response: BroadcastTransactionResponse,
    created_timestamp: SystemTime,
    network: Network,
) -> Result<TokenTransaction, ServiceError> {
    let status = match response.commit_status() {
        CommitStatus::CommitFinalized => TokenTransactionStatus::Finalized,
        CommitStatus::CommitProcessing | CommitStatus::CommitUnspecified => {
            TokenTransactionStatus::Unknown
        }
    };
    let final_tx = response.final_token_transaction.ok_or_else(|| {
        ServiceError::Generic("broadcast response missing final_token_transaction".to_string())
    })?;
    let hash = hex::encode(
        spark_primitives::hash_final_token_transaction(final_tx.encode_to_vec())
            .map_err(|e| ServiceError::Generic(e.to_string()))?,
    );
    let inputs = final_tx
        .token_inputs
        .ok_or_else(|| ServiceError::Generic("final pull transaction missing inputs".to_string()))?
        .try_into()?;
    let outputs = final_tx
        .final_token_outputs
        .into_iter()
        .map(|output| (output, network).try_into())
        .collect::<Result<Vec<TokenOutput>, ServiceError>>()?;
    Ok(TokenTransaction {
        hash,
        inputs,
        outputs,
        status,
        created_timestamp,
        fulfilled_invoices: Vec::new(),
    })
}

const TRANSACTION_PREEMPTED: &str = "TRANSACTION_PREEMPTED";
const OUT_OF_RANGE: &str = "OUT_OF_RANGE";

fn pull_never_accepted(status: &Status, window_passed: bool) -> bool {
    let reason = status.get_details_error_info().map(|info| info.reason);
    match (status.code(), reason.as_deref()) {
        (Code::Aborted, Some(TRANSACTION_PREEMPTED)) => true,
        (Code::InvalidArgument, Some(OUT_OF_RANGE)) => window_passed,
        _ => false,
    }
}

fn classify_pull_error(error: ServiceError, window_passed: bool) -> ServiceError {
    let stale = operator_status(&error)
        .filter(|status| pull_never_accepted(status, window_passed))
        .map(|status| status.message().to_string());
    match stale {
        Some(message) => TokenAllowanceFailure::PreparedPullStale.into_error(message),
        None => classify_allowance_error(error),
    }
}

pub(crate) struct PullBuildParams<'a> {
    pub allowance_id: String,
    pub allowance_expiry_time: u64,
    pub payer: PublicKey,
    pub token_identifier: &'a str,
    pub receivers: Vec<PullReceiver>,
    pub selected: Vec<TokenOutputWithPrevOut>,
    pub network: Network,
    pub operator_identity_public_keys: Vec<Vec<u8>>,
    pub tokens_config: &'a TokensConfig,
    pub now: SystemTime,
}

pub(crate) fn validate_pull_receivers(
    receivers: &[PullReceiver],
    payer: PublicKey,
) -> Result<u128, ServiceError> {
    if receivers.is_empty() {
        return Err(ServiceError::InvalidInput(
            "a pull needs at least one receiver".to_string(),
        ));
    }
    if receivers.len() > MAX_PULL_RECEIVERS {
        return Err(ServiceError::InvalidInput(format!(
            "a pull is limited to {MAX_PULL_RECEIVERS} receivers"
        )));
    }
    let mut seen = HashSet::new();
    let mut total: u128 = 0;
    for receiver in receivers {
        if receiver.amount == 0 {
            return Err(ServiceError::InvalidInput(
                "receiver amounts must be positive".to_string(),
            ));
        }
        if receiver.receiver_public_key == payer {
            return Err(ServiceError::InvalidInput(
                "the payer can't be a receiver".to_string(),
            ));
        }
        if !seen.insert(receiver.receiver_public_key) {
            return Err(ServiceError::InvalidInput(
                "receivers must be distinct".to_string(),
            ));
        }
        total = total
            .checked_add(receiver.amount)
            .ok_or_else(|| ServiceError::InvalidInput("pull total overflows".to_string()))?;
    }
    Ok(total)
}

pub(crate) fn check_pull_against_allowance(
    allowance: &TokenAllowance,
    receivers: &[PullReceiver],
    now_secs: u64,
) -> Result<(), ServiceError> {
    match allowance.status {
        TokenAllowanceStatus::Revoked => {
            return Err(
                TokenAllowanceFailure::Revoked.into_error("the token allowance was revoked")
            );
        }
        TokenAllowanceStatus::Expired => {
            return Err(
                TokenAllowanceFailure::Expired.into_error("the token allowance has expired")
            );
        }
        TokenAllowanceStatus::Active | TokenAllowanceStatus::Exhausted => {}
    }
    if allowance.expiry_time <= now_secs {
        return Err(TokenAllowanceFailure::Expired.into_error("the token allowance has expired"));
    }
    let total: u128 = receivers.iter().map(|r| r.amount).sum();
    if let Some(cap) = allowance.max_per_payment
        && total > cap
    {
        return Err(TokenAllowanceFailure::OverPerPaymentLimit
            .into_error("the amount exceeds the per-payment limit"));
    }
    if !allowance.allowed_recipients.is_empty()
        && receivers.iter().any(|r| {
            !allowance
                .allowed_recipients
                .contains(&r.receiver_public_key)
        })
    {
        return Err(TokenAllowanceFailure::RecipientNotAllowed
            .into_error("a receiver is not on the allowance's recipient list"));
    }
    Ok(())
}

pub(crate) fn pull_candidates(
    free: Vec<TokenOutputWithPrevOut>,
    pending: Vec<TokenOutputWithPrevOut>,
    total: u128,
) -> Vec<TokenOutputWithPrevOut> {
    let free_total = free
        .iter()
        .fold(0u128, |sum, o| sum.saturating_add(o.output.token_amount));
    if free_total >= total {
        free
    } else {
        free.into_iter().chain(pending).collect()
    }
}

pub(crate) fn build_pull(params: PullBuildParams<'_>) -> Result<PreparedTokenPull, ServiceError> {
    let PullBuildParams {
        allowance_id,
        allowance_expiry_time,
        payer,
        token_identifier,
        receivers,
        mut selected,
        network,
        operator_identity_public_keys,
        tokens_config,
        now,
    } = params;
    if selected.len() > tokens_config.max_tx_inputs {
        return Err(ServiceError::NeededTooManyOutputs);
    }
    selected.sort_by_key(|o| o.prev_tx_vout);
    let raw_token_id = bech32m_decode_token_id(token_identifier, Some(network))?;
    let selected_outputs = selected
        .iter()
        .map(|o| {
            Ok(spark_primitives::SelectedTokenOutput {
                previous_transaction_hash: hex::decode(&o.prev_tx_hash)
                    .map_err(|_| ServiceError::Generic("invalid prev tx hash".to_string()))?,
                previous_transaction_vout: o.prev_tx_vout,
                owner_public_key: o.output.owner_public_key.serialize().to_vec(),
                token_identifier: raw_token_id.clone(),
                token_amount: o.output.token_amount.to_be_bytes().to_vec(),
            })
        })
        .collect::<Result<Vec<_>, ServiceError>>()?;
    let receiver_outputs = receivers
        .iter()
        .map(|r| {
            Ok(spark_primitives::ReceiverTokenOutput {
                receiver_spark_address: SparkAddress::new(r.receiver_public_key, network, None)
                    .to_address_string()
                    .map_err(|e| ServiceError::Generic(e.to_string()))?,
                token_identifier: Some(raw_token_id.clone()),
                token_amount: Some(r.amount.to_be_bytes().to_vec()),
            })
        })
        .collect::<Result<Vec<_>, ServiceError>>()?;
    let proto_network = u32::try_from(network.to_proto_network() as i32)
        .map_err(|_| ServiceError::Generic("network proto value is negative".to_string()))?;
    let built = spark_primitives::construct_partial_transfer_transaction(
        spark_primitives::TransferBuildRequest {
            identity_public_key: payer.serialize().to_vec(),
            selected_outputs,
            receiver_outputs,
            operator_identity_public_keys,
            network: proto_network,
            validity_duration_seconds: PULL_VALIDITY_SECONDS,
            client_created_timestamp_unix_micros: unix_micros(now)?,
            withdraw_bond_sats: tokens_config.expected_withdraw_bond_sats,
            withdraw_relative_block_locktime: tokens_config
                .expected_withdraw_relative_block_locktime,
            execute_before_unix_micros: None,
        },
    )
    .map_err(|e| ServiceError::Generic(e.to_string()))?;
    Ok(PreparedTokenPull {
        allowance_id,
        payer_public_key: payer,
        token_identifier: token_identifier.to_string(),
        receivers,
        partial_token_transaction_bytes: built.partial_token_transaction_bytes,
        partial_token_transaction_hash: built.partial_token_transaction_hash,
        created_timestamp: now,
        allowance_expiry_time,
    })
}

pub(crate) fn build_pull_broadcast_request(
    prepared: &PreparedTokenPull,
    spender: PublicKey,
    signature: &schnorr::Signature,
) -> Result<BroadcastTransactionRequest, ServiceError> {
    let partial =
        PartialTokenTransaction::decode(prepared.partial_token_transaction_bytes.as_slice())
            .map_err(|e| ServiceError::Generic(format!("invalid pull transaction: {e}")))?;
    let input_count = match &partial.token_inputs {
        Some(TokenInputs::TransferInput(transfer)) => transfer.outputs_to_spend.len(),
        _ => {
            return Err(ServiceError::Generic(
                "a pull transaction must spend transfer inputs".to_string(),
            ));
        }
    };
    let allowance_id = Uuid::parse_str(&prepared.allowance_id)
        .map_err(|e| ServiceError::InvalidInput(format!("invalid allowance id: {e}")))?
        .as_bytes()
        .to_vec();
    let spender_bytes = spender.serialize().to_vec();
    let signature_bytes = signature.serialize().to_vec();
    let signatures = (0..input_count)
        .map(|index| {
            Ok(SignatureWithIndex {
                signature: None,
                input_index: u32::try_from(index)
                    .map_err(|_| ServiceError::Generic("too many inputs".to_string()))?,
                authority_signatures: Some(AuthoritySignatures::AllowanceSignature(
                    AllowanceSignature {
                        allowance_id: allowance_id.clone(),
                        spender_signature: Some(KeyedSignature {
                            public_key: spender_bytes.clone(),
                            signature: signature_bytes.clone(),
                        }),
                    },
                )),
            })
        })
        .collect::<Result<Vec<_>, ServiceError>>()?;
    Ok(BroadcastTransactionRequest {
        identity_public_key: spender_bytes,
        partial_token_transaction: Some(partial),
        token_transaction_owner_signatures: signatures,
    })
}

#[cfg(test)]
mod tests;
