use bitcoin::secp256k1::PublicKey;
use platform_utils::time::UNIX_EPOCH;
use prost_types::Timestamp;
use uuid::Uuid;

use crate::{
    Network,
    operator::rpc::spark_token::{
        RevokeTokenAllowancePayload, TokenAllowanceInfo, TokenAllowancePayload,
        TokenAllowanceStatus as ProtoStatus,
    },
    services::ServiceError,
    token::{
        NewTokenAllowance, PreparedTokenPull, TokenAllowance, TokenAllowanceStatus,
        bech32m_decode_token_id, bech32m_encode_token_id,
    },
    utils::byte_padding::BytePadding,
};

use super::hash::hash_delegated_spend;

const STATEMENT_VERSION: u32 = 1;
const MAX_ALLOWED_RECIPIENTS: usize = 256;
const MAX_EXPIRY_SECONDS: u64 = 100_000_000_000;
pub(super) const PULL_VALIDITY_SECONDS: u64 = 300;

fn invalid(message: &str) -> ServiceError {
    ServiceError::InvalidInput(message.to_string())
}

fn encode_limit(limit: Option<u128>) -> (Vec<u8>, bool) {
    match limit {
        Some(value) => (value.to_be_bytes().to_vec(), false),
        None => (vec![0; 16], true),
    }
}

fn decode_limit(bytes: &[u8], unlimited: bool) -> Result<Option<u128>, ServiceError> {
    if unlimited {
        return Ok(None);
    }
    let array: [u8; 16] = bytes
        .try_into()
        .map_err(|_| ServiceError::Generic("allowance limit must be 16 bytes".to_string()))?;
    Ok(Some(u128::from_be_bytes(array)))
}

fn parse_key(bytes: &[u8]) -> Result<PublicKey, ServiceError> {
    PublicKey::from_slice(bytes).map_err(|_| ServiceError::InvalidPublicKey)
}

impl NewTokenAllowance {
    pub(crate) fn to_payload(
        &self,
        allowance_id: Uuid,
        owner: PublicKey,
        network: Network,
        now_ms: u64,
    ) -> Result<TokenAllowancePayload, ServiceError> {
        if self.spender_public_key == owner {
            return Err(invalid("the spender must differ from the owner"));
        }
        if self.max_per_payment == Some(0) || self.max_total == Some(0) {
            return Err(invalid("allowance limits must be positive"));
        }
        if let (Some(per_payment), Some(total)) = (self.max_per_payment, self.max_total)
            && per_payment > total
        {
            return Err(invalid("max_per_payment must not exceed max_total"));
        }
        if self.expiry_time >= MAX_EXPIRY_SECONDS {
            return Err(invalid("expiry_time must be in Unix seconds"));
        }
        if self.expiry_time <= now_ms / 1000 {
            return Err(invalid("expiry_time must be in the future"));
        }
        if self.allowed_recipients.len() > MAX_ALLOWED_RECIPIENTS {
            return Err(invalid("at most 256 allowed recipients"));
        }
        if self.allowed_recipients.contains(&owner) {
            return Err(invalid("allowed recipients must not include the owner"));
        }
        let token_identifier = bech32m_decode_token_id(&self.token_identifier, Some(network))?;
        let (per_transaction_cap, per_transaction_unlimited) = encode_limit(self.max_per_payment);
        let (total_limit, total_unlimited) = encode_limit(self.max_total);
        let expiry_seconds =
            i64::try_from(self.expiry_time).map_err(|_| invalid("expiry_time is too large"))?;
        Ok(TokenAllowancePayload {
            version: STATEMENT_VERSION,
            allowance_id: allowance_id.as_bytes().to_vec(),
            owner_public_key: owner.serialize().to_vec(),
            spender_public_key: self.spender_public_key.serialize().to_vec(),
            token_identifier,
            per_transaction_cap,
            total_limit,
            recipient_allowlist: self
                .allowed_recipients
                .iter()
                .map(|k| k.serialize().to_vec())
                .collect(),
            expiry_time: Some(Timestamp {
                seconds: expiry_seconds,
                nanos: 0,
            }),
            network: network.to_proto_network() as i32,
            owner_provided_timestamp: now_ms,
            per_transaction_unlimited,
            total_unlimited,
        })
    }
}

pub(crate) fn revoke_payload(
    allowance_id: Uuid,
    owner: PublicKey,
    now_ms: u64,
) -> RevokeTokenAllowancePayload {
    RevokeTokenAllowancePayload {
        version: STATEMENT_VERSION,
        allowance_id: allowance_id.as_bytes().to_vec(),
        owner_public_key: owner.serialize().to_vec(),
        owner_provided_timestamp: now_ms,
    }
}

impl TokenAllowance {
    pub(crate) fn from_info(
        info: &TokenAllowanceInfo,
        network: Network,
        now_secs: u64,
    ) -> Result<Self, ServiceError> {
        let payload = info
            .allowance_payload
            .as_ref()
            .ok_or_else(|| ServiceError::Generic("allowance record has no payload".to_string()))?;
        let expiry_time = payload
            .expiry_time
            .as_ref()
            .map_or(0, |t| u64::try_from(t.seconds).unwrap_or(0));
        let status = match info.status() {
            ProtoStatus::Active | ProtoStatus::Exhausted if expiry_time <= now_secs => {
                TokenAllowanceStatus::Expired
            }
            ProtoStatus::Active => TokenAllowanceStatus::Active,
            ProtoStatus::Exhausted => TokenAllowanceStatus::Exhausted,
            ProtoStatus::Expired => TokenAllowanceStatus::Expired,
            ProtoStatus::Revoked => TokenAllowanceStatus::Revoked,
            ProtoStatus::Unspecified => {
                return Err(ServiceError::Generic(
                    "allowance record has no status".to_string(),
                ));
            }
        };
        let id = Uuid::from_slice(&payload.allowance_id)
            .map_err(|e| ServiceError::Generic(format!("invalid allowance id: {e}")))?;
        let spent_amount = u128::from_unpadded_be_bytes(&info.spent_amount)
            .map_err(|e| ServiceError::Generic(format!("invalid spent amount: {e}")))?;
        Ok(Self {
            id: id.to_string(),
            owner_public_key: parse_key(&payload.owner_public_key)?,
            spender_public_key: parse_key(&payload.spender_public_key)?,
            token_identifier: bech32m_encode_token_id(&payload.token_identifier, network)?,
            max_per_payment: decode_limit(
                &payload.per_transaction_cap,
                payload.per_transaction_unlimited,
            )?,
            max_total: decode_limit(&payload.total_limit, payload.total_unlimited)?,
            spent_amount,
            allowed_recipients: payload
                .recipient_allowlist
                .iter()
                .map(|k| parse_key(k))
                .collect::<Result<_, _>>()?,
            expiry_time,
            created_at: payload.owner_provided_timestamp / 1000,
            revoked_at: (status == TokenAllowanceStatus::Revoked)
                .then_some(info.owner_provided_revoke_timestamp / 1000),
            status,
        })
    }
}

impl PreparedTokenPull {
    pub fn total(&self) -> u128 {
        self.receivers
            .iter()
            .fold(0, |total, r| total.saturating_add(r.amount))
    }

    pub fn expiry_time(&self) -> u64 {
        self.window_end().min(self.allowance_expiry_time)
    }

    pub(crate) fn window_end(&self) -> u64 {
        self.created_timestamp
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .saturating_add(PULL_VALIDITY_SECONDS)
    }

    pub fn spend_digest(&self) -> Result<[u8; 32], ServiceError> {
        let allowance_id = Uuid::parse_str(&self.allowance_id)
            .map_err(|e| ServiceError::InvalidInput(format!("invalid allowance id: {e}")))?;
        hash_delegated_spend(
            &self.partial_token_transaction_hash,
            allowance_id.as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests;
