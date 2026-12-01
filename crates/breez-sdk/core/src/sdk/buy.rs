use bitcoin::secp256k1::rand::{Rng, thread_rng};
use breez_sdk_common::buy::{
    cashapp::CashAppProvider,
    moonpay::{CURRENCY_USDC_SOLANA, USDC_PRECISION},
    mtpelerin::{MtPelerinProvider, WidgetAmount},
};
use tracing::warn;

use crate::{
    BuyBitcoinRequest, BuyBitcoinResponse, MoonpayDelivery, MtPelerinAmount, Network,
    ReceivePaymentMethod, ReceivePaymentRequest, SellBitcoinRequest, SellBitcoinResponse,
    SignMessageRequest,
    cross_chain::{
        CrossChainFeeMode, CrossChainProvider, CrossChainReceiveInfo, CrossChainRouteFilter,
        CrossChainRoutePair, rescale_decimals,
    },
    error::SdkError,
};

use super::{BreezSdk, bridging::check_deposit_target, helpers::get_deposit_address};

const SOLANA_CHAIN: &str = "solana";
const USDC_ASSET: &str = "USDC";

/// Decimal places of the USD amounts in `MoonPay` requests.
const USD_AMOUNT_DECIMALS: u32 = 6;

#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
#[macros::instance_span]
impl BreezSdk {
    /// Initiates a Bitcoin purchase flow via an external provider.
    ///
    /// Returns a URL the user should open to complete the purchase.
    /// The request variant determines the provider and its parameters:
    ///
    /// - [`BuyBitcoinRequest::Moonpay`]: Fiat-to-Bitcoin, delivered to an
    ///   on-chain deposit address or as USDC on Solana (see [`MoonpayDelivery`]).
    /// - [`BuyBitcoinRequest::CashApp`]: Lightning invoice + `cash.app` deep link (mainnet only).
    /// - [`BuyBitcoinRequest::MtPelerin`]: Fiat-to-Bitcoin, delivered over Lightning to the
    ///   wallet's Lightning address (mainnet only).
    pub async fn buy_bitcoin(
        &self,
        request: BuyBitcoinRequest,
    ) -> Result<BuyBitcoinResponse, SdkError> {
        let url = match request {
            BuyBitcoinRequest::Moonpay {
                delivery,
                redirect_url,
            } => match delivery.unwrap_or_default() {
                MoonpayDelivery::Bitcoin { amount_sat } => {
                    let address =
                        get_deposit_address(&self.spark_wallet, &self.storage, true).await?;
                    self.buy_bitcoin_provider
                        .buy_bitcoin(address, amount_sat, redirect_url)
                        .await
                        .map_err(|e| {
                            SdkError::Generic(format!("Failed to create buy bitcoin URL: {e}"))
                        })?
                }
                MoonpayDelivery::CrossChain { amount, fee_mode } => {
                    let (info, decimals) = self
                        .quote_moonpay_usdc_solana(
                            amount,
                            fee_mode.unwrap_or(CrossChainFeeMode::FeesExcluded),
                        )
                        .await?;
                    let url = self
                        .buy_bitcoin_provider
                        .buy_usdc_solana(
                            info.deposit_address.clone(),
                            info.deposit_amount,
                            u32::from(decimals),
                            redirect_url,
                        )
                        .await
                        .map_err(|e| {
                            SdkError::Generic(format!("Failed to create buy bitcoin URL: {e}"))
                        })?;
                    return Ok(BuyBitcoinResponse {
                        url,
                        cross_chain_info: Some(info),
                    });
                }
            },
            BuyBitcoinRequest::CashApp { amount_sats } => {
                if !matches!(self.config.network, Network::Mainnet) {
                    return Err(SdkError::Generic(
                        "CashApp is only available on mainnet".to_string(),
                    ));
                }
                if amount_sats == 0 {
                    return Err(SdkError::Generic(
                        "CashApp requires a non-zero amount".to_string(),
                    ));
                }
                let (url, info) = self.cash_app_purchase(amount_sats).await?;
                return Ok(BuyBitcoinResponse {
                    url,
                    cross_chain_info: Some(info),
                });
            }
            BuyBitcoinRequest::MtPelerin { amount } => self.mt_pelerin_url(amount).await?,
        };

        Ok(BuyBitcoinResponse {
            url,
            cross_chain_info: None,
        })
    }

    /// Initiates a sale of the wallet's funds for fiat via an external
    /// provider.
    ///
    /// Returns a URL the user should open to set up the sale. Once the sale
    /// is created, the provider opens the request's redirect URL with the
    /// deposit details, and the wallet completes the sale by paying them.
    ///
    /// - [`SellBitcoinRequest::Moonpay`]: Fiat for USDC on Solana, which the
    ///   wallet sends to the deposit address as a USDC/USDT payment.
    pub async fn sell_bitcoin(
        &self,
        request: SellBitcoinRequest,
    ) -> Result<SellBitcoinResponse, SdkError> {
        let SellBitcoinRequest::Moonpay {
            amount,
            redirect_url,
        } = request;
        check_moonpay_redirect_url(&redirect_url)?;
        // `MoonPay` returns the USDC here when it can't complete the sale,
        // and it arrives like a USDC purchase.
        let (refund, _) = self
            .quote_moonpay_usdc_solana(amount, CrossChainFeeMode::FeesIncluded)
            .await?;
        let url = self
            .buy_bitcoin_provider
            .sell_usdc(
                CURRENCY_USDC_SOLANA,
                Some(amount),
                Some(&refund.deposit_address),
                None,
                &redirect_url,
                None,
            )
            .await
            .map_err(|e| SdkError::Generic(format!("Failed to create sell bitcoin URL: {e}")))?;
        Ok(SellBitcoinResponse { url })
    }
}

impl BreezSdk {
    /// The wallet's Lightning address, where a failed Cash App order is
    /// refunded. Best effort: unset when none is registered or the lookup
    /// fails, and the order then has no refund destination.
    pub(super) async fn wallet_refund_address(&self) -> Option<String> {
        self.get_lightning_address()
            .await
            .inspect_err(|e| warn!("CashApp: no refund address, lookup failed: {e}"))
            .ok()
            .flatten()
            .map(|info| info.lightning_address)
    }

    /// The `cash.app` link for a Cash App purchase that delivers `amount_sats`,
    /// and the order behind it. Cash App pays the invoice of a Flashnet
    /// Orchestra onramp order, which delivers the sats to this wallet, or
    /// refunds them to its Lightning address, when one is registered, if the
    /// order fails. The link is built around the invoice checked here rather
    /// than taken from the order.
    async fn cash_app_purchase(
        &self,
        amount_sats: u64,
    ) -> Result<(String, CrossChainReceiveInfo), SdkError> {
        let orchestra = self.orchestra.as_ref().ok_or_else(|| {
            SdkError::Generic(
                "CashApp is not available when background tasks are disabled".to_string(),
            )
        })?;
        let refund_address = self.wallet_refund_address().await;
        let order = orchestra
            .create_lightning_receive_delivering(amount_sats, refund_address.as_deref())
            .await?;
        let invoice = order.info.deposit_address.clone();
        let expected_sats = u64::try_from(order.info.deposit_amount).map_err(|_| {
            SdkError::Generic(format!(
                "Deposit amount {} sats exceeds u64::MAX",
                order.info.deposit_amount
            ))
        })?;
        check_deposit_target(&self.parse(&invoice).await, expected_sats)?;
        let info = orchestra.track_lightning_receive(order).await?;
        Ok((CashAppProvider::build_url(&invoice), info))
    }

    async fn mt_pelerin_url(&self, amount: MtPelerinAmount) -> Result<String, SdkError> {
        if !matches!(self.config.network, Network::Mainnet) {
            return Err(SdkError::Generic(
                "Mt Pelerin is only available on mainnet".to_string(),
            ));
        }
        let amount = mt_pelerin_widget_amount(amount)?;
        let Some(address) = self.get_lightning_address().await? else {
            return Err(SdkError::Generic(
                "Mt Pelerin requires a registered Lightning address".to_string(),
            ));
        };
        let code = thread_rng().gen_range(MtPelerinProvider::VALIDATION_CODES);
        let signed = self
            .sign_message(SignMessageRequest {
                message: MtPelerinProvider::validation_message(code),
                compact: false,
            })
            .await?;
        Ok(MtPelerinProvider::build_url(
            &address.lightning_address,
            code,
            &signed.signature,
            amount,
        ))
    }

    /// Quotes a USDC-on-Solana receive for a `MoonPay` purchase or refund to
    /// fund. `amount` is in USD at 6 decimals. Returns the quote, with its
    /// deposit rounded up to whole cents, and the route's decimals.
    async fn quote_moonpay_usdc_solana(
        &self,
        amount: u128,
        fee_mode: CrossChainFeeMode,
    ) -> Result<(CrossChainReceiveInfo, u8), SdkError> {
        let service = self
            .cross_chain_context
            .get(CrossChainProvider::Orchestra)?;
        if amount == 0 {
            return Err(SdkError::InvalidInput(
                "MoonPay requires a non-zero amount".to_string(),
            ));
        }
        let route = service
            .get_routes(&CrossChainRouteFilter::Receive {
                contract_address: None,
                delivery_method: None,
            })
            .await?
            .into_iter()
            .find(is_usdc_solana)
            .ok_or_else(|| {
                SdkError::cross_chain_route_unavailable(
                    "USDC on Solana is not offered".to_string(),
                    false,
                )
            })?;
        let decimals = route.decimals;

        // With fees included the amount is the deposit itself, so it has to
        // be whole cents already.
        let amount = match fee_mode {
            CrossChainFeeMode::FeesIncluded => {
                round_up_to_precision(amount, USD_AMOUNT_DECIMALS, USDC_PRECISION)
            }
            CrossChainFeeMode::FeesExcluded => amount,
        };
        let amount = rescale_decimals(amount, USD_AMOUNT_DECIMALS, u32::from(decimals))?;
        let response = self
            .receive_payment(ReceivePaymentRequest {
                payment_method: ReceivePaymentMethod::CrossChain {
                    route,
                    amount,
                    destination: None,
                    fee_mode: Some(fee_mode),
                    max_slippage_bps: None,
                    target_overpay_bps: None,
                    refund_address: None,
                },
            })
            .await?;
        let mut info = response.cross_chain_info.ok_or_else(|| {
            SdkError::Generic("Cross-chain receive returned no quote".to_string())
        })?;
        // MoonPay buys whole cents. The quote can call for a fraction of one.
        info.deposit_amount =
            round_up_to_precision(info.deposit_amount, u32::from(decimals), USDC_PRECISION);
        Ok((info, decimals))
    }
}

fn mt_pelerin_widget_amount(amount: MtPelerinAmount) -> Result<WidgetAmount, SdkError> {
    match amount {
        MtPelerinAmount::Destination { amount_sats: 0 }
        | MtPelerinAmount::Source { amount: 0, .. } => Err(SdkError::InvalidInput(
            "Mt Pelerin requires a non-zero amount".to_string(),
        )),
        MtPelerinAmount::Destination { amount_sats } => {
            Ok(WidgetAmount::Destination { amount_sats })
        }
        MtPelerinAmount::Source {
            amount,
            currency: code,
        } => {
            let Some(currency) = MtPelerinProvider::fiat_currency(&code) else {
                return Err(SdkError::InvalidInput(format!(
                    "Mt Pelerin does not sell bitcoin for the currency {code}"
                )));
            };
            Ok(WidgetAmount::Source { amount, currency })
        }
    }
}

/// `MoonPay` opens only HTTPS redirect URLs, universal links and app links
/// included, not custom schemes such as `myapp://`.
pub(super) fn check_moonpay_redirect_url(redirect_url: &str) -> Result<(), SdkError> {
    if url::Url::parse(redirect_url).is_ok_and(|url| url.scheme() == "https") {
        Ok(())
    } else {
        Err(SdkError::InvalidInput(
            "MoonPay requires an https redirect URL".to_string(),
        ))
    }
}

fn is_usdc_solana(route: &CrossChainRoutePair) -> bool {
    route.chain.eq_ignore_ascii_case(SOLANA_CHAIN) && route.asset.eq_ignore_ascii_case(USDC_ASSET)
}

/// Rounds `amount` (base units at `decimals`) up to the nearest whole unit
/// at `precision` fractional digits.
fn round_up_to_precision(amount: u128, decimals: u32, precision: u32) -> u128 {
    let Some(shift) = decimals.checked_sub(precision) else {
        return amount;
    };
    let unit = 10u128.saturating_pow(shift);
    amount.div_ceil(unit).saturating_mul(unit)
}

#[cfg(test)]
mod tests {
    use super::round_up_to_precision;

    #[test]
    fn test_round_up_to_precision() {
        assert_eq!(round_up_to_precision(12_340_000, 6, 2), 12_340_000);
        assert_eq!(round_up_to_precision(12_340_001, 6, 2), 12_350_000);
        assert_eq!(round_up_to_precision(12_349_999, 6, 2), 12_350_000);
        assert_eq!(round_up_to_precision(0, 6, 2), 0);
        assert_eq!(round_up_to_precision(1_234, 2, 2), 1_234);
        assert_eq!(round_up_to_precision(5, 1, 2), 5);
    }
}
