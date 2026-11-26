use graphql_client::{GraphQLQuery, QueryBody, Response};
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
use crate::quote::ReceiveAmountBasis;
use crate::ssp::graphql::error::{GraphQLError, GraphQLResult};
use crate::ssp::graphql::queries::{
    self, claim_static_deposit, complete_coop_exit, coop_exit_fee_quote,
    create_claim_instant_static_deposit, create_instant_static_deposit_quote,
    delete_wallet_webhook, leaves_swap_fee_estimate, lightning_receive_quote,
    lightning_send_fee_estimate, lightning_send_quote, register_wallet_webhook, request_coop_exit,
    request_coop_exit_with_silent_payment_proof, request_lightning_receive, request_lightning_send,
    request_swap, static_deposit_quote, transfers, user_request, wallet_webhooks,
};
use crate::ssp::graphql::{
    BitcoinNetwork, ClaimStaticDeposit, CommittedReceiveQuote, CommittedSendQuote, CoopExitRequest,
    CurrencyAmount, GraphQLClientConfig, InstantStaticDepositClaim,
    InstantStaticDepositQuoteResult, IssuedQuote, LeavesSwapRequest, LightningQuote,
    LightningReceiveRequest, LightningSendRequest, SilentPaymentProof, SparkFeeAttributionStatus,
    SparkWalletWebhookEventType, StaticDepositQuote, WebhookEntry,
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
    post_graphql_body::<Q, _>(client, url, headers, &Q::build_query(variables.into())).await
}

/// Posts `body` as `Q` and decodes `Q`'s response. Lets a request send
/// variables the generated `Q::Variables` cannot express.
async fn post_graphql_body<Q: GraphQLQuery, B: Serialize>(
    client: &dyn HttpClient,
    url: &str,
    headers: &HashMap<String, String>,
    body: &B,
) -> GraphQLResult<Q::ResponseData> {
    let body_str =
        serde_json::to_string(body).map_err(|e| GraphQLError::Serialization(e.to_string()))?;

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
        self.post_body::<Q, _>(&Q::build_query(variables.into()))
            .await
    }

    /// [`post_query`](Self::post_query) for a request body built by hand.
    async fn post_body<Q: GraphQLQuery, B: Serialize>(
        &self,
        body: &B,
    ) -> GraphQLResult<Q::ResponseData> {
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

            let err =
                match post_graphql_body::<Q, _>(self.client.as_ref(), &full_url, &headers, body)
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

    /// Request a signed fee quote for a lightning receive of `amount_sats`,
    /// read on `amount_basis`. Zero quotes an amountless invoice.
    /// `receiver_identity_pubkey` names the payee of a delegated receive.
    pub(crate) async fn lightning_receive_quote(
        &self,
        network: BitcoinNetwork,
        amount_sats: u64,
        amount_basis: ReceiveAmountBasis,
        receiver_identity_pubkey: Option<String>,
    ) -> GraphQLResult<LightningQuote> {
        let vars = lightning_receive_quote::Variables {
            input: lightning_receive_quote::LightningReceiveQuoteInput {
                network,
                amount_sats,
                amount_basis,
                receiver_identity_pubkey,
            },
        };

        let quote = self
            .post_query::<queries::LightningReceiveQuote, _>(vars)
            .await?
            .lightning_receive_quote;
        lightning_quote(
            &quote.issued_quote.serialized_manifest,
            &quote.issued_quote.issuer_signature,
            quote.attribution_status,
        )
    }

    /// Request a signed fee quote for paying `encoded_invoice`. `amount_sats`
    /// is read on `amount_basis`: the payment on NET, needed only when the
    /// invoice carries no amount, or the total spent on GROSS.
    /// `transfer_id` is the transfer the quote commits, chosen by the SSP when
    /// unset.
    pub(crate) async fn lightning_send_quote(
        &self,
        encoded_invoice: &str,
        amount_sats: Option<u64>,
        amount_basis: ReceiveAmountBasis,
        transfer_id: Option<String>,
    ) -> GraphQLResult<LightningQuote> {
        let vars = lightning_send_quote::Variables {
            input: lightning_send_quote::LightningSendQuoteInput {
                encoded_invoice: encoded_invoice.to_string(),
                amount_sats,
                amount_basis,
                transfer_id,
            },
        };

        let quote = self
            .post_query::<queries::LightningSendQuote, _>(vars)
            .await?
            .lightning_send_quote;
        let mut lightning_quote = lightning_quote(
            &quote.issued_quote.serialized_manifest,
            &quote.issued_quote.issuer_signature,
            quote.attribution_status,
        )?;
        lightning_quote.payment_msats = Some(quote.payment_msats);
        Ok(lightning_quote)
    }

    /// [`request_lightning_receive`](Self::request_lightning_receive) committing
    /// a fee quote.
    pub(crate) async fn request_quoted_lightning_receive(
        &self,
        input: RequestLightningReceiveInput,
        quote: &CommittedReceiveQuote,
    ) -> GraphQLResult<LightningReceiveRequest> {
        let body = quoted_body(
            (
                request_lightning_receive::QUERY,
                request_lightning_receive::OPERATION_NAME,
            ),
            input,
            CommittedReceiveQuoteWire {
                serialized_manifest: hex::encode(&quote.issued_quote.serialized_manifest),
                issuer_signature: hex::encode(&quote.issued_quote.issuer_signature),
                attestor_signature: hex::encode(&quote.attestor_signature),
            },
        );

        let response = self
            .post_body::<queries::RequestLightningReceive, _>(&body)
            .await?;

        Ok(response.request_lightning_receive.request.into())
    }

    /// [`request_lightning_send`](Self::request_lightning_send) committing a
    /// fee quote.
    pub(crate) async fn request_quoted_lightning_send(
        &self,
        input: RequestLightningSendInput,
        quote: &CommittedSendQuote,
    ) -> GraphQLResult<LightningSendRequest> {
        let body = quoted_body(
            (
                request_lightning_send::QUERY,
                request_lightning_send::OPERATION_NAME,
            ),
            input,
            CommittedSendQuoteWire {
                serialized_manifest: hex::encode(&quote.issued_quote.serialized_manifest),
                issuer_signature: hex::encode(&quote.issued_quote.issuer_signature),
                total_sats: quote.total_sats,
            },
        );

        let response = self
            .post_body::<queries::RequestLightningSend, _>(&body)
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

fn lightning_quote(
    serialized_manifest: &str,
    issuer_signature: &str,
    attribution_status: SparkFeeAttributionStatus,
) -> GraphQLResult<LightningQuote> {
    let decode = |field: &str, value: &str| {
        hex::decode(value).map_err(|e| GraphQLError::serialization(format!("{field}: {e}")))
    };
    Ok(LightningQuote {
        issued_quote: IssuedQuote {
            serialized_manifest: decode("serialized_manifest", serialized_manifest)?,
            issuer_signature: decode("issuer_signature", issuer_signature)?,
        },
        attribution_status,
        payment_msats: None,
    })
}

#[derive(Serialize)]
struct CommittedReceiveQuoteWire {
    serialized_manifest: String,
    issuer_signature: String,
    attestor_signature: String,
}

#[derive(Serialize)]
struct CommittedSendQuoteWire {
    serialized_manifest: String,
    issuer_signature: String,
    total_sats: u64,
}

#[derive(Serialize)]
struct QuotedVariables<I, C> {
    input: QuotedInput<I, C>,
}

#[derive(Serialize)]
struct QuotedInput<I, C> {
    #[serde(flatten)]
    input: I,
    committed_quote: C,
}

/// A request's own document, with `committed_quote` added to its input. The vendored
/// schema leaves that field out so unquoted requests never send it (see the
/// note on `RequestLightningReceiveInput` in `schema/spark.graphql`).
fn quoted_body<I, C>(
    (query, operation_name): (&'static str, &'static str),
    input: I,
    committed_quote: C,
) -> QueryBody<QuotedVariables<I, C>> {
    QueryBody {
        variables: QuotedVariables {
            input: QuotedInput {
                input,
                committed_quote,
            },
        },
        query,
        operation_name,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use macros::async_test_all;
    use platform_utils::HttpError;

    use super::*;
    use crate::header_provider::HeaderProviderError;

    /// Empty-list response for the `WalletWebhooks` query — used as a stand-in
    /// for "any successful GraphQL response" in the retry tests.
    const VALID_WEBHOOKS_RESPONSE: &str = r#"{"data":{"wallet_webhooks":{"webhooks":[]}}}"#;

    #[derive(Default)]
    struct MockHttpInner {
        responses: Mutex<VecDeque<(u16, String)>>,
        post_bodies: Mutex<Vec<String>>,
    }

    #[derive(Clone, Default)]
    struct MockHttpClient(Arc<MockHttpInner>);

    impl MockHttpClient {
        fn with_responses(responses: Vec<(u16, &str)>) -> Self {
            Self(Arc::new(MockHttpInner {
                responses: Mutex::new(
                    responses
                        .into_iter()
                        .map(|(s, b)| (s, b.to_string()))
                        .collect(),
                ),
                post_bodies: Mutex::default(),
            }))
        }

        fn post_calls(&self) -> usize {
            self.0.post_bodies.lock().unwrap().len()
        }

        /// The ids each `Transfers` request asked for, in the order sent.
        fn requested_transfer_ids(&self) -> Vec<Vec<String>> {
            let bodies = self.0.post_bodies.lock().unwrap();
            bodies
                .iter()
                .map(|body| {
                    let body: serde_json::Value = serde_json::from_str(body).unwrap();
                    let ids = body["variables"]["transfer_spark_ids"].clone();
                    serde_json::from_value(ids).unwrap()
                })
                .collect()
        }

        /// The JSON body of every request posted, in order.
        fn bodies(&self) -> Vec<serde_json::Value> {
            self.0
                .post_bodies
                .lock()
                .unwrap()
                .iter()
                .map(|body| serde_json::from_str(body).unwrap())
                .collect()
        }
    }

    #[macros::async_trait]
    #[allow(clippy::unimplemented, reason = "methods these tests never call")]
    impl HttpClient for MockHttpClient {
        async fn get(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, HttpError> {
            unimplemented!("get not used in these tests")
        }

        async fn post(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, HttpError> {
            self.0
                .post_bodies
                .lock()
                .unwrap()
                .push(body.unwrap_or_default());
            let (status, body) = self
                .0
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| HttpError::Other("mock: no more scripted responses".to_string()))?;
            Ok(platform_utils::HttpResponse {
                status,
                body,
                headers: std::collections::HashMap::new(),
            })
        }

        async fn delete(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            _body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, HttpError> {
            unimplemented!("delete not used in these tests")
        }
    }

    /// Static header provider that returns a fixed Bearer header — stand-in
    /// for the real challenge-response auth provider in retry tests.
    struct StaticHeaderProvider;

    #[macros::async_trait]
    impl HeaderProvider for StaticHeaderProvider {
        async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
            Ok(HashMap::from([(
                "Authorization".to_string(),
                "Bearer test-token".to_string(),
            )]))
        }
    }

    /// Header provider that counts `headers` vs `headers_refresh` calls and
    /// returns a distinct token from each, so a test can assert the 401 retry
    /// path force-refreshes rather than re-reading the cached headers.
    #[derive(Default)]
    struct CountingHeaderProvider {
        headers_calls: AtomicUsize,
        refresh_calls: AtomicUsize,
    }

    #[macros::async_trait]
    impl HeaderProvider for CountingHeaderProvider {
        async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
            self.headers_calls.fetch_add(1, Ordering::SeqCst);
            Ok(HashMap::from([(
                "Authorization".to_string(),
                "Bearer stale".to_string(),
            )]))
        }

        async fn headers_refresh(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
            self.refresh_calls.fetch_add(1, Ordering::SeqCst);
            Ok(HashMap::from([(
                "Authorization".to_string(),
                "Bearer fresh".to_string(),
            )]))
        }
    }

    /// Build a `GraphQLClient` wired up with the mock HTTP client and a
    /// static header provider so `post_query` never triggers an
    /// authentication round-trip.
    fn build_test_client(http: MockHttpClient, retry_config: RetryConfig) -> GraphQLClient {
        GraphQLClient {
            client: Arc::new(http),
            base_url: "http://test.invalid".to_string(),
            schema_endpoint: "graphql".to_string(),
            retry_config,
            header_provider: Arc::new(StaticHeaderProvider),
        }
    }

    /// Fast retry config that keeps tests snappy.
    fn fast_retry(max_retries: u32) -> RetryConfig {
        RetryConfig {
            max_retries,
            base_delay_ms: 1,
            max_delay_ms: 5,
        }
    }

    #[async_test_all]
    async fn transfers_are_looked_up_in_batches() {
        let answer = |spark_id: &String| {
            let transfer = serde_json::json!({
                "spark_id": spark_id,
                "total_amount": CurrencyAmount::default(),
            });
            serde_json::json!({ "data": { "transfers": [transfer] } }).to_string()
        };

        for (count, requests) in [
            (0, 1),
            (TRANSFERS_PER_REQUEST, 1),
            (2 * TRANSFERS_PER_REQUEST + 1, 3),
        ] {
            let ids: Vec<String> = (0..count).map(|n| n.to_string()).collect();
            let answered: Vec<String> = (0..requests).map(|n| format!("answer {n}")).collect();
            let answers: Vec<String> = answered.iter().map(answer).collect();
            let responses = answers.iter().map(|body| (200, body.as_str())).collect();
            let http = MockHttpClient::with_responses(responses);
            let handle = http.clone();
            let client = build_test_client(http, fast_retry(0));

            let found = client.get_transfers(ids.clone()).await.unwrap();

            let batches = handle.requested_transfer_ids();
            assert_eq!(batches.len(), requests, "{count} ids");
            assert!(batches.iter().all(|ids| ids.len() <= TRANSFERS_PER_REQUEST));
            assert_eq!(batches.concat(), ids, "{count} ids");
            let found: Vec<String> = found.into_iter().filter_map(|t| t.spark_id).collect();
            assert_eq!(found, answered, "{count} ids");
        }
    }

    #[async_test_all]
    async fn post_query_succeeds_after_5xx_retries() {
        let http = MockHttpClient::with_responses(vec![
            (503, "<html>Bad Gateway</html>"),
            (502, ""),
            (200, VALID_WEBHOOKS_RESPONSE),
        ]);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(2));

        let result = client.list_wallet_webhooks().await;
        assert!(result.is_ok(), "expected success, got {result:?}");
        assert_eq!(handle.post_calls(), 3);
    }

    #[async_test_all]
    async fn post_query_exhausts_5xx_retries() {
        let max_retries = 2;
        let attempts = (max_retries as usize) + 1;
        let http = MockHttpClient::with_responses(
            std::iter::repeat_n((500, "internal error"), attempts).collect(),
        );
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(max_retries));

        let err = client.list_wallet_webhooks().await.unwrap_err();
        assert!(
            matches!(
                err,
                GraphQLError::Network {
                    code: Some(500),
                    ..
                }
            ),
            "expected Network 500 after exhausting retries, got {err:?}"
        );
        assert_eq!(handle.post_calls(), attempts);
    }

    #[async_test_all]
    async fn post_query_does_not_retry_on_4xx() {
        let http = MockHttpClient::with_responses(vec![(400, "bad request")]);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(2));

        let err = client.list_wallet_webhooks().await.unwrap_err();
        assert!(
            matches!(
                err,
                GraphQLError::Network {
                    code: Some(400),
                    ..
                }
            ),
            "expected Network 400, got {err:?}"
        );
        assert_eq!(handle.post_calls(), 1);
    }

    #[async_test_all]
    async fn post_query_retries_once_on_401() {
        let http = MockHttpClient::with_responses(vec![
            (401, "unauthorized"),
            (200, VALID_WEBHOOKS_RESPONSE),
        ]);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(2));

        let result = client.list_wallet_webhooks().await;
        assert!(result.is_ok(), "expected success, got {result:?}");
        assert_eq!(handle.post_calls(), 2);
    }

    #[async_test_all]
    async fn post_query_force_refreshes_headers_on_401() {
        let http = MockHttpClient::with_responses(vec![
            (401, "unauthorized"),
            (200, VALID_WEBHOOKS_RESPONSE),
        ]);
        let provider = Arc::new(CountingHeaderProvider::default());
        let client = GraphQLClient {
            client: Arc::new(http),
            base_url: "http://test.invalid".to_string(),
            schema_endpoint: "graphql".to_string(),
            retry_config: fast_retry(2),
            header_provider: provider.clone(),
        };

        let result = client.list_wallet_webhooks().await;
        assert!(result.is_ok(), "expected success, got {result:?}");
        // First attempt reads the (stale) cached headers; the 401 retry
        // force-refreshes exactly once to re-mint the token.
        assert_eq!(provider.headers_calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 1);
    }

    #[async_test_all]
    async fn post_query_does_not_retry_401_twice() {
        let http =
            MockHttpClient::with_responses(vec![(401, "unauthorized"), (401, "unauthorized")]);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(2));

        let err = client.list_wallet_webhooks().await.unwrap_err();
        assert!(
            matches!(
                err,
                GraphQLError::Network {
                    code: Some(401),
                    ..
                }
            ),
            "expected Network 401, got {err:?}"
        );
        assert_eq!(handle.post_calls(), 2);
    }

    #[async_test_all]
    async fn post_query_respects_max_retries_zero() {
        let http = MockHttpClient::with_responses(vec![(500, "boom")]);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(0));

        let err = client.list_wallet_webhooks().await.unwrap_err();
        assert!(
            matches!(
                err,
                GraphQLError::Network {
                    code: Some(500),
                    ..
                }
            ),
            "expected Network 500 with no retries, got {err:?}"
        );
        assert_eq!(handle.post_calls(), 1);
    }

    // ─── quoted lightning requests ──────────────────────────────────────────

    const RECEIVE_REQUEST_RESPONSE: &str = r#"{"data":{"request_lightning_receive":{"request":{
        "__typename":"LightningReceiveRequest","id":"LightningReceiveRequest:1",
        "created_at":"2026-10-13T00:00:00Z","updated_at":"2026-10-13T00:00:00Z",
        "network":"REGTEST","lightning_request_status":"INVOICE_CREATED",
        "invoice":{"__typename":"Invoice","encoded_invoice":"lnbcrt1",
            "bitcoin_network":"REGTEST","payment_hash":"0101010101010101010101010101010101010101010101010101010101010101",
            "amount":{"__typename":"CurrencyAmount","original_value":102000,
                "original_unit":"SATOSHI","preferred_currency_unit":"USD",
                "preferred_currency_value_rounded":100},
            "created_at":"2026-10-13T00:00:00Z","invoice_expired_at":"2026-10-14T00:00:00Z",
            "memo":null},
        "transfer":null,"lightning_receive_payment_preimage":null,
        "receiver_identity_public_key":null}}}}"#;

    const SEND_REQUEST_RESPONSE: &str = r#"{"data":{"request_lightning_send":{"request":{
        "__typename":"LightningSendRequest","id":"LightningSendRequest:1",
        "created_at":"2026-10-13T00:00:00Z","updated_at":"2026-10-13T00:00:00Z",
        "network":"REGTEST","status":"CREATED","encoded_invoice":"lnbcrt1",
        "fee":{"__typename":"CurrencyAmount","original_value":5,"original_unit":"SATOSHI",
            "preferred_currency_unit":"USD","preferred_currency_value_rounded":0},
        "idempotency_key":"key","transfer":null,"lightning_send_payment_preimage":null}}}}"#;

    fn receive_input() -> RequestLightningReceiveInput {
        RequestLightningReceiveInput {
            receiver_identity_pubkey: None,
            amount_sats: 102_000,
            network: BitcoinNetwork::Regtest,
            payment_hash: "01".repeat(32),
            description_hash: None,
            expiry_secs: Some(3600),
            memo: None,
            include_spark_address: false,
            spark_invoice: None,
        }
    }

    fn send_input() -> RequestLightningSendInput {
        RequestLightningSendInput {
            encoded_invoice: "lnbcrt1".to_string(),
            idempotency_key: None,
            amount_sats: None,
            user_outbound_transfer_external_id: Some(
                "0197f9a0-0000-7000-8000-000000000001".to_string(),
            ),
        }
    }

    fn issued_quote() -> IssuedQuote {
        IssuedQuote {
            serialized_manifest: vec![0x08, 0x01],
            issuer_signature: vec![0x30, 0x44],
        }
    }

    fn client_answering(response: &str) -> (GraphQLClient, MockHttpClient) {
        let http = MockHttpClient::with_responses(vec![(200, response)]);
        let client = build_test_client(http.clone(), fast_retry(0));
        (client, http)
    }

    // An unquoted request must not name a committed quote at all: the SSP reads
    // an explicit null there as a malformed quote.
    #[async_test_all]
    async fn an_unquoted_receive_names_no_committed_quote() {
        let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);

        client
            .request_lightning_receive(receive_input())
            .await
            .unwrap();

        let body = &http.bodies()[0];
        assert!(!body.to_string().contains("committed_quote"), "{body}");
        assert_eq!(body["operationName"], "RequestLightningReceive");
        // The quote mutations live in their own document, so a server on a
        // schema without them still validates every unquoted request.
        let query = body["query"].as_str().unwrap();
        assert!(!query.contains("lightning_receive_quote"), "{query}");
        assert!(!query.contains("lightning_send_quote"), "{query}");
    }

    #[async_test_all]
    async fn a_quoted_receive_adds_only_the_committed_quote() {
        let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);
        client
            .request_lightning_receive(receive_input())
            .await
            .unwrap();
        let unquoted = http.bodies().remove(0);

        let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);
        let request = client
            .request_quoted_lightning_receive(
                receive_input(),
                &CommittedReceiveQuote {
                    issued_quote: issued_quote(),
                    attestor_signature: vec![0x30, 0x45],
                },
            )
            .await
            .unwrap();
        assert_eq!(request.id, "LightningReceiveRequest:1");

        let mut quoted = http.bodies().remove(0);
        assert_eq!(
            quoted["variables"]["input"]["committed_quote"],
            serde_json::json!({
                "serialized_manifest": "0801",
                "issuer_signature": "3044",
                "attestor_signature": "3045",
            })
        );
        quoted["variables"]["input"]
            .as_object_mut()
            .unwrap()
            .remove("committed_quote");
        assert_eq!(quoted, unquoted, "the rest of the request is unchanged");
    }

    #[async_test_all]
    async fn an_unquoted_send_names_no_committed_quote() {
        let (client, http) = client_answering(SEND_REQUEST_RESPONSE);

        client.request_lightning_send(send_input()).await.unwrap();

        let body = &http.bodies()[0];
        assert!(!body.to_string().contains("committed_quote"), "{body}");
    }

    #[async_test_all]
    async fn a_quoted_send_adds_only_the_committed_quote() {
        let (client, http) = client_answering(SEND_REQUEST_RESPONSE);
        client.request_lightning_send(send_input()).await.unwrap();
        let unquoted = http.bodies().remove(0);

        let (client, http) = client_answering(SEND_REQUEST_RESPONSE);
        let request = client
            .request_quoted_lightning_send(
                send_input(),
                &CommittedSendQuote {
                    issued_quote: issued_quote(),
                    total_sats: 12_834,
                },
            )
            .await
            .unwrap();
        assert_eq!(request.id, "LightningSendRequest:1");

        let mut quoted = http.bodies().remove(0);
        assert_eq!(
            quoted["variables"]["input"]["committed_quote"],
            serde_json::json!({
                "serialized_manifest": "0801",
                "issuer_signature": "3044",
                "total_sats": 12_834,
            })
        );
        quoted["variables"]["input"]
            .as_object_mut()
            .unwrap()
            .remove("committed_quote");
        assert_eq!(quoted, unquoted, "the rest of the request is unchanged");
    }

    const RECEIVE_QUOTE_RESPONSE: &str = r#"{"data":{"lightning_receive_quote":{
        "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
        "attribution_status":"ATTRIBUTED"}}}"#;

    #[async_test_all]
    async fn a_receive_quote_is_requested_and_decoded() {
        let (client, http) = client_answering(RECEIVE_QUOTE_RESPONSE);
        let receiver = "02".repeat(33);

        let quote = client
            .lightning_receive_quote(
                BitcoinNetwork::Regtest,
                100_000,
                ReceiveAmountBasis::Gross,
                Some(receiver.clone()),
            )
            .await
            .unwrap();

        assert_eq!(
            quote,
            LightningQuote {
                issued_quote: issued_quote(),
                attribution_status: SparkFeeAttributionStatus::Attributed,
                payment_msats: None,
            }
        );
        let body = &http.bodies()[0];
        assert_eq!(body["operationName"], "LightningReceiveQuote");
        assert_eq!(
            body["variables"]["input"],
            serde_json::json!({
                "network": "REGTEST",
                "amount_sats": 100_000,
                "amount_basis": "GROSS",
                "receiver_identity_pubkey": receiver,
            })
        );
    }

    #[async_test_all]
    async fn a_send_quote_is_requested_against_the_invoice_and_no_amount() {
        let (client, http) = client_answering(
            r#"{"data":{"lightning_send_quote":{
                "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
                "attribution_status":"NOT_PROVIDED","payment_msats":1000000}}}"#,
        );

        let quote = client
            .lightning_send_quote("lnbcrt1", None, ReceiveAmountBasis::Net, None)
            .await
            .unwrap();

        assert_eq!(quote.issued_quote, issued_quote());
        assert_eq!(
            quote.attribution_status,
            SparkFeeAttributionStatus::NotProvided
        );
        assert_eq!(quote.payment_msats, Some(1_000_000));
        let body = &http.bodies()[0];
        assert_eq!(body["operationName"], "LightningSendQuote");
        assert_eq!(
            body["variables"]["input"],
            serde_json::json!({
                "encoded_invoice": "lnbcrt1",
                "amount_sats": null,
                "amount_basis": "NET",
                "transfer_id": null,
            })
        );
    }

    #[async_test_all]
    async fn a_send_quote_for_a_total_names_it_and_the_transfer() {
        let (client, http) = client_answering(
            r#"{"data":{"lightning_send_quote":{
                "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
                "attribution_status":"ATTRIBUTED","payment_msats":4912000}}}"#,
        );

        client
            .lightning_send_quote(
                "lnbcrt1",
                Some(5_000),
                ReceiveAmountBasis::Gross,
                Some("01a182d9-7e67-7ac1-a035-808c916b6dbe".to_string()),
            )
            .await
            .unwrap();

        assert_eq!(
            http.bodies()[0]["variables"]["input"],
            serde_json::json!({
                "encoded_invoice": "lnbcrt1",
                "amount_sats": 5_000,
                "amount_basis": "GROSS",
                "transfer_id": "01a182d9-7e67-7ac1-a035-808c916b6dbe",
            })
        );
    }

    // The status is advisory, so a value the SSP adds later must not fail the
    // quote.
    #[async_test_all]
    async fn an_unknown_attribution_status_still_parses() {
        let (client, _) =
            client_answering(&RECEIVE_QUOTE_RESPONSE.replace("ATTRIBUTED", "SOMETHING_NEW"));

        let quote = client
            .lightning_receive_quote(BitcoinNetwork::Regtest, 1, ReceiveAmountBasis::Net, None)
            .await
            .unwrap();

        assert_eq!(quote.attribution_status, SparkFeeAttributionStatus::Unknown);
    }

    #[async_test_all]
    async fn a_quote_that_is_not_hex_is_refused() {
        let (client, _) =
            client_answering(&RECEIVE_QUOTE_RESPONSE.replace("\"0801\"", "\"not hex\""));

        let err = client
            .lightning_receive_quote(BitcoinNetwork::Regtest, 1, ReceiveAmountBasis::Net, None)
            .await
            .unwrap_err();

        assert!(matches!(err, GraphQLError::Serialization(_)), "{err:?}");
    }
}
