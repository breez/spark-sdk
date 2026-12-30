use graphql_client::{GraphQLQuery, Response};
use rand::Rng;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

use platform_utils::tokio;
use platform_utils::{ContentType, HttpClient, add_content_type_header};
use tokio::time::sleep;

use crate::header_provider::HeaderProvider;
use crate::ssp::graphql::error::{GraphQLError, GraphQLResult};
use crate::ssp::graphql::queries::{
    self, claim_static_deposit, complete_coop_exit, coop_exit_fee_quote,
    create_claim_instant_static_deposit, create_instant_static_deposit_quote,
    delete_wallet_webhook, leaves_swap_fee_estimate, lightning_send_fee_estimate,
    register_wallet_webhook, request_coop_exit, request_coop_exit_with_silent_payment_proof,
    request_lightning_receive, request_lightning_send, request_swap, static_deposit_quote,
    transfers, user_request, wallet_webhooks,
};
use crate::ssp::graphql::{
    BitcoinNetwork, ClaimStaticDeposit, CoopExitRequest, CurrencyAmount, GraphQLClientConfig,
    InstantStaticDepositClaim, InstantStaticDepositQuoteResult, LeavesSwapRequest,
    LightningReceiveRequest, LightningSendRequest, SilentPaymentProof, SparkWalletWebhookEventType,
    StaticDepositQuote, WebhookEntry,
};
use crate::ssp::{
    ClaimStaticDepositInput, CoopExitFeeQuote, CreateClaimInstantStaticDepositInput,
    RequestCoopExitInput, RequestLightningReceiveInput, RequestLightningSendInput,
    RequestSwapInput, RetryConfig, SspTransfer,
};
use crate::utils::backoff_delay_ms;

/// The most ids one `Transfers` request carries: the SSP refuses a long list, and
/// a wallet that claims a large backlog looks up thousands of transfers at once.
/// Its limit is not known. 50 is the size of a payment sync page, which it accepts.
const TRANSFERS_PER_REQUEST: usize = 50;

pub(crate) async fn post_graphql_query<Q: GraphQLQuery, T>(
    client: &dyn HttpClient,
    url: &str,
    headers: &HashMap<String, String>,
    variables: T,
) -> GraphQLResult<Q::ResponseData>
where
    T: Serialize + Clone + Into<Q::Variables>,
{
    let body = Q::build_query(variables.into());
    let body_str =
        serde_json::to_string(&body).map_err(|e| GraphQLError::Serialization(e.to_string()))?;

    let mut all_headers = headers.clone();
    add_content_type_header(&mut all_headers, ContentType::Json);

    let response = client
        .post(url.to_string(), Some(all_headers), Some(body_str))
        .await?;

    let status_code = response.status;
    let text = &response.body;
    if !response.is_success() {
        return Err(GraphQLError::Network {
            reason: text.clone(),
            code: Some(status_code),
        });
    }

    let json: Response<Q::ResponseData> = response
        .json()
        .map_err(|e| GraphQLError::Serialization(e.to_string()))?;
    if let Some(errors) = json.errors
        && !errors.is_empty()
    {
        return Err(GraphQLError::from_graphql_errors(&errors));
    }

    json.data.ok_or(GraphQLError::serialization(
        "Unable to deserialize response",
    ))
}

/// GraphQL client for interacting with the Spark server
pub(crate) struct GraphQLClient {
    client: Arc<dyn HttpClient>,
    base_url: String,
    schema_endpoint: String,
    retry_config: RetryConfig,
    header_provider: Arc<dyn HeaderProvider>,
}

impl GraphQLClient {
    /// Create a new `GraphQLClient` using the supplied HTTP client.
    ///
    /// All SDK instances built with the same `client` share its underlying
    /// pooled `reqwest::Client` and its baked-in user-agent.
    pub(crate) fn new_with_client(
        config: GraphQLClientConfig,
        header_provider: Arc<dyn HeaderProvider>,
        client: Arc<dyn HttpClient>,
    ) -> Self {
        let schema_endpoint = config
            .schema_endpoint
            .unwrap_or_else(|| String::from("graphql/spark/2025-03-19"));

        Self {
            client,
            base_url: config.base_url,
            schema_endpoint,
            retry_config: config.retry_config,
            header_provider,
        }
    }

    fn get_full_url(&self) -> String {
        format!("{}/{}", self.base_url, self.schema_endpoint)
    }

    pub(crate) async fn post_query_inner<Q: GraphQLQuery, T>(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        variables: T,
    ) -> GraphQLResult<Q::ResponseData>
    where
        T: Serialize + Clone + Into<Q::Variables>,
    {
        post_graphql_query::<Q, _>(self.client.as_ref(), url, headers, variables).await
    }

    /// Execute a raw GraphQL query.
    ///
    /// Retries once on a 401 after force-refreshing auth headers (re-minting the
    /// session, bypassing any cached token), and up to `retry_config.max_retries`
    /// times on transient 5xx responses with exponential backoff and jitter.
    pub(crate) async fn post_query<Q: GraphQLQuery, T>(
        &self,
        variables: T,
    ) -> GraphQLResult<Q::ResponseData>
    where
        T: Serialize + Clone + Into<Q::Variables>,
    {
        let full_url = self.get_full_url();
        let mut auth_retried = false;
        let mut force_refresh = false;
        let mut server_attempt: u32 = 0;

        loop {
            let headers = if force_refresh {
                self.header_provider.headers_refresh().await
            } else {
                self.header_provider.headers().await
            }
            .map_err(|e| GraphQLError::Authentication(e.to_string()))?;
            force_refresh = false;

            let err = match self
                .post_query_inner::<Q, T>(&full_url, &headers, variables.clone())
                .await
            {
                Ok(response) => return Ok(response),
                Err(e) => e,
            };

            tracing::debug!("Received error: {}", err);

            let GraphQLError::Network {
                code: Some(status_code),
                ..
            } = &err
            else {
                return Err(err);
            };

            if *status_code == 401 && !auth_retried {
                auth_retried = true;
                force_refresh = true;
                continue;
            }

            if (500..600).contains(status_code) && server_attempt < self.retry_config.max_retries {
                let base = backoff_delay_ms(
                    self.retry_config.base_delay_ms,
                    server_attempt.saturating_add(1),
                    self.retry_config.max_delay_ms,
                );
                let jitter = rand::thread_rng().gen_range(0..=base / 2);
                let delay_ms = base.saturating_add(jitter);
                warn!(
                    "Received {} from SSP, retrying in {}ms (attempt {}/{})",
                    status_code,
                    delay_ms,
                    server_attempt.saturating_add(1),
                    self.retry_config.max_retries
                );
                sleep(Duration::from_millis(delay_ms)).await;
                server_attempt = server_attempt.saturating_add(1);
                continue;
            }

            return Err(err);
        }
    }

    /// Get a swap fee estimate
    pub(crate) async fn get_swap_fee_estimate(
        &self,
        amount_sats: u64,
    ) -> GraphQLResult<CurrencyAmount> {
        let vars = leaves_swap_fee_estimate::Variables {
            input: leaves_swap_fee_estimate::LeavesSwapFeeEstimateInput {
                total_amount_sats: i64::try_from(amount_sats).unwrap_or(i64::MAX),
            },
        };

        let response = self
            .post_query::<queries::LeavesSwapFeeEstimate, _>(vars)
            .await?;

        Ok(response.leaves_swap_fee_estimate.fee_estimate.into())
    }

    /// Get a lightning send fee estimate
    pub(crate) async fn get_lightning_send_fee_estimate(
        &self,
        encoded_invoice: &str,
        amount_sats: Option<u64>,
    ) -> GraphQLResult<CurrencyAmount> {
        let vars = lightning_send_fee_estimate::Variables {
            input: lightning_send_fee_estimate::LightningSendFeeEstimateInput {
                encoded_invoice: encoded_invoice.to_string(),
                amount_sats,
            },
        };

        let response = self
            .post_query::<queries::LightningSendFeeEstimate, _>(vars)
            .await?;

        Ok(response.lightning_send_fee_estimate.fee_estimate.into())
    }

    /// Get a coop exit fee quote
    pub(crate) async fn get_coop_exit_fee_quote(
        &self,
        leaf_external_ids: Vec<String>,
        withdrawal_address: &str,
    ) -> GraphQLResult<CoopExitFeeQuote> {
        let vars = coop_exit_fee_quote::Variables {
            input: coop_exit_fee_quote::CoopExitFeeQuoteInput {
                leaf_external_ids,
                withdrawal_address: withdrawal_address.to_string(),
            },
        };

        let response = self
            .post_query::<queries::CoopExitFeeQuote, _>(vars)
            .await?;

        Ok(response.coop_exit_fee_quote.quote.into())
    }

    /// Complete a cooperative exit
    pub(crate) async fn complete_coop_exit(
        &self,
        user_outbound_transfer_external_id: &str,
        coop_exit_request_id: &str,
    ) -> GraphQLResult<CoopExitRequest> {
        let vars = complete_coop_exit::Variables {
            input: complete_coop_exit::CompleteCoopExitInput {
                user_outbound_transfer_external_id: user_outbound_transfer_external_id.to_string(),
                coop_exit_request_id: Some(coop_exit_request_id.to_string()),
            },
        };

        let response = self
            .post_query::<queries::CompleteCoopExit, _>(vars)
            .await?;

        Ok(response.complete_coop_exit.request.into())
    }

    /// Request a cooperative exit
    pub(crate) async fn request_coop_exit(
        &self,
        input: RequestCoopExitInput,
    ) -> GraphQLResult<CoopExitRequest> {
        let vars = request_coop_exit::Variables { input };

        let response = self.post_query::<queries::RequestCoopExit, _>(vars).await?;

        Ok(response.request_coop_exit.request.into())
    }

    /// Request a cooperative exit to a silent payment address, with the proof
    /// that its transaction pays the address
    pub(crate) async fn request_coop_exit_with_silent_payment_proof(
        &self,
        input: RequestCoopExitInput,
    ) -> GraphQLResult<(CoopExitRequest, Option<SilentPaymentProof>)> {
        let vars = request_coop_exit_with_silent_payment_proof::Variables {
            input: request_coop_exit_with_silent_payment_proof::RequestCoopExitInput {
                leaf_external_ids: input.leaf_external_ids,
                withdrawal_address: input.withdrawal_address,
                idempotency_key: input.idempotency_key,
                exit_speed: input.exit_speed,
                withdraw_all: input.withdraw_all,
                fee_leaf_external_ids: input.fee_leaf_external_ids,
                fee_quote_id: input.fee_quote_id,
                user_outbound_transfer_external_id: input.user_outbound_transfer_external_id,
            },
        };

        let response = self
            .post_query::<queries::RequestCoopExitWithSilentPaymentProof, _>(vars)
            .await?;

        let request = response.request_coop_exit.request;
        Ok((
            request.coop_exit_request_fragment.into(),
            request.silent_payment_proof.map(Into::into),
        ))
    }

    /// Request lightning receive
    pub(crate) async fn request_lightning_receive(
        &self,
        input: RequestLightningReceiveInput,
    ) -> GraphQLResult<LightningReceiveRequest> {
        let vars = request_lightning_receive::Variables { input };

        let response = self
            .post_query::<queries::RequestLightningReceive, _>(vars)
            .await?;

        Ok(response.request_lightning_receive.request.into())
    }

    /// Request lightning send
    pub(crate) async fn request_lightning_send(
        &self,
        input: RequestLightningSendInput,
    ) -> GraphQLResult<LightningSendRequest> {
        let vars = request_lightning_send::Variables { input };

        let response = self
            .post_query::<queries::RequestLightningSend, _>(vars)
            .await?;

        Ok(response.request_lightning_send.request.into())
    }

    /// Request a swap
    pub(crate) async fn request_swap(
        &self,
        input: RequestSwapInput,
    ) -> GraphQLResult<LeavesSwapRequest> {
        let vars = request_swap::Variables { input };

        let response = self.post_query::<queries::RequestSwap, _>(vars).await?;

        Ok(response.request_swap.request.into())
    }

    /// Get a lightning receive request by ID
    pub(crate) async fn get_lightning_receive_request(
        &self,
        request_id: &str,
    ) -> GraphQLResult<Option<LightningReceiveRequest>> {
        let vars = user_request::Variables {
            request_id: request_id.to_string(),
        };

        let response = self.post_query::<queries::UserRequest, _>(vars).await?;

        Ok(response.user_request.and_then(|user_request| {
            if let user_request::UserRequestUserRequest::LightningReceiveRequest(response) =
                user_request
            {
                Some(response.into())
            } else {
                None
            }
        }))
    }

    /// Get a lightning send request by ID
    pub(crate) async fn get_lightning_send_request(
        &self,
        request_id: &str,
    ) -> GraphQLResult<Option<LightningSendRequest>> {
        let vars = user_request::Variables {
            request_id: request_id.to_string(),
        };

        let response = self.post_query::<queries::UserRequest, _>(vars).await?;

        Ok(response.user_request.and_then(|user_request| {
            if let user_request::UserRequestUserRequest::LightningSendRequest(response) =
                user_request
            {
                Some(response.into())
            } else {
                None
            }
        }))
    }

    /// Get a leaves swap request by ID
    pub(crate) async fn get_leaves_swap_request(
        &self,
        request_id: &str,
    ) -> GraphQLResult<Option<LeavesSwapRequest>> {
        let vars = user_request::Variables {
            request_id: request_id.to_string(),
        };

        let response = self.post_query::<queries::UserRequest, _>(vars).await?;

        Ok(response.user_request.and_then(|user_request| {
            if let user_request::UserRequestUserRequest::LeavesSwapRequest(response) = user_request
            {
                Some(response.into())
            } else {
                None
            }
        }))
    }

    /// Get a cooperative exit request by ID
    pub(crate) async fn get_coop_exit_request(
        &self,
        request_id: &str,
    ) -> GraphQLResult<Option<CoopExitRequest>> {
        let vars = user_request::Variables {
            request_id: request_id.to_string(),
        };

        let response = self.post_query::<queries::UserRequest, _>(vars).await?;

        Ok(response.user_request.and_then(|user_request| {
            if let user_request::UserRequestUserRequest::CoopExitRequest(response) = user_request {
                Some(response.into())
            } else {
                None
            }
        }))
    }

    /// Get claim deposit quote
    pub(crate) async fn get_claim_deposit_quote(
        &self,
        transaction_id: String,
        output_index: u32,
        network: BitcoinNetwork,
    ) -> GraphQLResult<StaticDepositQuote> {
        let vars = static_deposit_quote::Variables {
            input: static_deposit_quote::StaticDepositQuoteInput {
                transaction_id: transaction_id.clone(),
                output_index: i64::from(output_index),
                network,
            },
        };

        let response = self
            .post_query::<queries::StaticDepositQuote, _>(vars)
            .await?;

        Ok(response.static_deposit_quote.into())
    }

    /// Claim static deposit
    pub(crate) async fn claim_static_deposit(
        &self,
        input: ClaimStaticDepositInput,
    ) -> GraphQLResult<ClaimStaticDeposit> {
        let vars = claim_static_deposit::Variables { input };

        let response = self
            .post_query::<queries::ClaimStaticDeposit, _>(vars)
            .await?;

        Ok(response.claim_static_deposit.into())
    }

    /// Get an instant static deposit quote and its fulfillment plans.
    pub(crate) async fn get_instant_static_deposit_quote(
        &self,
        transaction_id: String,
        output_index: u32,
        network: BitcoinNetwork,
    ) -> GraphQLResult<InstantStaticDepositQuoteResult> {
        let vars = create_instant_static_deposit_quote::Variables {
            input: create_instant_static_deposit_quote::CreateInstantStaticDepositQuoteInput {
                transaction_id,
                output_index: i64::from(output_index),
                network,
            },
        };

        let response = self
            .post_query::<queries::CreateInstantStaticDepositQuote, _>(vars)
            .await?;

        Ok(response.create_instant_static_deposit_quote.into())
    }

    /// Claim an instant static deposit for a chosen fulfillment plan.
    pub(crate) async fn claim_instant_static_deposit(
        &self,
        input: CreateClaimInstantStaticDepositInput,
    ) -> GraphQLResult<InstantStaticDepositClaim> {
        let vars = create_claim_instant_static_deposit::Variables { input };

        let response = self
            .post_query::<queries::CreateClaimInstantStaticDeposit, _>(vars)
            .await?;

        Ok(response.create_claim_instant_static_deposit.into())
    }

    /// Get transfers by IDs
    pub(crate) async fn get_transfers(
        &self,
        transfer_spark_ids: Vec<String>,
    ) -> GraphQLResult<Vec<SspTransfer>> {
        let mut transfers = Vec::with_capacity(transfer_spark_ids.len());
        // An empty list still sends one request: a sync with nothing new logs in to
        // the SSP through it, and reports a lost connection.
        let empty_batch = transfer_spark_ids.is_empty().then_some([].as_slice());
        let batches = transfer_spark_ids.chunks(TRANSFERS_PER_REQUEST);
        for ids in batches.chain(empty_batch) {
            let vars = transfers::Variables {
                transfer_spark_ids: ids.to_vec(),
            };
            let response = self.post_query::<queries::Transfers, _>(vars).await?;
            transfers.extend(response.transfers.into_iter().map(SspTransfer::from));
        }
        Ok(transfers)
    }

    /// Register a wallet webhook with the SSP
    pub(crate) async fn register_wallet_webhook(
        &self,
        url: &str,
        secret: &str,
        event_types: Vec<SparkWalletWebhookEventType>,
    ) -> GraphQLResult<String> {
        let vars = register_wallet_webhook::Variables {
            input: register_wallet_webhook::RegisterSparkWalletWebhookInput {
                url: url.to_string(),
                secret: secret.to_string(),
                event_types,
            },
        };

        let response = self
            .post_query::<queries::RegisterWalletWebhook, _>(vars)
            .await?;

        Ok(response.register_wallet_webhook.webhook_id)
    }

    /// Delete a wallet webhook from the SSP
    pub(crate) async fn delete_wallet_webhook(&self, webhook_id: &str) -> GraphQLResult<bool> {
        let vars = delete_wallet_webhook::Variables {
            input: delete_wallet_webhook::DeleteSparkWalletWebhookInput {
                webhook_id: webhook_id.to_string(),
            },
        };

        let response = self
            .post_query::<queries::DeleteWalletWebhook, _>(vars)
            .await?;

        Ok(response.delete_wallet_webhook.success)
    }

    /// List wallet webhooks from the SSP
    pub(crate) async fn list_wallet_webhooks(&self) -> GraphQLResult<Vec<WebhookEntry>> {
        let vars = wallet_webhooks::Variables {};

        let response = self.post_query::<queries::WalletWebhooks, _>(vars).await?;

        Ok(response
            .wallet_webhooks
            .webhooks
            .into_iter()
            .map(|w| WebhookEntry {
                webhook_id: w.webhook_id,
                url: w.url,
                event_types: w.event_types,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
