use bitcoin::hashes::Hash as _;

use crate::{
    Network,
    operator::rpc::spark_token::{RevokeTokenAllowancePayload, TokenAllowancePayload},
    services::ServiceError,
    utils::tagged_hasher::TaggedHasher,
};

const CREATE_TAG: [&str; 4] = ["spark", "token", "create_token_allowance", "v1"];
const REVOKE_TAG: [&str; 4] = ["spark", "token", "revoke_token_allowance", "v1"];
const DELEGATED_SPEND_TAG: [&str; 4] = ["spark", "token", "delegated_spend", "v1"];

fn require_len(name: &str, value: &[u8], expected: usize) -> Result<(), ServiceError> {
    if value.len() == expected {
        return Ok(());
    }
    Err(ServiceError::InvalidInput(format!(
        "{name} must be {expected} bytes, got {}",
        value.len()
    )))
}

pub(crate) fn hash_create_statement(
    payload: &TokenAllowancePayload,
) -> Result<[u8; 32], ServiceError> {
    require_len("allowance_id", &payload.allowance_id, 16)?;
    require_len("owner_public_key", &payload.owner_public_key, 33)?;
    require_len("spender_public_key", &payload.spender_public_key, 33)?;
    require_len("token_identifier", &payload.token_identifier, 32)?;
    require_len("per_transaction_cap", &payload.per_transaction_cap, 16)?;
    require_len("total_limit", &payload.total_limit, 16)?;
    for key in &payload.recipient_allowlist {
        require_len("recipient_allowlist entry", key, 33)?;
    }
    let network = Network::from_proto_network(payload.network)
        .map_err(|e| ServiceError::InvalidInput(format!("invalid network: {e}")))?;
    let mut allowlist = payload.recipient_allowlist.clone();
    allowlist.sort();
    let expiry = payload
        .expiry_time
        .as_ref()
        .map_or(0, |t| u64::try_from(t.seconds).unwrap_or(0));

    let mut hasher = TaggedHasher::new(&CREATE_TAG)
        .add_u64(u64::from(payload.version))
        .add_string(&network.to_string())
        .add_bytes(&payload.allowance_id)
        .add_bytes(&payload.owner_public_key)
        .add_bytes(&payload.spender_public_key)
        .add_bytes(&payload.token_identifier)
        .add_bytes(&payload.per_transaction_cap)
        .add_u64(u64::from(payload.per_transaction_unlimited))
        .add_bytes(&payload.total_limit)
        .add_u64(u64::from(payload.total_unlimited))
        .add_u64(allowlist.len() as u64);
    for key in &allowlist {
        hasher = hasher.add_bytes(key);
    }
    Ok(hasher
        .add_u64(expiry)
        .add_u64(payload.owner_provided_timestamp)
        .hash()
        .to_byte_array())
}

pub(crate) fn hash_revoke_statement(
    payload: &RevokeTokenAllowancePayload,
) -> Result<[u8; 32], ServiceError> {
    require_len("allowance_id", &payload.allowance_id, 16)?;
    require_len("owner_public_key", &payload.owner_public_key, 33)?;
    Ok(TaggedHasher::new(&REVOKE_TAG)
        .add_u64(u64::from(payload.version))
        .add_bytes(&payload.allowance_id)
        .add_bytes(&payload.owner_public_key)
        .add_u64(payload.owner_provided_timestamp)
        .hash()
        .to_byte_array())
}

pub(crate) fn hash_delegated_spend(
    partial_hash: &[u8],
    allowance_id: &[u8],
) -> Result<[u8; 32], ServiceError> {
    require_len("partial_hash", partial_hash, 32)?;
    require_len("allowance_id", allowance_id, 16)?;
    Ok(TaggedHasher::new(&DELEGATED_SPEND_TAG)
        .add_bytes(partial_hash)
        .add_bytes(allowance_id)
        .hash()
        .to_byte_array())
}

#[cfg(test)]
mod tests;
