use thiserror::Error;

use crate::{error::ServiceConnectivityError, lnurl::error::LnurlError};

/// Why a recognized cross-chain URI can't be paid.
#[derive(Debug, Error, Clone)]
pub enum CrossChainUriError {
    #[error("amount '{0}' is malformed")]
    InvalidAmount(String),
    /// A parameter the payment must carry, such as Solana Pay's `reference`,
    /// which a cross-chain payment can't.
    #[error("parameter '{0}' can't be carried by a cross-chain payment")]
    UnsupportedParameter(String),
}

#[derive(Debug, Error, Clone)]
pub enum Bip21Error {
    #[error("bip21 contains invalid address")]
    InvalidAddress,
    #[error("bip21 contains invalid amount")]
    InvalidAmount,
    #[error("bip21 contains invalid parameter value for '{0}'")]
    InvalidParameter(String),
    #[error("bip21 contains parameter '{0}' multiple times")]
    MultipleParams(String),
    #[error("bip21 contains unknown required parameter '{0}'")]
    UnknownRequiredParameter(String),
    #[error("bip21 does not contain any payment methods")]
    NoPaymentMethods,
    #[error(
        "bip21 contains more than {} payment methods",
        super::MAX_PAYMENT_METHODS
    )]
    TooManyPaymentMethods,
}

impl Bip21Error {
    pub fn invalid_parameter(name: &str) -> Self {
        Self::InvalidParameter(name.to_string())
    }
    pub fn invalid_parameter_func<E>(name: &str) -> impl FnOnce(E) -> Self {
        |_| Self::invalid_parameter(name)
    }
    pub fn multiple_params(name: &str) -> Self {
        Self::MultipleParams(name.to_string())
    }
}

#[derive(Debug, Error, Clone)]
pub enum ParseError {
    #[error("empty input")]
    EmptyInput,
    #[error("input is longer than {} bytes", super::MAX_INPUT_LENGTH)]
    InputTooLong,
    #[error("Bip-21 error: {0}")]
    Bip21Error(Bip21Error),
    #[error("Cross-chain URI error: {0}")]
    CrossChainUriError(CrossChainUriError),
    #[error("invalid input")]
    InvalidInput,
    #[error("Lnurl error: {0}")]
    LnurlError(LnurlError),
    #[error("Service connectivity error: {0}")]
    ServiceConnectivity(ServiceConnectivityError),
    #[error("Invalid external input parser: {0}")]
    InvalidExternalInputParser(String),
}

impl From<Bip21Error> for ParseError {
    fn from(value: Bip21Error) -> Self {
        Self::Bip21Error(value)
    }
}

impl From<CrossChainUriError> for ParseError {
    fn from(value: CrossChainUriError) -> Self {
        Self::CrossChainUriError(value)
    }
}

impl From<LnurlError> for ParseError {
    fn from(value: LnurlError) -> Self {
        Self::LnurlError(value)
    }
}

impl From<ServiceConnectivityError> for ParseError {
    fn from(value: ServiceConnectivityError) -> Self {
        Self::ServiceConnectivity(value)
    }
}

impl From<regex_lite::Error> for ParseError {
    fn from(value: regex_lite::Error) -> Self {
        Self::InvalidExternalInputParser(format!("Couldn't parse regex: {value}"))
    }
}
