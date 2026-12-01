use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    str::FromStr,
    sync::Arc,
};

use crate::{breez_server::BreezServer, grpc::SignUrlRequest, input::CrossChainAddressFamily};
use anyhow::Result;
use platform_utils::{HttpClient, time::Duration, tokio::time::timeout};
use tracing::{debug, warn};
use url::Url;

#[derive(Clone)]
struct MoonPayConfig {
    pub base_url: String,
    pub sell_base_url: String,
    pub api_key: String,
    pub color_code: String,
    pub theme: String,
    pub redirect_url: String,
}

fn moonpay_config() -> MoonPayConfig {
    MoonPayConfig {
        base_url: String::from("https://buy.moonpay.io"),
        sell_base_url: String::from("https://sell.moonpay.com"),
        api_key: String::from("pk_live_Mx5g6bpD6Etd7T0bupthv7smoTNn2Vr"),
        color_code: String::from("#055DEB"),
        theme: String::from("light"),
        redirect_url: String::from("https://buy.moonpay.io/transaction_receipt?addFunds=true"),
    }
}

const CURRENCY_BTC: &str = "btc";
pub const CURRENCY_USDC_SOLANA: &str = "usdc_sol";

/// Decimal places `MoonPay` quotes USDC amounts in, on every chain.
pub const USDC_PRECISION: u32 = 2;

/// Decimal places of USDC on every chain in [`USDC_SELL_CHAINS`].
const USDC_DECIMALS: u32 = 6;

/// The chains users can sell USDC on through `MoonPay`, with its currency
/// code and the chain's address family. Stellar is left out: its deposits
/// need a memo.
pub const USDC_SELL_CHAINS: [(&str, &str, CrossChainAddressFamily); 5] = [
    ("ethereum", "usdc", CrossChainAddressFamily::Evm),
    ("arbitrum", "usdc_arbitrum", CrossChainAddressFamily::Evm),
    ("base", "usdc_base", CrossChainAddressFamily::Evm),
    ("polygon", "usdc_polygon", CrossChainAddressFamily::Evm),
    (
        "solana",
        CURRENCY_USDC_SOLANA,
        CrossChainAddressFamily::Solana,
    ),
];

const IPV4_LOOKUP_URL: &str = "https://wimi4.breez.technology";
const IPV6_LOOKUP_URL: &str = "https://wimi6.breez.technology";
const IP_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

fn create_moonpay_url(
    currency_code: &str,
    wallet_address: &str,
    quote_currency_amount: Option<&String>,
    redirect_url: Option<&String>,
) -> Result<Url> {
    let config = moonpay_config();

    let mut url = Url::parse(&config.base_url)?;

    let redirect_url = redirect_url.unwrap_or(&config.redirect_url);

    // Build query params in the order defined by MoonPay's docs:
    // https://dev.moonpay.com/docs/ramps-sdk-buy-params
    let mut params: Vec<(&str, &str)> = vec![
        ("apiKey", &config.api_key),
        ("currencyCode", currency_code),
        ("walletAddress", wallet_address),
        ("colorCode", &config.color_code),
        ("theme", &config.theme),
    ];

    // A prefill the user can change: `MoonPay`'s `lockAmount` only applies to
    // a fiat `baseCurrencyAmount`.
    if let Some(quote_currency_amount) = quote_currency_amount {
        params.push(("quoteCurrencyAmount", quote_currency_amount));
    }

    params.push(("redirectURL", redirect_url));

    url.query_pairs_mut().extend_pairs(params);
    Ok(url)
}

/// Builds a sell widget URL. `MoonPay` asks the user for each unset value,
/// returns the crypto to `refund_wallet_address` if it can't complete the
/// sale, and appends the deposit details to `redirect_url` once the sale is
/// created. Parameters:
/// <https://dev.moonpay.com/widget/off-ramp/customization/parameters>
fn create_moonpay_sell_url(
    currency_code: &str,
    base_currency_amount: Option<&str>,
    refund_wallet_address: Option<&str>,
    quote_currency_code: Option<&str>,
    redirect_url: &str,
) -> Result<Url> {
    let config = moonpay_config();
    let mut url = Url::parse(&config.sell_base_url)?;
    let mut params = vec![
        ("apiKey", config.api_key.as_str()),
        ("baseCurrencyCode", currency_code),
    ];
    params.extend(base_currency_amount.map(|amount| ("baseCurrencyAmount", amount)));
    params.extend(refund_wallet_address.map(|address| ("refundWalletAddress", address)));
    params.extend(quote_currency_code.map(|code| ("quoteCurrencyCode", code)));
    params.extend([
        ("colorCode", config.color_code.as_str()),
        ("theme", config.theme.as_str()),
        ("redirectURL", redirect_url),
    ]);
    url.query_pairs_mut().extend_pairs(params);
    Ok(url)
}

pub struct MoonpayProvider {
    breez_server: Arc<BreezServer>,
    http_client: Arc<dyn HttpClient>,
    identity_pubkey: String,
}

async fn lookup_ip<T: FromStr>(http_client: &dyn HttpClient, url: &str) -> Option<T> {
    let response = match timeout(IP_LOOKUP_TIMEOUT, http_client.get(url.to_string(), None)).await {
        Ok(Ok(response)) if response.is_success() => response,
        Ok(Ok(response)) => {
            debug!("IP lookup at {url} returned status {}", response.status);
            return None;
        }
        Ok(Err(e)) => {
            debug!("IP lookup at {url} failed: {e}");
            return None;
        }
        Err(_) => {
            debug!("IP lookup at {url} timed out");
            return None;
        }
    };
    let ip = response.body.trim().parse().ok();
    if ip.is_none() {
        debug!("IP lookup at {url} returned an invalid address");
    }
    ip
}

/// Formats `amount` (base units at `decimals`) as a decimal string with
/// `precision` fractional digits, truncating any finer digits.
fn format_decimal_amount(amount: u128, decimals: u32, precision: u32) -> String {
    let scaled = match decimals.checked_sub(precision) {
        Some(shift) => amount
            .checked_div(10u128.saturating_pow(shift))
            .unwrap_or_default(),
        None => amount.saturating_mul(10u128.saturating_pow(precision.saturating_sub(decimals))),
    };
    if precision == 0 {
        return scaled.to_string();
    }
    let unit = 10u128.saturating_pow(precision);
    format!(
        "{}.{:0width$}",
        scaled.checked_div(unit).unwrap_or_default(),
        scaled.checked_rem(unit).unwrap_or_default(),
        width = precision as usize
    )
}

impl MoonpayProvider {
    pub fn new(
        breez_server: Arc<BreezServer>,
        http_client: Arc<dyn HttpClient>,
        identity_pubkey: String,
    ) -> Self {
        Self {
            breez_server,
            http_client,
            identity_pubkey,
        }
    }

    pub async fn buy_bitcoin(
        &self,
        address: String,
        amount_sat: Option<u64>,
        redirect_url: Option<String>,
    ) -> Result<String> {
        #[allow(clippy::cast_precision_loss)]
        let url = create_moonpay_url(
            CURRENCY_BTC,
            &address,
            amount_sat
                .map(|amount| format!("{:.8}", amount as f64 / 100_000_000.0))
                .as_ref(),
            redirect_url.as_ref(),
        )?;
        self.sign(&url, None).await
    }

    /// Builds a signed URL buying `amount` USDC on Solana, in base units at
    /// `decimals`, delivered to `address`. `amount` must be whole cents
    /// (see [`USDC_PRECISION`]).
    pub async fn buy_usdc_solana(
        &self,
        address: String,
        amount: u128,
        decimals: u32,
        redirect_url: Option<String>,
    ) -> Result<String> {
        let url = create_moonpay_url(
            CURRENCY_USDC_SOLANA,
            &address,
            Some(&format_decimal_amount(amount, decimals, USDC_PRECISION)),
            redirect_url.as_ref(),
        )?;
        self.sign(&url, None).await
    }

    /// Builds a signed URL selling USDC, where `currency_code` is the
    /// `MoonPay` code for USDC on the chain it is sent from (see
    /// [`USDC_SELL_CHAINS`]) and `amount` is in base units at 6 decimals.
    /// `MoonPay` returns the USDC to `refund_address` if it can't complete
    /// the sale, and pays the user in `fiat_currency`.
    pub async fn sell_usdc(
        &self,
        currency_code: &str,
        amount: Option<u128>,
        refund_address: Option<&str>,
        fiat_currency: Option<&str>,
        redirect_url: &str,
        client_ip: Option<IpAddr>,
    ) -> Result<String> {
        let amount =
            amount.map(|amount| format_decimal_amount(amount, USDC_DECIMALS, USDC_PRECISION));
        let url = create_moonpay_sell_url(
            currency_code,
            amount.as_deref(),
            refund_address,
            fiat_currency,
            redirect_url,
        )?;
        self.sign(&url, client_ip).await
    }

    /// Signs `url` through the Breez server, which ties it to `client_ip`, or
    /// to this device's addresses when unset: `MoonPay` opens it only from
    /// there.
    async fn sign(&self, url: &Url, client_ip: Option<IpAddr>) -> Result<String> {
        let (ipv4, ipv6) = match client_ip.map(|ip| ip.to_canonical()) {
            Some(IpAddr::V4(ip)) => (Some(ip), None),
            Some(IpAddr::V6(ip)) => (None, Some(ip)),
            None => {
                futures::future::join(
                    lookup_ip::<Ipv4Addr>(self.http_client.as_ref(), IPV4_LOOKUP_URL),
                    lookup_ip::<Ipv6Addr>(self.http_client.as_ref(), IPV6_LOOKUP_URL),
                )
                .await
            }
        };
        if ipv4.is_none() && ipv6.is_none() {
            warn!("Signing MoonPay URL without a client IP address");
        }
        let mut signer = self.breez_server.get_signer_client().await?;
        let signed_url = signer
            .sign_url(SignUrlRequest {
                // The widget's origin, e.g. `https://sell.moonpay.com`. The
                // server only signs for the widgets it allows.
                base_url: url.origin().ascii_serialization(),
                query_string: format!("?{}", url.query().unwrap_or_default()),
                ipv4: ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
                ipv6: ipv6.map(|ip| ip.to_string()).unwrap_or_default(),
                pubkey: self.identity_pubkey.clone(),
            })
            .await?
            .into_inner()
            .full_url;
        Ok(signed_url)
    }
}

#[cfg(test)]
pub(crate) mod tests;
