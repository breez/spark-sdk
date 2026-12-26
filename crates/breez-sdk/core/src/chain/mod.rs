use std::sync::Arc;

use platform_utils::HttpClient;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::OnceCell;

use crate::{
    Credentials, Network,
    chain::rest_client::{BasicAuth, ChainApiType, RestClientChainService},
};

mod fallback;
pub mod rest_client;
#[cfg(test)]
pub(crate) mod stub;
mod validating;

pub(crate) use fallback::FallbackChainService;
pub(crate) use validating::ValidatingChainService;

#[derive(Debug, Error, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum ChainServiceError {
    #[error("Invalid address: {0}")]
    InvalidAddress(String),
    #[error("Service connectivity: {0}")]
    ServiceConnectivity(String),
    /// The backend does not know this transaction or output. Distinct from a
    /// connectivity failure: it is an answer, not the absence of one.
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Generic: {0}")]
    Generic(String),
}

impl ChainServiceError {
    /// `NotFound` and `InvalidAddress` are answers about the request, which
    /// another backend would repeat. Anything else may be specific to the backend.
    pub(crate) fn is_service_failure(&self) -> bool {
        matches!(self, Self::ServiceConnectivity(_) | Self::Generic(_))
    }
}

impl From<platform_utils::HttpError> for ChainServiceError {
    fn from(value: platform_utils::HttpError) -> Self {
        match value.status() {
            Some(404) => ChainServiceError::NotFound(value.to_string()),
            _ => ChainServiceError::ServiceConnectivity(value.to_string()),
        }
    }
}

impl From<bitcoin::address::ParseError> for ChainServiceError {
    fn from(value: bitcoin::address::ParseError) -> Self {
        ChainServiceError::InvalidAddress(value.to_string())
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export(with_foreign))]
#[macros::async_trait]
pub trait BitcoinChainService: Send + Sync {
    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError>;
    /// Every output ever paid to `address`, spent or not, unlike
    /// [`get_address_utxos`](Self::get_address_utxos) which omits spent ones.
    /// Recovers an output's outpoint and value after it has been spent, so a
    /// swept refund can still be distinguished from one never broadcast.
    async fn get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError>;
    async fn get_transaction_status(&self, txid: String) -> Result<TxStatus, ChainServiceError>;
    /// Height of the chain tip. Paired with a transaction's
    /// [`TxStatus::block_height`] it gives that transaction's confirmation count,
    /// which no single call reports.
    async fn tip_height(&self) -> Result<u32, ChainServiceError>;
    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError>;
    async fn get_outspend(&self, txid: String, vout: u32) -> Result<Outspend, ChainServiceError>;
    async fn broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError>;
    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError>;
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TxStatus {
    pub confirmed: bool,
    pub block_height: Option<u32>,
    pub block_time: Option<u64>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Utxo {
    pub txid: String,
    pub vout: u32,
    pub value: u64,
    pub status: TxStatus,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RecommendedFees {
    pub fastest_fee: u64,
    pub half_hour_fee: u64,
    pub hour_fee: u64,
    pub economy_fee: u64,
    pub minimum_fee: u64,
}

/// The recommended fees as of the first time they are asked for, so pricing
/// several fee ceilings in one operation reads the fee market once.
pub(crate) struct FeeMarket<'a> {
    chain_service: &'a dyn BitcoinChainService,
    fees: OnceCell<RecommendedFees>,
}

impl<'a> FeeMarket<'a> {
    pub(crate) fn new(chain_service: &'a dyn BitcoinChainService) -> Self {
        Self {
            chain_service,
            fees: OnceCell::new(),
        }
    }

    pub(crate) async fn recommended_fees(&self) -> Result<&RecommendedFees, ChainServiceError> {
        self.fees
            .get_or_try_init(|| self.chain_service.recommended_fees())
            .await
    }
}

/// The spend status of a transaction output.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Outspend {
    Unspent,
    /// The output is spent by input `vin` of transaction `txid`; `status` is
    /// that spending transaction's confirmation status.
    Spent {
        txid: String,
        vin: u32,
        status: TxStatus,
    },
}

/// Flat Esplora wire form, converted to/from [`Outspend`].
#[derive(Deserialize, Serialize)]
struct RawOutspend {
    spent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vin: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<TxStatus>,
}

impl<'de> Deserialize<'de> for Outspend {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let raw = RawOutspend::deserialize(deserializer)?;
        if !raw.spent {
            return Ok(Outspend::Unspent);
        }
        Ok(Outspend::Spent {
            txid: raw.txid.ok_or_else(|| Error::missing_field("txid"))?,
            vin: raw.vin.ok_or_else(|| Error::missing_field("vin"))?,
            // A spent output whose spender status is omitted is treated as
            // unconfirmed rather than rejected.
            status: raw.status.unwrap_or(TxStatus {
                confirmed: false,
                block_height: None,
                block_time: None,
            }),
        })
    }
}

impl Serialize for Outspend {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let raw = match self {
            Outspend::Unspent => RawOutspend {
                spent: false,
                txid: None,
                vin: None,
                status: None,
            },
            Outspend::Spent { txid, vin, status } => RawOutspend {
                spent: true,
                txid: Some(txid.clone()),
                vin: Some(*vin),
                status: Some(status.clone()),
            },
        };
        raw.serialize(serializer)
    }
}

/// Options for [`new_rest_chain_service`].
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NewRestChainServiceRequest {
    /// Routes the chain service through a SOCKS5 proxy. Pass the same value as
    /// [`Config::proxy`](crate::Config::proxy): this service is built outside
    /// the SDK, so it cannot pick the setting up on its own.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub proxy: Option<crate::ProxyConfig>,
}

/// Constructs a shareable REST-based [`BitcoinChainService`].
///
/// Pass the returned `Arc` to multiple [`SdkBuilder`](crate::SdkBuilder)s via
/// [`SdkBuilder::with_chain_service`](crate::SdkBuilder::with_chain_service)
/// to reuse a single underlying HTTP client (and its connection pool) across
/// SDK instances. All SDKs sharing the service must use the same `network`.
///
/// For one-off, non-shared use, prefer
/// [`SdkBuilder::with_rest_chain_service`](crate::SdkBuilder::with_rest_chain_service),
/// which builds on the SDK's own client and inherits its proxy automatically.
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn new_rest_chain_service(
    url: String,
    network: Network,
    api_type: ChainApiType,
    credentials: Option<Credentials>,
    request: NewRestChainServiceRequest,
) -> Result<Arc<dyn BitcoinChainService>, crate::SdkError> {
    let http_client: Arc<dyn HttpClient> =
        crate::ProxyConfig::http_client(request.proxy.as_ref(), None)?;
    Ok(Arc::new(RestClientChainService::new(
        url,
        network,
        5,
        http_client,
        credentials.map(|c| BasicAuth::new(c.username, c.password)),
        api_type,
    )))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{ChainServiceError, FeeMarket, RecommendedFees, stub::ChainStub};
    use crate::{Fee, MaxFee, MaxOnchainFee};
    use platform_utils::HttpError;

    fn status(status: u16) -> ChainServiceError {
        HttpError::Status {
            status,
            body: "body".to_string(),
        }
        .into()
    }

    #[test]
    fn a_404_is_an_answer_not_a_connectivity_failure() {
        assert!(matches!(status(404), ChainServiceError::NotFound(_)));
    }

    #[test]
    fn every_other_status_stays_connectivity() {
        for code in [400, 429, 500, 503] {
            assert!(
                matches!(status(code), ChainServiceError::ServiceConnectivity(_)),
                "{code} should not read as not-found"
            );
        }
    }

    #[test]
    fn the_body_survives_either_way() {
        // The error-string classifiers match on the response body, so both
        // variants have to keep carrying it.
        assert!(status(404).to_string().contains("body"));
        assert!(status(400).to_string().contains("body"));
    }

    #[macros::async_test_all]
    async fn fee_market_reads_the_recommended_fees_once() {
        let chain = ChainStub {
            recommended_fees: Some(RecommendedFees {
                fastest_fee: 10,
                half_hour_fee: 5,
                hour_fee: 3,
                economy_fee: 2,
                minimum_fee: 1,
            }),
            ..Default::default()
        };
        let fee_market = FeeMarket::new(&chain);
        for (leeway_sat_per_vbyte, sat_per_vbyte) in [(1, 11), (2, 12)] {
            let max_fee = MaxFee {
                onchain: MaxOnchainFee::NetworkRecommended {
                    leeway_sat_per_vbyte,
                },
                proportional_ppm: None,
                fixed_sats: None,
            };
            assert_eq!(
                max_fee.to_fee(&fee_market).await.unwrap(),
                Fee::Rate { sat_per_vbyte }
            );
        }
        assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
    }

    #[macros::async_test_all]
    async fn a_fixed_max_fee_keeps_its_proportional_part_without_reading_fees() {
        let chain = ChainStub::default();
        let fee_market = FeeMarket::new(&chain);
        let max_fee = MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 500 },
            proportional_ppm: Some(1_000),
            fixed_sats: None,
        };
        assert_eq!(
            max_fee.to_fee(&fee_market).await.unwrap(),
            Fee::Fixed { amount: 500 }
        );
        assert_eq!(max_fee.proportional_ppm(), 1_000);
        assert_eq!(chain.requests.load(Ordering::SeqCst), 0);
    }

    #[macros::async_test_all]
    async fn fee_market_retries_a_failed_read() {
        let chain = ChainStub::default();
        let fee_market = FeeMarket::new(&chain);
        assert!(fee_market.recommended_fees().await.is_err());
        assert!(fee_market.recommended_fees().await.is_err());
        assert_eq!(chain.requests.load(Ordering::SeqCst), 2);
    }
}
