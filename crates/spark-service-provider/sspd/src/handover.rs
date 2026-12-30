use bitcoin::secp256k1::PublicKey;
use spark::operator::rpc::OperatorRpcError;
use spark::operator::rpc::spark::{TransferFilter, transfer_filter::Participant};
use spark::operator::{Operator, OperatorPool};
use spark::services::{ServiceError, Transfer, TransferId, TransferStatus};

#[derive(Debug)]
pub enum HandoverOutcome {
    /// The coordinator holds a copy, which it only persists together with its
    /// decision to commit the call.
    Committed,
    /// An operator returned its copy before any expiry. The SSP never cancels a
    /// transfer, so the call was rolled back. `settled` once every copy is
    /// returned, which unlocks the leaves on every operator.
    RolledBack { settled: bool },
    /// `held` when an operator has a copy. Without one, making the call again
    /// under the same transfer id cannot hand the leaves over twice: an operator
    /// accepts a transfer id once.
    Undetermined { held: bool },
}

pub async fn observe_handover(
    operator_pool: &OperatorPool,
    sender: &PublicKey,
    network: spark::Network,
    transfer_id: &TransferId,
) -> Result<HandoverOutcome, ServiceError> {
    let coordinator = operator_pool.get_coordinator();
    if query_copy(coordinator, sender, network, transfer_id)
        .await?
        .is_some()
    {
        return Ok(HandoverOutcome::Committed);
    }
    let mut copies = Vec::new();
    for operator in operator_pool.get_non_coordinator_operators() {
        copies.extend(query_copy(operator, sender, network, transfer_id).await?);
    }
    Ok(outcome_of_copies(&copies))
}

/// The outcome the participants' copies show when the coordinator has none.
fn outcome_of_copies(copies: &[Transfer]) -> HandoverOutcome {
    if copies.iter().any(returned_by_rollback) {
        return HandoverOutcome::RolledBack {
            settled: copies
                .iter()
                .all(|copy| copy.status == TransferStatus::Returned),
        };
    }
    HandoverOutcome::Undetermined {
        held: !copies.is_empty(),
    }
}

/// Whether `copy` was returned other than for its expiry: an operator returns an
/// expired transfer only after its expiry, setting the transfer's update time.
/// A transfer without an expiry is reported as expiring at the Unix epoch.
fn returned_by_rollback(copy: &Transfer) -> bool {
    copy.status == TransferStatus::Returned
        && match copy.expiry_time {
            None | Some(0) => true,
            Some(expiry) => copy.updated_time.is_some_and(|updated| updated < expiry),
        }
}

/// Whether the operators turned a call down on its merits, rather than failing to
/// answer it.
pub fn is_refusal(error: &OperatorRpcError) -> bool {
    matches!(
        error,
        OperatorRpcError::Connection(status)
            if matches!(
                status.code(),
                tonic::Code::InvalidArgument | tonic::Code::FailedPrecondition
            )
    )
}

async fn query_copy(
    operator: &Operator,
    sender: &PublicKey,
    network: spark::Network,
    transfer_id: &TransferId,
) -> Result<Option<Transfer>, ServiceError> {
    let response = operator
        .client
        .query_all_transfers(TransferFilter {
            transfer_ids: vec![transfer_id.to_string()],
            participant: Some(Participant::SenderIdentityPublicKey(
                sender.serialize().to_vec(),
            )),
            network: network.to_proto_network() as i32,
            ..Default::default()
        })
        .await?;
    response
        .transfers
        .into_iter()
        .next()
        .map(Transfer::try_from)
        .transpose()
}

#[cfg(test)]
mod tests;
