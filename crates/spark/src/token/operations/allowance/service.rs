use std::sync::Arc;

use bitcoin::secp256k1::schnorr;
use platform_utils::time::{SystemTime, UNIX_EPOCH};
use tonic::Code;
use uuid::Uuid;

use crate::{
    Network,
    operator::{
        OperatorPool,
        rpc::{
            OperatorRpcError,
            spark_token::{
                CreateTokenAllowanceRequest, QueryTokenAllowancesRequest,
                QueryTokenAllowancesResponse, RevokeTokenAllowanceRequest, TokenAllowanceInfo,
            },
        },
    },
    services::ServiceError,
    signer::{PrepareTokenTransactionRequest, SparkSigner, TokenTransactionKind},
    token::{
        NewTokenAllowance, TokenAllowance, TokenAllowanceQuery, TokenAllowanceRole, TokensConfig,
        bech32m_decode_token_id,
    },
};

use super::{
    error::{classify_allowance_error, classify_revoke_error},
    hash::{hash_create_statement, hash_revoke_statement},
    model::revoke_payload,
    verify::{verify_allowance_record, verify_created_record, verify_queried_record},
};

const CREATE_ATTEMPTS: usize = 3;
const QUERY_PAGE_LIMIT: u8 = 100;
const MAX_QUERY_PAGES: usize = 20;

pub struct TokenAllowanceService {
    pub(super) spark_signer: Arc<dyn SparkSigner>,
    pub(super) operator_pool: Arc<OperatorPool>,
    pub(super) network: Network,
    pub(super) tokens_config: TokensConfig,
}

pub(crate) fn now_millis() -> Result<u64, ServiceError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ServiceError::Generic("system time is before UNIX_EPOCH".to_string()))?;
    u64::try_from(elapsed.as_millis())
        .map_err(|_| ServiceError::Generic("system time overflows u64".to_string()))
}

fn is_transient(error: &OperatorRpcError) -> bool {
    matches!(
        error,
        OperatorRpcError::Connection(status)
            if matches!(status.code(), Code::Unavailable | Code::DeadlineExceeded)
    )
}

impl TokenAllowanceService {
    pub fn new(
        spark_signer: Arc<dyn SparkSigner>,
        operator_pool: Arc<OperatorPool>,
        network: Network,
        tokens_config: TokensConfig,
    ) -> Self {
        Self {
            spark_signer,
            operator_pool,
            network,
            tokens_config,
        }
    }

    pub(super) async fn sign(
        &self,
        kind: TokenTransactionKind,
        digest: [u8; 32],
    ) -> Result<schnorr::Signature, ServiceError> {
        Ok(self
            .spark_signer
            .prepare_token_transaction(PrepareTokenTransactionRequest { kind, digest })
            .await?
            .signature)
    }

    pub async fn create_token_allowance(
        &self,
        request: NewTokenAllowance,
    ) -> Result<TokenAllowance, ServiceError> {
        let owner = self.spark_signer.get_identity_public_key().await?;
        let payload = request.to_payload(Uuid::now_v7(), owner, self.network, now_millis()?)?;
        let owner_signature = self
            .sign(
                TokenTransactionKind::AllowanceGrant,
                hash_create_statement(&payload)?,
            )
            .await?
            .serialize()
            .to_vec();
        let rpc_request = CreateTokenAllowanceRequest {
            allowance_payload: Some(payload.clone()),
            owner_signature: owner_signature.clone(),
        };
        let mut attempt = 1;
        let response = loop {
            match self
                .operator_pool
                .get_coordinator()
                .client
                .create_token_allowance(rpc_request.clone())
                .await
            {
                Ok(response) => break response,
                Err(e) if is_transient(&e) && attempt < CREATE_ATTEMPTS => {
                    attempt = usize::saturating_add(attempt, 1);
                }
                Err(e) => return Err(classify_allowance_error(e.into())),
            }
        };
        let info = match response.allowance {
            Some(info) => {
                verify_allowance_record(&info)?;
                verify_created_record(&info, &payload)?;
                info
            }
            None => TokenAllowanceInfo {
                allowance_payload: Some(payload),
                spent_amount: Vec::new(),
                status: crate::operator::rpc::spark_token::TokenAllowanceStatus::Active as i32,
                owner_signature,
                revoke_signature: Vec::new(),
                owner_provided_revoke_timestamp: 0,
                revoke_version: 0,
            },
        };
        TokenAllowance::from_info(&info, self.network, now_millis()? / 1000)
    }

    pub async fn revoke_token_allowance(&self, allowance_id: &str) -> Result<(), ServiceError> {
        let allowance_id = Uuid::parse_str(allowance_id)
            .map_err(|e| ServiceError::InvalidInput(format!("invalid allowance id: {e}")))?;
        let owner = self.spark_signer.get_identity_public_key().await?;
        let payload = revoke_payload(allowance_id, owner, now_millis()?);
        let owner_signature = self
            .sign(
                TokenTransactionKind::AllowanceRevoke,
                hash_revoke_statement(&payload)?,
            )
            .await?
            .serialize()
            .to_vec();
        let request = RevokeTokenAllowanceRequest {
            revoke_allowance_payload: Some(payload),
            owner_signature,
        };
        // Each operator enforces the allowance from its own copy, so each one gets
        // the signed revoke directly instead of trusting the coordinator to pass it
        // on. Operators treat a repeat of the same signed revoke as a no-op.
        send_to_every_operator(self.operator_pool.get_all_operators(), |operator| {
            let request = request.clone();
            async move {
                operator
                    .client
                    .revoke_token_allowance(request)
                    .await
                    .map(|_| ())
                    .map_err(|e| classify_revoke_error(e.into()))
            }
        })
        .await
    }

    pub async fn query_token_allowances(
        &self,
        query: TokenAllowanceQuery,
    ) -> Result<Vec<TokenAllowance>, ServiceError> {
        let own = self
            .spark_signer
            .get_identity_public_key()
            .await?
            .serialize()
            .to_vec();
        let counterparty = query
            .counterparty_public_key
            .map(|k| k.serialize().to_vec());
        let (owner_public_key, spender_public_key) = match query.role {
            TokenAllowanceRole::Owner => (Some(own), counterparty),
            TokenAllowanceRole::Spender => (counterparty, Some(own)),
        };
        let token_identifier = query
            .token_identifier
            .as_deref()
            .map(|t| bech32m_decode_token_id(t, Some(self.network)))
            .transpose()?;
        let records = self
            .query(
                QueryTokenAllowancesRequest {
                    owner_public_key,
                    spender_public_key,
                    token_identifier,
                    include_inactive: query.include_inactive,
                    offset: i64::from(query.offset),
                    ..Default::default()
                },
                usize::try_from(query.limit).unwrap_or(usize::MAX),
            )
            .await?;
        let now_secs = now_millis()? / 1000;
        records
            .iter()
            .map(|info| TokenAllowance::from_info(info, self.network, now_secs))
            .collect()
    }

    pub(super) async fn query(
        &self,
        request: QueryTokenAllowancesRequest,
        row_cap: usize,
    ) -> Result<Vec<TokenAllowanceInfo>, ServiceError> {
        let client = &self.operator_pool.get_coordinator().client;
        let records = read_pages(&request, row_cap, |page| async move {
            client
                .query_token_allowances(page)
                .await
                .map_err(|e| classify_allowance_error(e.into()))
        })
        .await?;
        for info in &records {
            verify_allowance_record(info)?;
            verify_queried_record(info, &request)?;
        }
        Ok(records)
    }
}

/// Waits for every send to finish, then returns the first error. Stopping at
/// the first error would drop the sends still in flight, so one operator could
/// keep the request from reaching the others by refusing it.
async fn send_to_every_operator<O, F, Fut>(
    operators: impl IntoIterator<Item = O>,
    send: F,
) -> Result<(), ServiceError>
where
    F: FnMut(O) -> Fut,
    Fut: Future<Output = Result<(), ServiceError>>,
{
    futures::future::join_all(operators.into_iter().map(send))
        .await
        .into_iter()
        .collect()
}

async fn read_pages<F, Fut>(
    request: &QueryTokenAllowancesRequest,
    row_cap: usize,
    mut send: F,
) -> Result<Vec<TokenAllowanceInfo>, ServiceError>
where
    F: FnMut(QueryTokenAllowancesRequest) -> Fut,
    Fut: Future<Output = Result<QueryTokenAllowancesResponse, ServiceError>>,
{
    let mut records = Vec::new();
    let mut offset = request.offset;
    for _ in 0..MAX_QUERY_PAGES {
        let wanted = row_cap.saturating_sub(records.len());
        if wanted == 0 {
            return Ok(records);
        }
        let limit = u8::try_from(wanted).map_or(QUERY_PAGE_LIMIT, |w| w.min(QUERY_PAGE_LIMIT));
        let page = send(QueryTokenAllowancesRequest {
            limit: i64::from(limit),
            offset,
            ..request.clone()
        })
        .await?;
        let last =
            page.offset < 0 || page.offset <= offset || page.allowances.len() < usize::from(limit);
        records.extend(page.allowances.into_iter().take(usize::from(limit)));
        if last {
            return Ok(records);
        }
        offset = page.offset;
    }
    if records.len() < row_cap {
        return Err(ServiceError::InvalidInput(
            "too many token allowances match; filter by token or counterparty".to_string(),
        ));
    }
    Ok(records)
}

#[cfg(test)]
mod tests;
