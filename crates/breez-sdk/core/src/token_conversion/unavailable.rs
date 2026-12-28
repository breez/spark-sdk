//! The converter on networks where the SDK has no conversion provider:
//! Orchestra is mainnet only.

use std::sync::Arc;

use spark_wallet::TransferId;

use crate::{EventEmitter, RefundPendingConversionsResponse, SdkError};

use super::{
    ConversionAmount, ConversionError, ConversionEstimate, ConversionOptions, ConversionPurpose,
    FetchConversionLimitsRequest, FetchConversionLimitsResponse, TokenConversionResponse,
    TokenConverter,
};

/// Refuses every conversion. Stable balance labels can still be set, so its
/// settings work the same on every network, but its conversions fail.
pub(crate) struct UnavailableTokenConverter;

fn unavailable() -> ConversionError {
    ConversionError::Sdk(SdkError::InvalidInput(
        "Token conversion is only available on mainnet".to_string(),
    ))
}

#[macros::async_trait]
impl TokenConverter for UnavailableTokenConverter {
    async fn convert(
        &self,
        _: Arc<EventEmitter>,
        _: &ConversionOptions,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
        _: Option<u128>,
        _: Option<TransferId>,
    ) -> Result<TokenConversionResponse, ConversionError> {
        Err(unavailable())
    }

    async fn find_completed_conversion(
        &self,
        _: &TransferId,
        _: &ConversionPurpose,
    ) -> Result<Option<TokenConversionResponse>, ConversionError> {
        Ok(None)
    }

    async fn validate(
        &self,
        options: Option<&ConversionOptions>,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
    ) -> Result<Option<ConversionEstimate>, ConversionError> {
        match options {
            Some(_) => Err(unavailable()),
            None => Ok(None),
        }
    }

    async fn fetch_limits(
        &self,
        _: &FetchConversionLimitsRequest,
    ) -> Result<FetchConversionLimitsResponse, ConversionError> {
        Err(unavailable())
    }

    async fn refund_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        Ok(RefundPendingConversionsResponse::default())
    }

    async fn refund_local_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        Ok(RefundPendingConversionsResponse::default())
    }
}
