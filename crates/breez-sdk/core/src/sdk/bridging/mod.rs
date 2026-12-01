//! Bridging: orders in which a payer on another chain or on Lightning pays a
//! recipient, with no funds moving through the SDK.

mod models;
mod orchestra;

pub use models::*;

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use platform_utils::tokio;

use breez_sdk_common::{
    breez_server::{BreezServer, PRODUCTION_BREEZSERVER_URL},
    buy::{
        cashapp::{CashAppProvider, cash_app_lightning_address},
        moonpay::{MoonpayProvider, USDC_SELL_CHAINS},
    },
    fiat::FiatService,
    input::{CrossChainAddressFamily, detect_address_family, validate_lightning_address_format},
    lnurl::pay::validate_user_input,
};

use crate::{
    BitcoinAddressDetails, BitcoinNetwork, BridgeFromCashAppRequest, BridgeFromCashAppResponse,
    BridgeToCashAppRequest, BridgeToCashAppResponse, CrossChainAcceptedAsset,
    CrossChainAddressDetails, CrossChainConfig, CrossChainProvider, CrossChainReceiveInfo,
    CrossChainRoutePair, DeliveryMethod, FeePolicy, InputType, LightningAddressDetails,
    SparkAddressDetails, SparkAsset,
    cross_chain::{
        BreezServerOrchestraConfigResolver, CachedFiatService, CrossChainContext,
        CrossChainFeeMode, CrossChainProviderContext, CrossChainReceivePrepared,
        CrossChainSendPrepared, CrossChainService, DEFAULT_FIAT_CACHE_TTL, DepositDestination,
        OrchestraQuoter, convert_destination_amount_to_sats_rounded_up, delivery_method_from_wire,
        delivery_method_to_wire, fetch_btc_usd_rate, is_usd_stable_asset,
        parse_rfc3339_to_unix_seconds, requested_token_amount, rescale_decimals,
    },
    error::SdkError,
    utils::time::now_secs,
};

use self::orchestra::{
    lightning_order_status_response, quote_status_response, to_bridge_route_pair,
};
use super::SdkInputParser;
use super::buy::check_moonpay_redirect_url;
use super::helpers::{partner_id, validate_breez_api_key};
use super::payments::receive::{
    quote_cross_chain_receive, resolve_cross_chain_receive_params, validate_receive_destination,
};
use super::payments::validation::{
    known_token_contracts, resolve_direct_overpay_amount, resolve_slippage_bps,
    validate_address_family_against_route, validate_amount,
    validate_recipient_not_contract_address, validate_refund_address,
};

/// The longest a Lightning bridge's quote submit may take, retries included.
/// The bridge works without it, so a slow provider doesn't hold up the payer.
const SUBMIT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest the order lookup after a failed submit may take.
const SUBMITTED_ORDER_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Creates bridges: orders that pay a recipient from another chain or over
/// Lightning, with no funds moving through the SDK. Get one with
/// [`new_bridging_client`], or from a connected SDK with
/// `get_bridging_client`. Only available on mainnet.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct BridgingClient {
    cross_chain_config: Option<CrossChainConfig>,
    cross_chain_context: CrossChainContext,
    quoter: Arc<OrchestraQuoter>,
    input_parser: Arc<SdkInputParser>,
    moonpay: Arc<MoonpayProvider>,
}

/// Builds a [`BridgingClient`] from an API key, with no seed or storage.
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn new_bridging_client(config: BridgingConfig) -> Result<Arc<BridgingClient>, SdkError> {
    validate_breez_api_key(&config.api_key)?;
    if let Some(proxy) = &config.proxy {
        proxy.validate()?;
    }
    if let Some(cross_chain_config) = &config.cross_chain_config {
        cross_chain_config.validate()?;
    }

    let user_agent = crate::default_user_agent();
    let transport_proxy = config.proxy.as_ref().map(platform_utils::ProxyConfig::from);
    let http_client =
        platform_utils::create_http_client_with_proxy(Some(&user_agent), transport_proxy.as_ref())
            .map_err(|e| {
                SdkError::InvalidInput(format!("Failed to build proxied HTTP client: {e}"))
            })?;
    let breez_server = Arc::new(
        BreezServer::new(
            PRODUCTION_BREEZSERVER_URL,
            Some(config.api_key.clone()),
            &user_agent,
            transport_proxy.as_ref(),
        )
        .map_err(|e| SdkError::Generic(e.to_string()))?,
    );
    // Lightning-address hosts are chosen by remote parties, so their lookups
    // ride a client that revalidates every redirect hop, as in the SDK.
    let lnurl_http_client: Arc<dyn platform_utils::HttpClient> =
        platform_utils::create_http_client_with_redirect_filter(
            Some(&user_agent),
            transport_proxy.as_ref(),
            breez_sdk_common::lnurl::security::lnurl_redirect_filter(),
        )
        .map_err(|e| SdkError::Generic(format!("Failed to build LNURL HTTP client: {e}")))?;
    let input_parser = Arc::new(SdkInputParser::new(
        breez_sdk_common::dns::Resolver::with_proxy(transport_proxy.as_ref())
            .map_err(|e| SdkError::Generic(format!("Failed to build DNS resolver: {e}")))?,
        lnurl_http_client,
        None,
    ));
    let fiat_service: Arc<dyn FiatService> = Arc::new(CachedFiatService::new(
        Arc::clone(&breez_server) as Arc<dyn FiatService>,
        DEFAULT_FIAT_CACHE_TTL,
    ));
    // With no wallet pubkey, the API key alone attributes a sale.
    let moonpay = Arc::new(MoonpayProvider::new(
        Arc::clone(&breez_server),
        Arc::clone(&http_client),
        String::new(),
    ));
    let quoter = Arc::new(OrchestraQuoter::new(
        Arc::new(BreezServerOrchestraConfigResolver::new(breez_server)),
        partner_id(&config.api_key),
        Arc::clone(&fiat_service),
        http_client,
    ));
    Ok(Arc::new(BridgingClient::new(
        config.cross_chain_config,
        quoter,
        fiat_service,
        input_parser,
        moonpay,
    )))
}

/// Settings for [`new_bridging_client`] with every optional field unset.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn default_bridging_config(api_key: String) -> BridgingConfig {
    BridgingConfig {
        api_key,
        proxy: None,
        cross_chain_config: None,
    }
}

impl BridgingClient {
    pub(crate) fn new(
        cross_chain_config: Option<CrossChainConfig>,
        quoter: Arc<OrchestraQuoter>,
        fiat_service: Arc<dyn FiatService>,
        input_parser: Arc<SdkInputParser>,
        moonpay: Arc<MoonpayProvider>,
    ) -> Self {
        let mut cross_chain_context = CrossChainContext::new(fiat_service);
        cross_chain_context.insert(
            CrossChainProvider::Orchestra,
            Arc::clone(&quoter) as Arc<dyn CrossChainService>,
        );
        Self {
            cross_chain_config,
            cross_chain_context,
            quoter,
            input_parser,
            moonpay,
        }
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
impl BridgingClient {
    /// Lists the routes that can pay `recipient`.
    pub async fn get_routes(
        &self,
        request: GetBridgeRoutesRequest,
    ) -> Result<GetBridgeRoutesResponse, SdkError> {
        let recipient = self.parse_recipient(&request.recipient).await?;
        let mut routes = match &recipient {
            BridgeRecipient::Spark(_) => {
                self.listed_routes(delivery_method_to_wire(DeliveryMethod::Spark), false)
                    .await?
            }
            BridgeRecipient::Lightning(_) => {
                self.listed_routes(delivery_method_to_wire(DeliveryMethod::Lightning), false)
                    .await?
            }
            BridgeRecipient::CrossChain(_) | BridgeRecipient::Bitcoin(_) => {
                self.routes_to_other_chain(&recipient).await?
            }
        };
        routes.retain(|route| route_pays(&recipient, route));
        let mut seen = HashSet::new();
        routes.retain(|route| seen.insert((route.source.clone(), route.destination.clone())));
        routes.sort_by(|a, b| route_order(a).cmp(&route_order(b)));
        if let BridgeRecipient::CrossChain(details) = &recipient {
            for route in &mut routes {
                route.requested_amount = requested_amount(route, details);
            }
        }
        Ok(GetBridgeRoutesResponse { routes })
    }

    /// Creates a bridge and returns what the payer pays. Once paid, the
    /// provider delivers to the recipient, or refunds `refund_address` if it
    /// can't. Track it with [`Self::get_bridge_status`].
    pub async fn create_bridge(
        &self,
        request: CreateBridgeRequest,
    ) -> Result<CreateBridgeResponse, SdkError> {
        self.create_bridge_with(request, LightningInvoice::Quote)
            .await
    }

    /// Reads a bridge's status from the provider.
    pub async fn get_bridge_status(
        &self,
        request: GetBridgeStatusRequest,
    ) -> Result<GetBridgeStatusResponse, SdkError> {
        if request.bridge_id.trim().is_empty() {
            return Err(SdkError::InvalidInput("Bridge id is empty".to_string()));
        }
        let status_token = request
            .status_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty());
        let bridge_id = request.bridge_id.trim();
        // An order id is a bridge funded over Lightning, whose order exists
        // before payment. Any other bridge is a quote, whose order usually
        // exists only once paid.
        if is_order_id(bridge_id) {
            let order = self
                .quoter
                .find_order_by_id(bridge_id, status_token)
                .await?;
            return Ok(lightning_order_status_response(order.as_ref(), now_secs()));
        }
        let order = match self.quoter.find_order(bridge_id, status_token).await? {
            Some(order) => Some(
                self.quoter
                    .reread_lightning_delivery(bridge_id, order)
                    .await,
            ),
            None => None,
        };
        Ok(quote_status_response(order.as_ref(), now_secs()))
    }

    /// Pays a recipient on another chain from Cash App. Takes a route for the
    /// address that the payer funds over Lightning, and returns the bridge
    /// with the Cash App link as its `payment_request`. The provider allows
    /// these payments 10% slippage when they execute. With fees excluded,
    /// `max_slippage_bps` bounds how far the quoted delivery may fall short of
    /// `amount` when the bridge is created.
    pub async fn bridge_from_cash_app(
        &self,
        request: CreateBridgeRequest,
    ) -> Result<CreateBridgeResponse, SdkError> {
        if delivery_method(&request.route.source) != Some(DeliveryMethod::Lightning) {
            return Err(SdkError::InvalidInput(
                "Cash App pays a recipient on another chain over Lightning".to_string(),
            ));
        }
        let mut response = self
            .create_bridge_with(request, LightningInvoice::CashApp)
            .await?;
        response.payment_request = CashAppProvider::build_url(&response.info.deposit_address);
        Ok(response)
    }

    /// Pays a Cash App user from another chain. The recipient is their
    /// username, as `$alice`, or their `alice@cash.app` Lightning address, as
    /// given to [`Self::get_routes`].
    pub async fn bridge_to_cash_app(
        &self,
        request: CreateBridgeRequest,
    ) -> Result<CreateBridgeResponse, SdkError> {
        let Some(address) = cash_app_lightning_address(request.recipient.trim()) else {
            return Err(SdkError::InvalidInput(format!(
                "{} is not a Cash App username",
                request.recipient
            )));
        };
        self.create_bridge(CreateBridgeRequest {
            recipient: address,
            ..request
        })
        .await
    }

    /// Builds a `MoonPay` URL where the user sells USDC from their own wallet
    /// for fiat. Once the sale is created, `MoonPay` opens `redirect_url` with
    /// the deposit address and amount, and the user's wallet completes the
    /// sale by sending the USDC there.
    pub async fn sell_usdc(&self, request: SellUsdcRequest) -> Result<SellUsdcResponse, SdkError> {
        let chain = request.chain.trim();
        let Some((_, currency_code, address_family)) = USDC_SELL_CHAINS
            .iter()
            .find(|(name, ..)| name.eq_ignore_ascii_case(chain))
        else {
            return Err(SdkError::InvalidInput(format!(
                "MoonPay doesn't sell USDC on {chain}. It does on: {}",
                USDC_SELL_CHAINS.map(|(name, ..)| name).join(", ")
            )));
        };
        check_moonpay_redirect_url(&request.redirect_url)?;
        if request.amount == Some(0) {
            return Err(SdkError::InvalidInput(
                "MoonPay requires a non-zero amount".to_string(),
            ));
        }
        let refund_address = unless_blank(request.refund_address.as_deref());
        if refund_address
            .is_some_and(|address| detect_address_family(address) != Some(*address_family))
        {
            return Err(SdkError::InvalidInput(format!(
                "The refund address is not an address on {chain}"
            )));
        }
        let fiat_currency = unless_blank(request.fiat_currency.as_deref())
            .unwrap_or("usd")
            .to_ascii_lowercase();
        if fiat_currency.len() != 3 || !fiat_currency.bytes().all(|b| b.is_ascii_lowercase()) {
            return Err(SdkError::InvalidInput(format!(
                "{fiat_currency} is not a currency code such as eur"
            )));
        }
        let client_ip = unless_blank(request.client_ip.as_deref())
            .map(|ip| {
                ip.parse::<IpAddr>()
                    .map_err(|e| SdkError::InvalidInput(format!("{ip} is not an IP address: {e}")))
            })
            .transpose()?;
        let url = self
            .moonpay
            .sell_usdc(
                currency_code,
                request.amount,
                refund_address,
                Some(&fiat_currency),
                &request.redirect_url,
                client_ip,
            )
            .await
            .map_err(|e| SdkError::Generic(format!("Failed to create sell USDC URL: {e}")))?;
        Ok(SellUsdcResponse { url })
    }
}

fn unless_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

impl BridgingClient {
    /// Bridges from Cash App over a `CrossChainRoutePair` route. A failure
    /// before the swap is refunded to `refund_address`, a Lightning address.
    pub(crate) async fn legacy_bridge_from_cash_app(
        &self,
        request: BridgeFromCashAppRequest,
        refund_address: Option<&str>,
    ) -> Result<BridgeFromCashAppResponse, SdkError> {
        validate_amount(Some(request.amount))?;

        let BridgeFromCashAppRequest {
            address,
            route,
            amount,
            fee_policy,
            max_slippage_bps,
        } = request;

        // A Boltz reverse swap needs the SDK online to claim before the
        // payer's HTLC settles, so it can't back a link someone else pays
        // later. Orchestra orders are submitless and deliver without the SDK.
        if !matches!(route.provider, CrossChainProvider::Orchestra) {
            return Err(SdkError::InvalidInput(
                "Bridging from Cash App is only supported on Orchestra routes".to_string(),
            ));
        }

        // Cash App funds the deposit over Lightning. Fail fast before quoting if
        // the route can't be funded that way. Rejecting an empty
        // `delivery_methods` stops a hand-built route from reaching
        // `prepare` and committing provider state it can't fund.
        if !route_supports_delivery_method(&route, DeliveryMethod::Lightning) {
            return Err(SdkError::InvalidInput(
                "The selected route can't be funded over Lightning".to_string(),
            ));
        }

        // Validate the recipient before creating the order, using the same guards
        // as the send path.
        let InputType::CrossChainAddress(recipient) = self.parse(&address).await? else {
            return Err(SdkError::InvalidInput(
                "Recipient must be a cross-chain (EVM/Solana/Tron) address".to_string(),
            ));
        };
        self.validate_cross_chain_recipient(&recipient, &route)
            .await?;

        let funded = self
            .quote_lightning_funded(
                &recipient.address,
                &route,
                amount,
                fee_policy,
                max_slippage_bps,
                LightningInvoice::CashApp,
                refund_address,
            )
            .await?;

        let url = CashAppProvider::build_url(&funded.deposit_target);

        bridge_from_cash_app_response(funded.prepared, url, funded.amount_sats)
    }

    /// Bridges to a Cash App user over a `CrossChainRoutePair` route.
    pub(crate) async fn legacy_bridge_to_cash_app(
        &self,
        request: BridgeToCashAppRequest,
    ) -> Result<BridgeToCashAppResponse, SdkError> {
        validate_amount(Some(request.amount))?;

        let BridgeToCashAppRequest {
            recipient,
            route,
            amount,
            fee_policy,
            refund_address,
            max_slippage_bps,
        } = request;

        // The provider pays out after the deposit lands, with no wallet
        // online, which only Orchestra supports.
        if !matches!(route.provider, CrossChainProvider::Orchestra) {
            return Err(SdkError::InvalidInput(
                "Bridging to Cash App is only supported on Orchestra routes".to_string(),
            ));
        }
        if !route_supports_delivery_method(&route, DeliveryMethod::Lightning) {
            return Err(SdkError::InvalidInput(
                "The selected route can't deliver over Lightning".to_string(),
            ));
        }

        let Some(address) = cash_app_lightning_address(recipient.trim()) else {
            return Err(SdkError::InvalidInput(format!(
                "{recipient} is not a Cash App username"
            )));
        };
        // Resolved before quoting so an unknown account fails before the payer
        // funds anything.
        let Ok(InputType::LightningAddress(recipient)) = self.parse(&address).await else {
            return Err(SdkError::InvalidInput(format!(
                "{recipient} is not a reachable Cash App account"
            )));
        };

        let refund = self
            .validate_refund_address(Some(&refund_address), &route)
            .await?;

        let prepared = self
            .quote_external_funded(
                &route,
                amount,
                SparkAsset::Bitcoin,
                DeliveryMethod::Lightning,
                &recipient.address,
                refund.as_deref(),
                fee_policy,
                max_slippage_bps,
            )
            .await?;
        check_lightning_address_accepts(&recipient, prepared.info.expected_received_amount)?;

        Ok(BridgeToCashAppResponse {
            payment_request: prepared.payment_request,
            info: prepared.info,
        })
    }

    async fn parse(&self, input: &str) -> Result<InputType, SdkError> {
        Ok(self.input_parser.parse(input).await?.into())
    }

    /// Parses who a bridge pays. Anything a bridge can't pay fails with
    /// `InvalidInput`.
    async fn parse_recipient(&self, input: &str) -> Result<BridgeRecipient, SdkError> {
        match self.parse(input).await? {
            InputType::SparkAddress(details) => {
                validate_spark_recipient(&details)?;
                Ok(BridgeRecipient::Spark(details))
            }
            InputType::LightningAddress(details) => Ok(BridgeRecipient::Lightning(details)),
            InputType::CrossChainAddress(details) => Ok(BridgeRecipient::CrossChain(details)),
            InputType::BitcoinAddress(details) => {
                validate_bitcoin_recipient(&details)?;
                Ok(BridgeRecipient::Bitcoin(details))
            }
            InputType::Bip21(bip21) => {
                let details = bip21
                    .payment_methods
                    .into_iter()
                    .find_map(|method| match method {
                        InputType::BitcoinAddress(details) => Some(details),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        SdkError::InvalidInput(
                            "A bridge can only pay the Bitcoin address of a BIP21 URI".to_string(),
                        )
                    })?;
                validate_bitcoin_recipient(&details)?;
                Ok(BridgeRecipient::Bitcoin(details))
            }
            _ => Err(SdkError::InvalidInput(
                "A bridge can only pay a Spark address, a Lightning address, a Bitcoin \
                 address, or an EVM/Solana/Tron/XRP/Zcash address"
                    .to_string(),
            )),
        }
    }

    async fn create_bridge_with(
        &self,
        request: CreateBridgeRequest,
        invoice: LightningInvoice,
    ) -> Result<CreateBridgeResponse, SdkError> {
        validate_amount(request.amount)?;
        if !matches!(request.route.provider, CrossChainProvider::Orchestra) {
            return Err(SdkError::InvalidInput(
                "Bridging is only supported on Orchestra routes".to_string(),
            ));
        }
        let recipient = self.parse_recipient(&request.recipient).await?;
        self.create_bridge_for(&recipient, request, invoice).await
    }

    /// Creates a bridge to a parsed `recipient`.
    async fn create_bridge_for(
        &self,
        recipient: &BridgeRecipient,
        request: CreateBridgeRequest,
        invoice: LightningInvoice,
    ) -> Result<CreateBridgeResponse, SdkError> {
        let CreateBridgeRequest {
            route,
            amount,
            refund_address,
            fee_policy,
            max_slippage_bps,
            ..
        } = request;
        if !route_pays(recipient, &route) {
            return Err(SdkError::InvalidInput(
                "The route doesn't pay this recipient".to_string(),
            ));
        }
        let amount = resolve_amount(recipient, &route, amount, fee_policy)?;
        self.validate_recipient(recipient, &route, refund_address.as_deref())
            .await?;
        // The payment request is built from the route's sides, so they must be
        // the provider's, not a hand-built or stale copy.
        let listed = self.listed_routes(&route.destination.chain, false).await?;
        if !is_listed(&listed, &route) {
            return Err(SdkError::InvalidInput(
                "The provider doesn't serve this route".to_string(),
            ));
        }

        match recipient {
            BridgeRecipient::CrossChain(CrossChainAddressDetails { address, .. })
            | BridgeRecipient::Bitcoin(BitcoinAddressDetails { address, .. }) => {
                self.create_bridge_to_other_chain(
                    address,
                    &route,
                    amount,
                    refund_address.as_deref(),
                    fee_policy,
                    max_slippage_bps,
                    invoice,
                )
                .await
            }
            BridgeRecipient::Spark(details) => {
                let destination = spark_asset(&route.destination);
                let source = external_pair(
                    &route,
                    &route.source,
                    Some((destination.clone(), DeliveryMethod::Spark)),
                );
                let refund = self
                    .validate_refund_address(refund_address.as_deref(), &source)
                    .await?;
                let prepared = self
                    .quote_external_funded(
                        &source,
                        source_units(&route, amount)?,
                        destination,
                        DeliveryMethod::Spark,
                        &details.address,
                        refund.as_deref(),
                        fee_policy,
                        max_slippage_bps,
                    )
                    .await?;
                Ok(create_bridge_response(prepared))
            }
            BridgeRecipient::Lightning(details) => {
                let source = external_pair(
                    &route,
                    &route.source,
                    Some((SparkAsset::Bitcoin, DeliveryMethod::Lightning)),
                );
                let refund = self
                    .validate_refund_address(refund_address.as_deref(), &source)
                    .await?;
                let prepared = self
                    .quote_external_funded(
                        &source,
                        amount,
                        SparkAsset::Bitcoin,
                        DeliveryMethod::Lightning,
                        &details.address,
                        refund.as_deref(),
                        fee_policy,
                        max_slippage_bps,
                    )
                    .await?;
                check_lightning_address_accepts(details, prepared.info.expected_received_amount)?;
                Ok(create_bridge_response(prepared))
            }
        }
    }

    /// Checks that `recipient` can be paid over `route`, before anything is
    /// quoted.
    async fn validate_recipient(
        &self,
        recipient: &BridgeRecipient,
        route: &BridgeRoutePair,
        refund_address: Option<&str>,
    ) -> Result<(), SdkError> {
        match recipient {
            BridgeRecipient::Spark(details) => validate_spark_recipient(details),
            BridgeRecipient::Bitcoin(details) => validate_bitcoin_recipient(details),
            BridgeRecipient::CrossChain(details) => {
                self.validate_cross_chain_recipient(
                    details,
                    &external_pair(route, &route.destination, None),
                )
                .await
            }
            // Orchestra only pays out over Lightning with a refund address.
            BridgeRecipient::Lightning(_) if refund_address.is_none() => {
                Err(SdkError::InvalidInput(
                    "A refund address is required to pay a Lightning address".to_string(),
                ))
            }
            BridgeRecipient::Lightning(_) => Ok(()),
        }
    }

    fn default_slippage_bps(&self) -> Option<u32> {
        self.cross_chain_config
            .as_ref()
            .and_then(|c| c.default_slippage_bps)
    }

    fn default_target_overpay_bps(&self) -> Option<u32> {
        self.cross_chain_config
            .as_ref()
            .and_then(|c| c.default_target_overpay_bps)
    }

    /// Checks a recipient on another chain against `route`, and that it isn't
    /// a token contract, which can never pass funds on.
    async fn validate_cross_chain_recipient(
        &self,
        recipient: &CrossChainAddressDetails,
        route: &CrossChainRoutePair,
    ) -> Result<(), SdkError> {
        let recipient_family: CrossChainAddressFamily = recipient.address_family.into();
        validate_address_family_against_route(recipient_family, route)?;
        let known_contracts = known_token_contracts(
            &self.cross_chain_context,
            &recipient.address,
            recipient_family,
            route,
        )
        .await;
        validate_recipient_not_contract_address(
            &recipient.address,
            recipient_family,
            &known_contracts,
        )
    }

    /// Parses the payer's refund address, when given, and checks it against
    /// the source `route`.
    async fn validate_refund_address(
        &self,
        refund_address: Option<&str>,
        route: &CrossChainRoutePair,
    ) -> Result<Option<String>, SdkError> {
        validate_refund_address(
            &self.cross_chain_context,
            &self.input_parser,
            refund_address,
            route,
        )
        .await
    }

    /// Quotes an order the payer funds over Lightning, delivering `amount` of
    /// `route`'s asset to `recipient_address`, with an `invoice` of that kind.
    /// A failure before the swap is refunded to `refund_address`, which must
    /// be one [`Self::lightning_refund_address`] accepts.
    #[allow(clippy::too_many_arguments)]
    async fn quote_lightning_funded(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        fee_policy: Option<FeePolicy>,
        max_slippage_bps: Option<u32>,
        invoice: LightningInvoice,
        refund_address: Option<&str>,
    ) -> Result<LightningFunded, SdkError> {
        let slippage_bps = resolve_slippage_bps(max_slippage_bps, self.default_slippage_bps())?;
        let refund = self.lightning_refund_address(refund_address).await?;
        let refund_address = refund.as_ref().map(|r| r.address.as_str());

        // A stablecoin `amount` is in the destination's base units (the
        // route's `decimals`), the USD value at parity, and goes to sats at the
        // live rate, rounded up. Any other `amount` is already in sats.
        let source_sats = if amount_side(&route.asset) == BridgeAmountSide::Destination {
            let btc_usd =
                fetch_btc_usd_rate(self.cross_chain_context.fiat_service().as_ref()).await?;
            convert_destination_amount_to_sats_rounded_up(amount, btc_usd, route.decimals.into())?
        } else {
            amount
        };
        if source_sats == 0 {
            return Err(SdkError::InvalidInput(
                "Amount is too small to fund over Lightning".to_string(),
            ));
        }

        // Match the send path: on `FeesExcluded` pad the source so the recipient
        // lands at or above target despite provider slippage. The pad comes from
        // config (no per-request override on a Lightning-funded bridge). A route
        // that only moves BTC has no price to slip, and its fees are sized
        // exactly, so it takes none.
        let fee_policy = fee_policy.unwrap_or_default();
        let overpay_bps = crate::cross_chain::resolve_target_overpay_bps(
            None,
            self.default_target_overpay_bps(),
        )?;
        let overpay_bps = if route.asset.eq_ignore_ascii_case("BTC") {
            0
        } else {
            overpay_bps
        };
        let source_sats = resolve_direct_overpay_amount(source_sats, fee_policy, overpay_bps);

        let (mut prepared, order_id) = match invoice {
            LightningInvoice::Quote => {
                let prepared = self
                    .quoter
                    .quote_send(
                        recipient_address,
                        route,
                        source_sats,
                        DeliveryMethod::Lightning,
                        None,
                        slippage_bps,
                        fee_policy.into(),
                        refund_address,
                    )
                    .await?;
                (prepared, None)
            }
            LightningInvoice::CashApp => {
                let order = self
                    .quoter
                    .prepare_onramp_send(
                        recipient_address,
                        route,
                        source_sats,
                        slippage_bps,
                        fee_policy.into(),
                        refund_address,
                    )
                    .await?;
                (order.prepared, Some(order.order_id))
            }
        };

        let checked = match check_refund_outlives(refund.as_ref(), &prepared.expires_at) {
            Ok(()) => self.check_lightning_funded(&prepared).await,
            Err(e) => Err(e),
        };
        let (deposit_target, amount_sats) = checked.inspect_err(|e| {
            // The order exists and expires unpaid, but support may ask for it.
            if let Some(order_id) = &order_id {
                tracing::warn!("Bridging: discarding order {order_id}: {e}");
            }
        })?;
        let order_id = match order_id {
            Some(order_id) => Some(order_id),
            None => self.submit_lightning_quote(&mut prepared).await,
        };

        Ok(LightningFunded {
            prepared,
            deposit_target,
            amount_sats,
            order_id,
        })
    }

    /// The BOLT11 the payer funds and its amount in sats, checked against the
    /// quote before the payer is sent to it.
    async fn check_lightning_funded(
        &self,
        prepared: &CrossChainSendPrepared,
    ) -> Result<(String, u64), SdkError> {
        let amount_sats = u64::try_from(prepared.amount_in).map_err(|_| {
            SdkError::Generic(format!(
                "Deposit amount {} sats exceeds u64::MAX",
                prepared.amount_in
            ))
        })?;
        // The payer funds the provider's invoice directly, and the provider
        // delivers once it is paid: there is no Spark transfer to make.
        let deposit_target = deposit_target(&prepared.provider_context);
        let parsed_target = self.parse(&deposit_target).await;
        check_deposit_target(&parsed_target, amount_sats)?;
        Ok((deposit_target, amount_sats))
    }

    /// Submits the quote behind `prepared`, so the provider watches its
    /// invoice and creates its order before payment. Returns the order, and
    /// puts the read token the bridge's status is read with in `prepared`.
    /// Without an order the bridge stays the quote.
    async fn submit_lightning_quote(
        &self,
        prepared: &mut CrossChainSendPrepared,
    ) -> Option<String> {
        let CrossChainProviderContext::Orchestra { quote_id, .. } = &prepared.provider_context
        else {
            return None;
        };
        let error = match self.quoter.submit_quote(quote_id, SUBMIT_TIMEOUT).await {
            Ok(response) => {
                prepared.quote_read_token = response.read_token.map(|t| t.0);
                return Some(response.order_id);
            }
            Err(e) => e,
        };
        // A submit whose answer was lost can still have created the order.
        let lookup = tokio::time::timeout(
            SUBMITTED_ORDER_LOOKUP_TIMEOUT,
            self.quoter
                .find_order(quote_id, prepared.quote_read_token.as_deref()),
        )
        .await;
        // The quote's read token may not read the order, and its status read
        // can leave out the order's source chain, so the status of a bridge
        // whose submit failed comes from the explorer.
        prepared.quote_read_token = None;
        match lookup {
            Ok(Ok(Some(order))) => {
                tracing::warn!(
                    "Bridging: submitting quote {quote_id} failed, but it has order {}: {error}",
                    order.id
                );
                Some(order.id)
            }
            Ok(Ok(None)) => {
                tracing::warn!(
                    "Bridging: submitting quote {quote_id} failed, tracking the quote: {error}"
                );
                None
            }
            Ok(Err(lookup_error)) => {
                tracing::warn!(
                    "Bridging: submitting quote {quote_id} failed, and so did finding its order, tracking the quote: {error}, {lookup_error}"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    "Bridging: submitting quote {quote_id} failed, and finding its order timed out, tracking the quote: {error}"
                );
                None
            }
        }
    }

    /// The refund destination a Lightning-funded order takes for
    /// `refund_address`: a Lightning address, a `$cashtag` as its Cash App
    /// Lightning address, or an unexpired amountless mainnet BOLT11. Anything
    /// else fails with `InvalidInput`.
    async fn lightning_refund_address(
        &self,
        refund_address: Option<&str>,
    ) -> Result<Option<LightningRefund>, SdkError> {
        let Some(input) = refund_address.map(str::trim).filter(|a| !a.is_empty()) else {
            return Ok(None);
        };
        let parsed = if input.starts_with('$') || validate_lightning_address_format(input) {
            None
        } else {
            self.parse(input).await.ok()
        };
        accepted_lightning_refund(input, parsed.as_ref(), now_secs())
            .map(Some)
            .ok_or_else(|| {
                SdkError::InvalidInput(
                    "A Lightning refund address must be a Lightning address, a $cashtag or an \
                     unexpired amountless mainnet BOLT11 invoice"
                        .to_string(),
                )
            })
    }

    /// Quotes an order the payer funds with a deposit on `route`'s chain,
    /// delivering `destination` to `recipient` over `delivery_method`.
    #[allow(clippy::too_many_arguments)]
    async fn quote_external_funded(
        &self,
        route: &CrossChainRoutePair,
        amount: u128,
        destination: SparkAsset,
        delivery_method: DeliveryMethod,
        recipient: &str,
        refund_address: Option<&str>,
        fee_policy: Option<FeePolicy>,
        max_slippage_bps: Option<u32>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        let params = resolve_cross_chain_receive_params(
            &self.cross_chain_context,
            self.cross_chain_config.as_ref(),
            route,
            amount,
            delivery_method,
            fee_policy.map(Into::into),
            max_slippage_bps,
            None,
        )?;
        let destination = validate_receive_destination(route, destination)?;
        quote_cross_chain_receive(
            &self.cross_chain_context,
            route,
            amount,
            &destination,
            &params,
            recipient,
            refund_address,
        )
        .await
    }

    /// Creates a bridge to `recipient_address` on another chain, funded over
    /// Lightning or by a stablecoin deposit, as `route` says.
    #[allow(clippy::too_many_arguments)]
    async fn create_bridge_to_other_chain(
        &self,
        recipient_address: &str,
        route: &BridgeRoutePair,
        amount: u128,
        refund_address: Option<&str>,
        fee_policy: Option<FeePolicy>,
        max_slippage_bps: Option<u32>,
        invoice: LightningInvoice,
    ) -> Result<CreateBridgeResponse, SdkError> {
        if delivery_method(&route.source) == Some(DeliveryMethod::Lightning) {
            let destination = external_pair(
                route,
                &route.destination,
                Some((SparkAsset::Bitcoin, DeliveryMethod::Lightning)),
            );
            let funded = self
                .quote_lightning_funded(
                    recipient_address,
                    &destination,
                    amount,
                    fee_policy,
                    max_slippage_bps,
                    invoice,
                    refund_address,
                )
                .await?;
            return lightning_funded_bridge_response(funded);
        }

        let source = external_pair(route, &route.source, None);
        let refund = self
            .validate_refund_address(refund_address, &source)
            .await?;
        let prepared = self
            .quote_chain_to_chain(
                route,
                &source,
                amount,
                recipient_address,
                refund.as_deref(),
                fee_policy,
                max_slippage_bps,
            )
            .await?;
        Ok(create_bridge_response(prepared))
    }

    /// Quotes an order the payer funds with a stablecoin deposit on
    /// `source`'s chain, delivering `route`'s destination stablecoin to
    /// `recipient`. `amount` is in destination units.
    #[allow(clippy::too_many_arguments)]
    async fn quote_chain_to_chain(
        &self,
        route: &BridgeRoutePair,
        source: &CrossChainRoutePair,
        amount: u128,
        recipient: &str,
        refund_address: Option<&str>,
        fee_policy: Option<FeePolicy>,
        max_slippage_bps: Option<u32>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        let slippage_bps = resolve_slippage_bps(max_slippage_bps, self.default_slippage_bps())?;
        let overpay_bps = crate::cross_chain::resolve_target_overpay_bps(
            None,
            self.default_target_overpay_bps(),
        )?;
        let fee_mode: CrossChainFeeMode = fee_policy.unwrap_or_default().into();
        // Fees included, `amount` is the deposit, at parity in the source asset.
        let provider_amount = match fee_mode {
            CrossChainFeeMode::FeesExcluded => amount,
            CrossChainFeeMode::FeesIncluded => source_units(route, amount)?,
        };
        if provider_amount == 0 {
            return Err(SdkError::InvalidInput(
                "Amount is too small for this route".to_string(),
            ));
        }
        let destination = DepositDestination {
            chain: route.destination.chain.clone(),
            asset: route.destination.asset.clone(),
            decimals: route.destination.decimals.into(),
            token_identifier: None,
        };
        let quote = self
            .quoter
            .quote_deposit(
                source,
                &destination,
                route.limits.as_ref(),
                recipient,
                provider_amount,
                slippage_bps,
                fee_mode,
                overpay_bps,
                refund_address,
            )
            .await?;
        Ok(quote.prepared)
    }

    /// The routes the provider serves out of `chain` when `is_send`, into it
    /// otherwise.
    async fn listed_routes(
        &self,
        chain: &str,
        is_send: bool,
    ) -> Result<Vec<BridgeRoutePair>, SdkError> {
        let routes = self.quoter.route_listing(chain, is_send).await?;
        Ok(routes.iter().map(to_bridge_route_pair).collect())
    }

    /// Routes to a recipient on another chain: funded over Lightning, or by a
    /// deposit into one of the chains Lightning-funded routes reach.
    async fn routes_to_other_chain(
        &self,
        recipient: &BridgeRecipient,
    ) -> Result<Vec<BridgeRoutePair>, SdkError> {
        let mut routes = self
            .listed_routes(delivery_method_to_wire(DeliveryMethod::Lightning), true)
            .await?;
        routes.retain(|route| route_pays(recipient, route));
        let mut chains: Vec<String> = routes.iter().map(|r| r.destination.chain.clone()).collect();
        chains.sort();
        chains.dedup();
        let listings =
            futures::future::join_all(chains.iter().map(|chain| self.listed_routes(chain, false)))
                .await;
        for (chain, listing) in chains.iter().zip(listings) {
            match listing {
                Ok(listed) => routes.extend(listed),
                Err(e) => tracing::warn!("Bridging: listing the routes into {chain} failed: {e}"),
            }
        }
        Ok(routes)
    }
}

/// Who a bridge pays.
#[derive(Debug, Clone)]
enum BridgeRecipient {
    /// Paid in Bitcoin or a Spark token.
    Spark(SparkAddressDetails),
    /// Paid in Bitcoin over Lightning.
    Lightning(LightningAddressDetails),
    /// Paid in a USD stablecoin, or the chain's native coin.
    CrossChain(CrossChainAddressDetails),
    /// Paid in Bitcoin on-chain.
    Bitcoin(BitcoinAddressDetails),
}

/// The order routes are listed in: by what the payer pays, then stablecoin
/// destinations ahead of native coins, then by what the recipient receives.
fn route_order(route: &BridgeRoutePair) -> (&str, &str, bool, &str, &str) {
    (
        &route.source.asset,
        &route.source.chain,
        is_native_coin(&route.destination),
        &route.destination.asset,
        &route.destination.chain,
    )
}

/// Whether `route` pays `recipient`. A Spark or Lightning recipient is paid
/// from a stablecoin deposit on another chain. A recipient on another chain
/// is paid a stablecoin from one too, or over Lightning, and only Lightning
/// pays a native coin or Bitcoin on-chain.
fn route_pays(recipient: &BridgeRecipient, route: &BridgeRoutePair) -> bool {
    let (source, destination) = (&route.source, &route.destination);
    match recipient {
        BridgeRecipient::Spark(_) => {
            is_deposit(source)
                && delivery_method(destination) == Some(DeliveryMethod::Spark)
                && (is_bitcoin(destination)
                    || (destination.contract_address.is_some()
                        && is_usd_stable_asset(&destination.asset)))
        }
        BridgeRecipient::Lightning(_) => {
            is_deposit(source) && delivery_method(destination) == Some(DeliveryMethod::Lightning)
        }
        BridgeRecipient::CrossChain(details) => {
            let funded = delivery_method(source) == Some(DeliveryMethod::Lightning)
                || (is_deposit(source) && !is_native_coin(destination));
            funded && pays_address(destination, details)
        }
        BridgeRecipient::Bitcoin(_) => {
            delivery_method(source) == Some(DeliveryMethod::Lightning)
                && delivery_method(destination) == Some(DeliveryMethod::Bitcoin)
                && is_bitcoin(destination)
        }
    }
}

/// The side whose base units a bridge's `amount` is in, for a route paying
/// `destination_asset`: the recipient's when it is a USD stablecoin, the
/// payer's otherwise.
pub(super) fn amount_side(destination_asset: &str) -> BridgeAmountSide {
    if is_usd_stable_asset(destination_asset) {
        BridgeAmountSide::Destination
    } else {
        BridgeAmountSide::Source
    }
}

/// Whether `listed` has a route with `route`'s sides.
fn is_listed(listed: &[BridgeRoutePair], route: &BridgeRoutePair) -> bool {
    listed
        .iter()
        .any(|r| r.source == route.source && r.destination == route.destination)
}

/// The amount `recipient`'s URI requests in `route`'s amount units, when the
/// route pays the stablecoin the URI names. A native coin is paid in source
/// units, which a requested amount can't be converted to.
fn requested_amount(route: &BridgeRoutePair, recipient: &CrossChainAddressDetails) -> Option<u128> {
    if route.amount_side != BridgeAmountSide::Destination {
        return None;
    }
    let destination = &route.destination;
    requested_token_amount(
        recipient,
        destination.contract_address.as_deref(),
        destination.chain_id.as_deref(),
        destination.decimals,
    )
}

/// The amount a bridge pays: `amount`, or else the amount `recipient`'s URI
/// requests on `route`, which fees are added on top of.
fn resolve_amount(
    recipient: &BridgeRecipient,
    route: &BridgeRoutePair,
    amount: Option<u128>,
    fee_policy: Option<FeePolicy>,
) -> Result<u128, SdkError> {
    if let Some(amount) = amount {
        return Ok(amount);
    }
    let requested = if let BridgeRecipient::CrossChain(details) = recipient {
        requested_amount(route, details)
    } else {
        None
    };
    let Some(requested) = requested else {
        return Err(SdkError::InvalidInput(
            "Amount is required: the recipient requests none on this route".to_string(),
        ));
    };
    if matches!(fee_policy, Some(FeePolicy::FeesIncluded)) {
        return Err(SdkError::InvalidInput(
            "FeesIncluded is not compatible with the amount the recipient requests. \
             Set an amount to include the fees."
                .to_string(),
        ));
    }
    validate_amount(Some(requested))?;
    Ok(requested)
}

/// The delivery method `side` is on, or `None` for another chain. Lightning
/// only carries Bitcoin, while Spark also carries tokens.
fn delivery_method(side: &BridgeRoutePairSide) -> Option<DeliveryMethod> {
    delivery_method_from_wire(&side.chain)
}

fn is_bitcoin(side: &BridgeRoutePairSide) -> bool {
    side.asset.eq_ignore_ascii_case("BTC")
}

/// A stablecoin on another chain whose token contract names its address
/// family, so a refund address can be checked against it.
fn is_deposit(side: &BridgeRoutePairSide) -> bool {
    delivery_method(side).is_none()
        && is_usd_stable_asset(&side.asset)
        && side
            .contract_address
            .as_deref()
            .and_then(detect_address_family)
            .is_some()
}

/// A chain's own coin, on a chain other than Spark, Lightning and Bitcoin.
fn is_native_coin(side: &BridgeRoutePairSide) -> bool {
    delivery_method(side).is_none()
        && side.contract_address.is_none()
        && !is_usd_stable_asset(&side.asset)
}

/// Whether `side` delivers a stablecoin or native coin `recipient` can hold:
/// on a chain of its address family, and the token and chain it names, if
/// any.
fn pays_address(side: &BridgeRoutePairSide, recipient: &CrossChainAddressDetails) -> bool {
    let family: CrossChainAddressFamily = recipient.address_family.into();
    let on_family = (is_usd_stable_asset(&side.asset) || is_native_coin(side))
        && CrossChainAddressFamily::of_route(
            &side.chain,
            side.chain_id.as_deref(),
            side.contract_address.as_deref(),
        ) == Some(family);
    delivery_method(side).is_none()
        && on_family
        && recipient.contract_address.as_deref().is_none_or(|wanted| {
            side.contract_address
                .as_deref()
                .is_some_and(|contract| family.addresses_equal(contract, wanted))
        })
        && recipient.chain_id.is_none_or(|wanted| {
            side.chain_id
                .as_deref()
                .and_then(|id| id.parse::<u64>().ok())
                == Some(wanted)
        })
}

/// The Spark asset a route pays a Spark recipient.
fn spark_asset(side: &BridgeRoutePairSide) -> SparkAsset {
    match &side.contract_address {
        Some(token_identifier) if !is_bitcoin(side) => SparkAsset::Token {
            token_identifier: token_identifier.clone(),
        },
        _ => SparkAsset::Bitcoin,
    }
}

/// `amount` in source units. A stablecoin destination is rescaled at parity,
/// and any other amount is already in source units.
fn source_units(route: &BridgeRoutePair, amount: u128) -> Result<u128, SdkError> {
    if amount_side(&route.destination.asset) == BridgeAmountSide::Source {
        return Ok(amount);
    }
    rescale_decimals(
        amount,
        route.destination.decimals.into(),
        route.source.decimals.into(),
    )
}

/// `side` as the external side of a [`CrossChainRoutePair`], for the quoting
/// and checks written against one. `local` is the Spark asset the route moves
/// and the rail it moves on.
fn external_pair(
    route: &BridgeRoutePair,
    side: &BridgeRoutePairSide,
    local: Option<(SparkAsset, DeliveryMethod)>,
) -> CrossChainRoutePair {
    let (accepted_assets, delivery_methods) = match local {
        Some((asset, delivery_method)) => (
            vec![CrossChainAcceptedAsset {
                asset,
                limits: route.limits.clone(),
            }],
            vec![delivery_method],
        ),
        None => (Vec::new(), Vec::new()),
    };
    CrossChainRoutePair {
        provider: route.provider,
        chain: side.chain.clone(),
        chain_id: side.chain_id.clone(),
        asset: side.asset.clone(),
        contract_address: side.contract_address.clone(),
        decimals: side.decimals,
        exact_out_eligible: false,
        accepted_assets,
        delivery_methods,
        requested_amount: None,
    }
}

/// Rejects a Bitcoin address on a network other than mainnet.
fn validate_bitcoin_recipient(details: &BitcoinAddressDetails) -> Result<(), SdkError> {
    if details.network != BitcoinNetwork::Bitcoin {
        return Err(SdkError::InvalidInput(
            "The Bitcoin address is not a mainnet address".to_string(),
        ));
    }
    Ok(())
}

/// Rejects a Spark address on a network other than mainnet.
fn validate_spark_recipient(details: &crate::SparkAddressDetails) -> Result<(), SdkError> {
    if details.network != BitcoinNetwork::Bitcoin {
        return Err(SdkError::InvalidInput(
            "The Spark address is not a mainnet address".to_string(),
        ));
    }
    Ok(())
}

/// Checks the Lightning address accepts `expected_sats`, the amount the
/// provider will pay it.
fn check_lightning_address_accepts(
    recipient: &LightningAddressDetails,
    expected_sats: u128,
) -> Result<(), SdkError> {
    let amount_msat = u64::try_from(expected_sats)
        .ok()
        .and_then(|sats| sats.checked_mul(1000))
        .ok_or_else(|| SdkError::InvalidInput("Amount is too large".to_string()))?;
    validate_user_input(amount_msat, &None, &recipient.pay_request.clone().into())
        .map_err(|e| SdkError::InvalidInput(e.to_string()))
}

fn create_bridge_response(prepared: CrossChainReceivePrepared) -> CreateBridgeResponse {
    CreateBridgeResponse {
        bridge_id: prepared.info.quote_id.clone(),
        status_token: prepared.quote_read_token,
        payment_request: prepared.payment_request,
        info: prepared.info,
    }
}

/// The response for a bridge the payer funds over Lightning: the deposit is
/// the provider's BOLT11 for `amount_sats`, and the recipient receives the
/// route's destination asset. The bridge is the order when there is one,
/// otherwise the quote.
fn lightning_funded_bridge_response(
    funded: LightningFunded,
) -> Result<CreateBridgeResponse, SdkError> {
    let LightningFunded {
        prepared,
        deposit_target,
        amount_sats,
        order_id,
    } = funded;
    let CrossChainProviderContext::Orchestra { quote_id, .. } = prepared.provider_context else {
        return Err(SdkError::Generic(
            "Bridging is only supported on Orchestra routes".to_string(),
        ));
    };
    Ok(CreateBridgeResponse {
        bridge_id: order_id.unwrap_or_else(|| quote_id.clone()),
        status_token: prepared.quote_read_token,
        payment_request: deposit_target.clone(),
        info: CrossChainReceiveInfo {
            quote_id,
            deposit_address: deposit_target,
            deposit_amount: u128::from(amount_sats),
            expected_received_amount: prepared.estimated_out,
            destination_asset: prepared.pair.asset,
            token_identifier: None,
            service_fee_amount: prepared.service_fee_amount,
            service_fee_asset: prepared.service_fee_asset,
            service_fee_asset_decimals: prepared.service_fee_asset_decimals,
            expires_at: parse_rfc3339_to_unix_seconds(&prepared.expires_at)?,
        },
    })
}

/// Where a bridge the payer funds over Lightning gets its invoice.
#[derive(Debug, Clone, Copy)]
enum LightningInvoice {
    /// A quote's invoice.
    Quote,
    /// An onramp order's invoice.
    CashApp,
}

/// A bridge the payer funds over Lightning, before it is reported.
struct LightningFunded {
    prepared: CrossChainSendPrepared,
    /// The BOLT11 invoice the payer pays.
    deposit_target: String,
    amount_sats: u64,
    /// The order, created before payment by `/onramp` or by submitting the
    /// quote.
    order_id: Option<String>,
}

/// Where a Lightning-funded bridge refunds a failure before the swap.
#[derive(Debug, PartialEq)]
struct LightningRefund {
    address: String,
    /// When the refund can no longer be paid, for an invoice.
    expires_at: Option<u64>,
}

/// What [`BridgingClient::lightning_refund_address`] accepts for `input`,
/// which parsed as `parsed` when it is neither a cashtag nor a Lightning
/// address.
fn accepted_lightning_refund(
    input: &str,
    parsed: Option<&InputType>,
    now: u64,
) -> Option<LightningRefund> {
    let address = |address: String| LightningRefund {
        address,
        expires_at: None,
    };
    if input.starts_with('$') {
        return cash_app_lightning_address(input).map(address);
    }
    if validate_lightning_address_format(input) {
        return Some(address(input.to_string()));
    }
    match parsed {
        // Orchestra refuses an invoice with an amount: the refund sets it.
        Some(InputType::Bolt11Invoice(details))
            if details.network == BitcoinNetwork::Bitcoin
                && details.amount_msat.is_none()
                && details.timestamp.saturating_add(details.expiry) > now =>
        {
            Some(LightningRefund {
                address: details.invoice.bolt11.clone(),
                expires_at: Some(details.timestamp.saturating_add(details.expiry)),
            })
        }
        _ => None,
    }
}

/// Errors if `refund` is an invoice that expires before the bridge, which
/// can be paid until `bridge_expires_at`: a failure after a late payment
/// could not be refunded.
fn check_refund_outlives(
    refund: Option<&LightningRefund>,
    bridge_expires_at: &str,
) -> Result<(), SdkError> {
    let Some(refund_expires_at) = refund.and_then(|r| r.expires_at) else {
        return Ok(());
    };
    if refund_expires_at < parse_rfc3339_to_unix_seconds(bridge_expires_at)? {
        return Err(SdkError::InvalidInput(
            "The refund invoice expires before the bridge does".to_string(),
        ));
    }
    Ok(())
}

/// Whether a bridge id names an order rather than a quote. Orchestra's API
/// documents order ids as `ord_...` (`GET /v1/explorer/operations/{id}`), and
/// its quote ids start with `q_`.
fn is_order_id(bridge_id: &str) -> bool {
    bridge_id.starts_with("ord_")
}

/// Whether `route` advertises `required` as a fundable delivery method. An
/// empty `delivery_methods` (e.g. a hand-built route) matches nothing and is
/// rejected.
fn route_supports_delivery_method(route: &CrossChainRoutePair, required: DeliveryMethod) -> bool {
    route.delivery_methods.contains(&required)
}

/// Verifies the provider's deposit `target` is a BOLT11 invoice requesting
/// exactly `expected_sats`, the Lightning payment request the payer funds. A
/// wrong type, wrong amount, or unparseable target indicates a provider bug.
pub(super) fn check_deposit_target(
    parsed_target: &Result<InputType, SdkError>,
    expected_sats: u64,
) -> Result<(), SdkError> {
    let Ok(InputType::Bolt11Invoice(details)) = parsed_target else {
        return Err(SdkError::Generic(
            "The provider returned a deposit target that is not a valid Lightning \
             payment request"
                .to_string(),
        ));
    };
    // The invoice must request the quoted deposit: a mismatch would have the
    // payer fund the wrong amount.
    if details.amount_msat.map(u128::from) != Some(u128::from(expected_sats) * 1000) {
        return Err(SdkError::Generic(format!(
            "The provider's deposit invoice does not request the quoted \
             {expected_sats} sats"
        )));
    }
    Ok(())
}

/// The BOLT11 an external payer funds, read from the provider context
/// (Orchestra `deposit_address` or Boltz `invoice`).
fn deposit_target(context: &CrossChainProviderContext) -> String {
    match context {
        CrossChainProviderContext::Orchestra {
            deposit_address, ..
        } => deposit_address.clone(),
        CrossChainProviderContext::Boltz { invoice, .. } => invoice.clone(),
    }
}

/// Maps a [`CrossChainSendPrepared`] + funding `url` to a
/// [`BridgeFromCashAppResponse`].
///
/// `estimated_out` is in the destination `asset`'s base units. The fee mirrors
/// the cross-chain send response: `service_fee_amount` in `service_fee_asset`
/// base units, where `None` means sats (Boltz denominates its fee in sats;
/// Orchestra in the stablecoin).
fn bridge_from_cash_app_response(
    prepared: CrossChainSendPrepared,
    url: String,
    amount_sats: u64,
) -> Result<BridgeFromCashAppResponse, SdkError> {
    Ok(BridgeFromCashAppResponse {
        url,
        amount_sats,
        estimated_out: prepared.estimated_out,
        asset: prepared.pair.asset,
        service_fee_amount: prepared.service_fee_amount,
        service_fee_asset: prepared.service_fee_asset,
        service_fee_asset_decimals: prepared.service_fee_asset_decimals,
        expires_at: parse_rfc3339_to_unix_seconds(&prepared.expires_at)?,
    })
}

#[cfg(test)]
mod tests;
