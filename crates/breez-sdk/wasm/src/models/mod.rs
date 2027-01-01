pub mod chain_service;
mod error;
pub mod fiat_service;
pub mod issuer;
pub mod passkey_prf_provider;
pub mod payment_observer;
pub mod rest_client;
pub mod session_store;

use std::collections::HashMap;

use wasm_bindgen::prelude::wasm_bindgen;

/// Reads a `{ type, ...fields }` object into `T`, the externally tagged twin
/// that `extern_wasm_bindgen` generates for each tagged enum.
pub(crate) fn deserialize_tagged<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    use serde::de::Error;
    use wasm_bindgen::{JsCast, JsValue};

    let object: JsValue = serde_wasm_bindgen::preserve::deserialize(deserializer)?;
    if !object.is_object() {
        return Err(D::Error::custom("expected an object with a `type` field"));
    }
    let tag = js_sys::Reflect::get(&object, &JsValue::from_str("type"))
        .ok()
        .filter(JsValue::is_string)
        .ok_or_else(|| D::Error::missing_field("type"))?;
    let untagged = js_sys::Object::new();
    js_sys::Reflect::set(&untagged, &tag, &object)
        .map_err(|_| D::Error::custom("failed to read the enum variant"))?;
    serde_wasm_bindgen::from_value(untagged.into()).map_err(|e| {
        // Rewrapping the JS error as is would print its "Error: " prefix twice.
        let e = JsValue::from(e);
        match e.dyn_ref::<js_sys::Error>() {
            Some(e) => D::Error::custom(String::from(e.message())),
            None => D::Error::custom(format!("{e:?}")),
        }
    })
}

/// Reads a u128 passed as a `BigInt`, a decimal string or a safe integer.
pub(crate) fn deserialize_u128<'de, D>(deserializer: D) -> Result<u128, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: wasm_bindgen::JsValue = serde_wasm_bindgen::preserve::deserialize(deserializer)?;
    u128_from_js(value)
}

pub(crate) fn deserialize_option_u128<'de, D>(deserializer: D) -> Result<Option<u128>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: wasm_bindgen::JsValue = serde_wasm_bindgen::preserve::deserialize(deserializer)?;
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    u128_from_js(value).map(Some)
}

fn u128_from_js<E: serde::de::Error>(value: wasm_bindgen::JsValue) -> Result<u128, E> {
    let parsed = if value.is_bigint() {
        u128::try_from(value.clone()).ok()
    } else if let Some(s) = value.as_string() {
        s.parse().ok()
    } else if js_sys::Number::is_safe_integer(&value) {
        // A safe integer is within 2^53, so the cast keeps every bit.
        #[allow(clippy::cast_possible_truncation)]
        value
            .as_f64()
            .and_then(|n| u64::try_from(n as i64).ok())
            .map(u128::from)
    } else {
        None
    };
    parsed.ok_or_else(|| E::custom(format!("expected a u128 BigInt, got {value:?}")))
}

#[allow(clippy::large_enum_variant)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::SdkEvent)]
pub enum SdkEvent {
    Synced,
    UnclaimedDeposits {
        unclaimed_deposits: Vec<DepositInfo>,
    },
    ClaimedDeposits {
        claimed_deposits: Vec<DepositInfo>,
    },
    PaymentSucceeded {
        payment: Payment,
    },
    PaymentPending {
        payment: Payment,
    },
    PaymentFailed {
        payment: Payment,
    },
    PaymentMetadataUpdated {
        payment: Payment,
    },
    AutoOptimization {
        optimization_event: AutoOptimizationEvent,
    },
    LightningAddressChanged {
        lightning_address: Option<LightningAddressInfo>,
    },
    NewDeposits {
        new_deposits: Vec<DepositInfo>,
    },
    UnilateralExitStateChanged,
    StableBalanceConversionFailed {
        conversion: StableBalanceConversionKind,
        error: String,
        retry_in_secs: Option<u64>,
    },
    RecoverableFunds {
        recoverable_funds_sats: u64,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StableBalanceConversionKind)]
pub enum StableBalanceConversionKind {
    PerReceive,
    AutoConvert,
    Deactivation,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AutoOptimizationEvent)]
pub enum AutoOptimizationEvent {
    Started {
        total_rounds: u32,
    },
    RoundCompleted {
        current_round: u32,
        total_rounds: u32,
    },
    Completed,
    Cancelled,
    Failed {
        error: String,
    },
    Skipped,
}

#[derive(Clone)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::Seed)]
pub enum Seed {
    /// A BIP-39 mnemonic phrase with an optional passphrase.
    Mnemonic {
        /// The mnemonic phrase. 12 or 24 words.
        mnemonic: String,
        /// An optional passphrase for the mnemonic.
        passphrase: Option<String>,
    },
    /// Raw entropy bytes.
    Entropy(Vec<u8>),
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConnectRequest)]
pub struct ConnectRequest {
    pub config: Config,
    pub seed: Seed,
    pub storage_dir: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RefundState)]
pub enum RefundState {
    BroadcastPending { last_error: Option<String> },
    Broadcast,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::DepositInfo)]
pub struct DepositInfo {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub is_mature: bool,
    pub refund_tx: Option<String>,
    pub refund_tx_id: Option<String>,
    pub claim_error: Option<DepositClaimError>,
    pub instant_claim_status: Option<InstantClaimStatus>,
    pub refund_state: Option<RefundState>,
    #[serde(default, deserialize_with = "deserialize_stored_max_fee")]
    pub max_claim_fee: Option<MaxFee>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimDepositRequest)]
pub struct ClaimDepositRequest {
    pub txid: String,
    pub vout: u32,
    pub max_fee: Option<MaxFee>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimDeferredReason)]
pub enum ClaimDeferredReason {
    MaxFeeExceeded {
        required_fee_sats: u64,
        max_fee_sats: u64,
    },
    NoEarlyClaimAvailable,
    ProviderDeclined {
        message: String,
    },
}

#[allow(clippy::large_enum_variant)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimDepositOutcome)]
pub enum ClaimDepositOutcome {
    Settled { payment: Payment },
    Submitted,
    Deferred { reason: ClaimDeferredReason },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimDepositResponse)]
pub struct ClaimDepositResponse {
    pub outcome: ClaimDepositOutcome,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchClaimDepositQuoteRequest)]
pub struct FetchClaimDepositQuoteRequest {
    pub txid: String,
    pub vout: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimDepositQuote)]
pub struct ClaimDepositQuote {
    pub confirmations_required: u32,
    pub credit_amount_sats: u64,
    pub fee_sats: u64,
    pub max_fee_sats: Option<u64>,
    pub is_estimate: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchClaimDepositQuoteResponse)]
pub struct FetchClaimDepositQuoteResponse {
    pub amount_sats: u64,
    pub confirmations: u32,
    pub instant: Option<ClaimDepositQuote>,
    pub mature: ClaimDepositQuote,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RefundDepositRequest)]
pub struct RefundDepositRequest {
    pub txid: String,
    pub vout: u32,
    pub destination_address: String,
    pub fee: Fee,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RefundDepositResponse)]
pub struct RefundDepositResponse {
    pub tx_id: String,
    pub tx_hex: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CooperativeRecoveryError)]
pub enum CooperativeRecoveryError {
    ReplacementFeeTooLow {
        required_fee_sats: u64,
        required_fee_rate_sat_per_vbyte: u64,
    },
    OperatorsUnavailable {
        message: String,
    },
    Generic {
        message: String,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListUnclaimedDepositsRequest)]
pub struct ListUnclaimedDepositsRequest {}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListUnclaimedDepositsResponse)]
pub struct ListUnclaimedDepositsResponse {
    pub deposits: Vec<DepositInfo>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::DepositClaimError)]
pub enum DepositClaimError {
    MaxDepositClaimFeeExceeded {
        tx: String,
        vout: u32,
        max_fee_sats: Option<u64>,
        required_fee_sats: u64,
    },
    MissingUtxo {
        tx: String,
        vout: u32,
    },
    DepositTooSmall {
        tx: String,
        vout: u32,
    },
    Generic {
        message: String,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::InstantClaimStatus)]
pub enum InstantClaimStatus {
    Declined {
        max_fee_sats: Option<u64>,
        #[serde(default)]
        confirmations: u32,
    },
    Submitted {
        claim_id: String,
    },
    Claimed,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::InputType)]
pub enum InputType {
    BitcoinAddress(BitcoinAddressDetails),
    Bolt11Invoice(Bolt11InvoiceDetails),
    Bolt12Invoice(Bolt12InvoiceDetails),
    Bolt12Offer(Bolt12OfferDetails),
    LightningAddress(LightningAddressDetails),
    LnurlPay(LnurlPayRequestDetails),
    SilentPaymentAddress(BitcoinAddressDetails),
    LnurlAuth(LnurlAuthRequestDetails),
    Url(String),
    Bip21(Bip21Details),
    Bolt12InvoiceRequest(Bolt12InvoiceRequestDetails),
    LnurlWithdraw(LnurlWithdrawRequestDetails),
    SparkAddress(SparkAddressDetails),
    SparkInvoice(SparkInvoiceDetails),
    CrossChainAddress(CrossChainAddressDetails),
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainAddressDetails)]
pub struct CrossChainAddressDetails {
    pub address: String,
    pub address_family: CrossChainAddressFamily,
    pub contract_address: Option<String>,
    pub chain_id: Option<u64>,
    pub amount: Option<CrossChainAmount>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainAmount)]
pub enum CrossChainAmount {
    BaseUnits { amount: u128 },
    Decimal { amount: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkAddressDetails)]
pub struct SparkAddressDetails {
    pub address: String,
    pub identity_public_key: String,
    pub network: BitcoinNetwork,
    pub source: PaymentRequestSource,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkInvoiceDetails)]
pub struct SparkInvoiceDetails {
    pub invoice: String,
    pub identity_public_key: String,
    pub network: BitcoinNetwork,
    pub amount: Option<u128>,
    pub token_identifier: Option<String>,
    pub expiry_time: Option<u64>,
    pub description: Option<String>,
    pub sender_public_key: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BitcoinAddressDetails)]
pub struct BitcoinAddressDetails {
    pub address: String,
    pub network: BitcoinNetwork,
    pub source: PaymentRequestSource,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BitcoinNetwork)]
pub enum BitcoinNetwork {
    Bitcoin,
    Testnet3,
    Testnet4,
    Signet,
    Regtest,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentRequestSource)]
pub struct PaymentRequestSource {
    pub bip_21_uri: Option<String>,
    pub bip_353_address: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11InvoiceDetails)]
pub struct Bolt11InvoiceDetails {
    pub amount_msat: Option<u64>,
    pub description: Option<String>,
    pub description_hash: Option<String>,
    pub expiry: u64,
    pub invoice: Bolt11Invoice,
    pub min_final_cltv_expiry_delta: u64,
    pub network: BitcoinNetwork,
    pub payee_pubkey: String,
    pub payment_hash: String,
    pub payment_secret: String,
    pub routing_hints: Vec<Bolt11RouteHint>,
    pub timestamp: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11Invoice)]
pub struct Bolt11Invoice {
    pub bolt11: String,
    pub source: PaymentRequestSource,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11RouteHint)]
pub struct Bolt11RouteHint {
    pub hops: Vec<Bolt11RouteHintHop>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11RouteHintHop)]
pub struct Bolt11RouteHintHop {
    pub src_node_id: String,
    pub short_channel_id: String,
    pub fees_base_msat: u32,
    pub fees_proportional_millionths: u32,
    pub cltv_expiry_delta: u16,
    pub htlc_minimum_msat: Option<u64>,
    pub htlc_maximum_msat: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12InvoiceDetails)]
pub struct Bolt12InvoiceDetails {
    pub amount_msat: u64,
    pub invoice: Bolt12Invoice,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12Invoice)]
pub struct Bolt12Invoice {
    pub invoice: String,
    pub source: PaymentRequestSource,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12Offer)]
pub struct Bolt12Offer {
    pub offer: String,
    pub source: PaymentRequestSource,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12OfferDetails)]
pub struct Bolt12OfferDetails {
    pub absolute_expiry: Option<u64>,
    pub chains: Vec<String>,
    pub description: Option<String>,
    pub issuer: Option<String>,
    pub min_amount: Option<Amount>,
    pub offer: Bolt12Offer,
    pub paths: Vec<Bolt12OfferBlindedPath>,
    pub signing_pubkey: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12OfferBlindedPath)]
pub struct Bolt12OfferBlindedPath {
    pub blinded_hops: Vec<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Amount)]
pub enum Amount {
    Bitcoin {
        amount_msat: u64,
    },
    Currency {
        iso4217_code: String,
        fractional_amount: u64,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LightningAddressDetails)]
pub struct LightningAddressDetails {
    pub address: String,
    pub pay_request: LnurlPayRequestDetails,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlPayRequestDetails)]
pub struct LnurlPayRequestDetails {
    pub callback: String,
    pub min_sendable: u64,
    pub max_sendable: u64,
    pub metadata_str: String,
    pub comment_allowed: u16,
    pub domain: String,
    pub url: String,
    pub address: Option<String>,
    pub allows_nostr: Option<bool>,
    pub nostr_pubkey: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlAuthRequestDetails)]
pub struct LnurlAuthRequestDetails {
    pub k1: String,
    pub action: Option<String>,
    pub domain: String,
    pub url: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bip21Details)]
pub struct Bip21Details {
    pub amount_sat: Option<u64>,
    pub asset_id: Option<String>,
    pub uri: String,
    pub extras: Vec<Bip21Extra>,
    pub label: Option<String>,
    pub message: Option<String>,
    pub payment_methods: Vec<InputType>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bip21Extra)]
pub struct Bip21Extra {
    pub key: String,
    pub value: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt12InvoiceRequestDetails)]
pub struct Bolt12InvoiceRequestDetails {
    // TODO: Fill fields
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlWithdrawRequestDetails)]
pub struct LnurlWithdrawRequestDetails {
    pub callback: String,
    pub k1: String,
    pub default_description: String,
    pub min_withdrawable: u64,
    pub max_withdrawable: u64,
    /// The URL of the LNURL-withdraw endpoint these details were fetched from.
    /// Set when the details come from parsing an input; determines how far the
    /// withdraw flow trusts the endpoint-chosen `callback`. Absent or empty
    /// means no exemption: the callback is held to the public-host rules.
    #[serde(default)]
    pub url: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlErrorDetails)]
pub struct LnurlErrorDetails {
    pub reason: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlCallbackStatus)]
pub enum LnurlCallbackStatus {
    Ok,
    ErrorStatus { error_details: LnurlErrorDetails },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentType)]
pub enum PaymentType {
    Send,
    Receive,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentStatus)]
pub enum PaymentStatus {
    Completed,
    Pending,
    Failed,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Payment)]
pub struct Payment {
    pub id: String,
    pub payment_type: PaymentType,
    pub status: PaymentStatus,
    pub amount: u128,
    pub fees: u128,
    pub timestamp: u64,
    pub method: PaymentMethod,
    pub details: Option<PaymentDetails>,
    pub conversion_details: Option<ConversionDetails>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionDetails)]
pub struct ConversionDetails {
    pub status: ConversionStatus,
    #[serde(default)]
    pub conversions: Vec<Conversion>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionProvider)]
pub enum ConversionProvider {
    Amm,
    Orchestra,
    Boltz,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionChain)]
pub enum ConversionChain {
    Spark,
    Lightning,
    External {
        name: String,
        #[serde(default)]
        chain_id: Option<String>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionAsset)]
pub struct ConversionAsset {
    pub ticker: String,
    #[serde(default)]
    pub identifier: Option<String>,
    pub decimals: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionSide)]
pub struct ConversionSide {
    pub chain: ConversionChain,
    pub asset: ConversionAsset,
    pub amount: u128,
    pub fee: u128,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Conversion)]
pub struct Conversion {
    pub provider: ConversionProvider,
    pub status: ConversionStatus,
    pub from: ConversionSide,
    pub to: ConversionSide,
    #[serde(default)]
    pub amount_adjustment: Option<AmountAdjustmentReason>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentDetails)]
pub enum PaymentDetails {
    Spark {
        invoice_details: Option<SparkInvoicePaymentDetails>,
        htlc_details: Option<SparkHtlcDetails>,
        conversion_info: Option<ConversionInfo>,
    },
    Token {
        metadata: PaymentTokenMetadata,
        tx_hash: String,
        tx_type: TokenTransactionType,
        invoice_details: Option<SparkInvoicePaymentDetails>,
        conversion_info: Option<ConversionInfo>,
    },
    Lightning {
        description: Option<String>,
        invoice: String,
        destination_pubkey: String,
        htlc_details: SparkHtlcDetails,
        lnurl_pay_info: Option<LnurlPayInfo>,
        lnurl_withdraw_info: Option<LnurlWithdrawInfo>,
        lnurl_receive_metadata: Option<LnurlReceiveMetadata>,
        conversion_info: Option<ConversionInfo>,
    },
    Withdraw {
        tx_id: String,
        vout: u32,
        destination_address: String,
    },
    Deposit {
        tx_id: String,
        vout: u32,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenTransactionType)]
pub enum TokenTransactionType {
    Transfer,
    Mint,
    Burn,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkInvoicePaymentDetails)]
pub struct SparkInvoicePaymentDetails {
    pub description: Option<String>,
    pub invoice: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkHtlcDetails)]
pub struct SparkHtlcDetails {
    pub payment_hash: String,
    pub preimage: Option<String>,
    pub expiry_time: u64,
    pub status: SparkHtlcStatus,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkHtlcStatus)]
pub enum SparkHtlcStatus {
    WaitingForPreimage,
    PreimageShared,
    Returned,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentMethod)]
pub enum PaymentMethod {
    Lightning,
    Spark,
    Token,
    Deposit,
    Withdraw,
    Unknown,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlPayInfo)]
pub struct LnurlPayInfo {
    pub ln_address: Option<String>,
    pub comment: Option<String>,
    pub domain: Option<String>,
    pub metadata: Option<String>,
    pub processed_success_action: Option<SuccessActionProcessed>,
    pub raw_success_action: Option<SuccessAction>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SuccessActionProcessed)]
pub enum SuccessActionProcessed {
    Aes { result: AesSuccessActionDataResult },
    Message { data: MessageSuccessActionData },
    Url { data: UrlSuccessActionData },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AesSuccessActionDataResult)]
pub enum AesSuccessActionDataResult {
    Decrypted { data: AesSuccessActionDataDecrypted },
    ErrorStatus { reason: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AesSuccessActionDataDecrypted)]
pub struct AesSuccessActionDataDecrypted {
    pub description: String,
    pub plaintext: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::MessageSuccessActionData)]
pub struct MessageSuccessActionData {
    pub message: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UrlSuccessActionData)]
pub struct UrlSuccessActionData {
    pub description: String,
    pub url: String,
    pub matches_callback_domain: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SuccessAction)]
pub enum SuccessAction {
    Aes { data: AesSuccessActionData },
    Message { data: MessageSuccessActionData },
    Url { data: UrlSuccessActionData },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AesSuccessActionData)]
pub struct AesSuccessActionData {
    pub description: String,
    pub ciphertext: String,
    pub iv: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlWithdrawInfo)]
pub struct LnurlWithdrawInfo {
    pub withdraw_url: String,
}

#[derive(Clone)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::Network)]
pub enum Network {
    Mainnet,
    Regtest,
    Signet,
}

impl std::fmt::Display for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Network::Mainnet => write!(f, "Mainnet"),
            Network::Regtest => write!(f, "Regtest"),
            Network::Signet => write!(f, "Signet"),
        }
    }
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Config)]
#[allow(clippy::struct_excessive_bools)]
pub struct Config {
    pub api_key: Option<String>,
    pub network: Network,
    pub sync_interval_secs: u32,
    pub max_deposit_claim_fee: Option<MaxFee>,
    pub lnurl_domain: Option<String>,
    pub prefer_spark_over_lightning: bool,
    pub exit_chain_auto_fetch_enabled: bool,
    pub watchtower_fee_ladder_enabled: Option<bool>,
    pub external_input_parsers: Option<Vec<ExternalInputParser>>,
    pub use_default_external_input_parsers: bool,
    pub real_time_sync_server_url: Option<String>,
    pub private_enabled_default: bool,
    pub leaf_optimization_config: LeafOptimizationConfig,
    pub token_optimization_config: TokenOptimizationConfig,
    pub stable_balance_config: Option<StableBalanceConfig>,
    /// Maximum number of concurrent transfer claims.
    ///
    /// Controls how many pending Spark transfers can be claimed in parallel.
    /// Default is 4. Increase for server environments with high incoming
    /// payment volume to improve throughput.
    pub max_concurrent_claims: u32,
    pub spark_config: Option<SparkConfig>,
    pub background_tasks_enabled: bool,
    /// Routes the connections the SDK opens through a SOCKS5 proxy. Not
    /// supported on WASM: setting this always fails validation, since the
    /// browser owns connection setup and exposes no proxy control.
    pub proxy: Option<ProxyConfig>,
    pub cross_chain_config: Option<CrossChainConfig>,
}

#[derive(Clone)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::ProxyConfig)]
pub struct ProxyConfig {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainConfig)]
pub struct CrossChainConfig {
    pub default_slippage_bps: Option<u32>,
    pub default_target_overpay_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkConfig)]
pub struct SparkConfig {
    pub coordinator_identifier: String,
    pub threshold: u32,
    pub signing_operators: Vec<SparkSigningOperator>,
    pub ssp_config: SparkSspConfig,
    pub expected_withdraw_bond_sats: u64,
    pub expected_withdraw_relative_block_locktime: u64,
    pub max_token_transaction_inputs: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkSigningOperator)]
pub struct SparkSigningOperator {
    pub id: u32,
    pub identifier: String,
    pub address: String,
    pub identity_public_key: String,
    pub ca_cert_pem: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkSspConfig)]
pub struct SparkSspConfig {
    pub base_url: String,
    pub identity_public_key: String,
    pub schema_endpoint: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LeafOptimizationConfig)]
pub struct LeafOptimizationConfig {
    pub auto_enabled: bool,
    pub multiplicity: u8,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenOptimizationConfig)]
pub struct TokenOptimizationConfig {
    pub auto_enabled: bool,
    pub target_output_count: u32,
    pub min_outputs_threshold: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StableBalanceToken)]
pub struct StableBalanceToken {
    pub label: String,
    pub token_identifier: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StableBalanceConfig)]
pub struct StableBalanceConfig {
    pub tokens: Vec<StableBalanceToken>,
    pub default_active_label: Option<String>,
    pub threshold_sats: Option<u64>,
    pub max_slippage_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::MaxFee)]
pub struct MaxFee {
    pub onchain: MaxOnchainFee,
    pub proportional_ppm: Option<u32>,
    pub fixed_sats: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::MaxOnchainFee)]
pub enum MaxOnchainFee {
    Fixed { amount: u64 },
    Rate { sat_per_vbyte: u64 },
    NetworkRecommended { leeway_sat_per_vbyte: u64 },
}

/// Reads a deposit's stored max fee. JS storages keep the object they were
/// given, so ceilings stored before `MaxFee` split out its on-chain part are
/// still `{ type, ...fields, proportionalPpm }`.
fn deserialize_stored_max_fee<'de, D>(deserializer: D) -> Result<Option<MaxFee>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
    enum Flat {
        Fixed {
            amount: u64,
            proportional_ppm: Option<u32>,
        },
        Rate {
            sat_per_vbyte: u64,
            proportional_ppm: Option<u32>,
        },
        NetworkRecommended {
            leeway_sat_per_vbyte: u64,
            proportional_ppm: Option<u32>,
        },
    }

    let value: wasm_bindgen::JsValue = serde_wasm_bindgen::preserve::deserialize(deserializer)?;
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    let is_flat =
        js_sys::Reflect::has(&value, &wasm_bindgen::JsValue::from_str("type")).unwrap_or(false);
    if !is_flat {
        return serde_wasm_bindgen::from_value(value)
            .map(Some)
            .map_err(|e| serde::de::Error::custom(e.to_string()));
    }
    let flat: Flat = deserialize_tagged(serde_wasm_bindgen::Deserializer::from(value))
        .map_err(|e| serde::de::Error::custom(e.to_string()))?;
    let (onchain, proportional_ppm) = match flat {
        Flat::Fixed {
            amount,
            proportional_ppm,
        } => (MaxOnchainFee::Fixed { amount }, proportional_ppm),
        Flat::Rate {
            sat_per_vbyte,
            proportional_ppm,
        } => (MaxOnchainFee::Rate { sat_per_vbyte }, proportional_ppm),
        Flat::NetworkRecommended {
            leeway_sat_per_vbyte,
            proportional_ppm,
        } => (
            MaxOnchainFee::NetworkRecommended {
                leeway_sat_per_vbyte,
            },
            proportional_ppm,
        ),
    };
    Ok(Some(MaxFee {
        onchain,
        proportional_ppm,
        fixed_sats: None,
    }))
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Fee)]
pub enum Fee {
    Fixed { amount: u64 },
    Rate { sat_per_vbyte: u64 },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExternalInputParser)]
pub struct ExternalInputParser {
    pub provider_id: String,
    pub input_regex: String,
    pub parser_url: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CpfpInput)]
pub enum CpfpInput {
    P2wpkh {
        txid: String,
        vout: u32,
        value_sats: u64,
        pubkey: String,
    },
    P2tr {
        txid: String,
        vout: u32,
        value_sats: u64,
        pubkey: String,
    },
    Custom {
        txid: String,
        vout: u32,
        value_sats: u64,
        script_pubkey_hex: String,
        signed_input_weight: u64,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CpfpFundingKind)]
pub enum CpfpFundingKind {
    P2wpkh,
    P2tr,
    Custom {
        script_pubkey_hex: String,
        signed_input_weight: u64,
    },
}

#[derive(Clone, Copy, Default)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::CpfpFundingStrategy)]
pub enum CpfpFundingStrategy {
    #[default]
    PerBranch,
    PerNode,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitLeafSelection)]
pub enum ExitLeafSelection {
    All,
    RecoverableOnly,
    Specific { leaf_ids: Vec<String> },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitTransactionStatus)]
pub enum ExitTransactionStatus {
    Confirmed { block_height: Option<u32> },
    Ready,
    WaitingForDependencies,
    WaitingForTimelock { spendable_at_height: Option<u32> },
    Unverified,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PerBranchFunding)]
pub struct PerBranchFunding {
    pub leaf_id: String,
    pub funding_sats: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitChainState)]
pub struct ExitChainState {
    pub confirmed_nodes: Vec<ConfirmedExitNode>,
    pub refunds: Vec<ExitRefund>,
    pub stopped_leaf_ids: Vec<String>,
    pub unverified_node_ids: Vec<String>,
    pub unverifiable_confirmed_node_ids: Vec<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConfirmedExitNode)]
pub struct ConfirmedExitNode {
    pub node_id: String,
    pub confirmed_by: ExitNodeConfirmation,
    pub block_height: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitNodeConfirmation)]
pub enum ExitNodeConfirmation {
    Cpfp,
    Direct,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitRefund)]
pub struct ExitRefund {
    pub leaf_id: String,
    pub state: ExitRefundState,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExitRefundState)]
pub enum ExitRefundState {
    OnChain {
        tx_hex: String,
        vout: u32,
        value_sats: u64,
        block_height: Option<u32>,
    },
    Swept,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ExportUnilateralExitStateResponse)]
pub struct ExportUnilateralExitStateResponse {
    pub exit_state: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ImportUnilateralExitStateRequest)]
pub struct ImportUnilateralExitStateRequest {
    pub exit_state: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ImportUnilateralExitStateResponse)]
pub struct ImportUnilateralExitStateResponse {
    pub imported_leaves: u32,
    pub skipped_foreign_leaves: u32,
    pub skipped_conflicting_leaves: u32,
    pub skipped_chains: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareRecoverFundsRequest)]
pub struct PrepareRecoverFundsRequest {
    pub fee_rate_sat_per_vbyte: u64,
    pub funding_kind: Option<CpfpFundingKind>,
    pub funding_strategy: Option<CpfpFundingStrategy>,
    pub destination: String,
    pub selection: ExitLeafSelection,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareRecoverFundsResponse)]
pub struct PrepareRecoverFundsResponse {
    pub leaves: Vec<RecoverFundsLeaf>,
    pub skipped: Vec<SkippedLeaf>,
    pub recoverable_value_sats: u64,
    pub total_fee_sats: u64,
    pub cooperative_fee_sats: u64,
    pub cpfp_fee_sats: u64,
    pub fanout_fee_sats: u64,
    pub refund_fee_sats: u64,
    pub sweep_fee_sats: u64,
    pub funding: Option<RecoveryFunding>,
    pub fee_rate_sat_per_vbyte: u64,
    pub destination: String,
    pub exit_chain_state: ExitChainState,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryFunding)]
pub struct RecoveryFunding {
    pub single_utxo_sats: u64,
    pub per_branch: Vec<PerBranchFunding>,
    #[serde(default)]
    pub strategy: CpfpFundingStrategy,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SkippedLeaf)]
pub struct SkippedLeaf {
    pub leaf_id: String,
    pub value_sats: u64,
    pub reason: SkippedLeafReason,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SkippedLeafReason)]
pub enum SkippedLeafReason {
    FeeExceedsValue,
    FundsNotFound,
    Unverified,
    OperatorsUnavailable,
    NotRecoverable { message: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoverFundsLeaf)]
pub struct RecoverFundsLeaf {
    pub leaf_id: String,
    pub value_sats: u64,
    pub method: RecoveryMethod,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryMethod)]
pub enum RecoveryMethod {
    Cooperative,
    Unilateral,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoverFundsRequest)]
pub struct RecoverFundsRequest {
    pub prepared: PrepareRecoverFundsResponse,
    #[serde(default)]
    pub funding_inputs: Vec<CpfpInput>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoverFundsResponse)]
pub struct RecoverFundsResponse {
    pub recoverable_value_sats: u64,
    pub total_fee_sats: u64,
    pub cooperative_fee_sats: u64,
    pub cpfp_fee_sats: u64,
    pub fanout_fee_sats: u64,
    pub refund_fee_sats: u64,
    pub sweep_fee_sats: u64,
    pub leaves: Vec<RecoverFundsLeaf>,
    pub failed: Vec<CooperativeRecoveryFailure>,
    pub transactions: Vec<RecoveryTransaction>,
    pub funding_inputs: Vec<CpfpInput>,
    pub fee_rate_sat_per_vbyte: u64,
    pub destination: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CooperativeRecoveryFailure)]
pub struct CooperativeRecoveryFailure {
    pub leaf_id: String,
    pub output_txid: String,
    pub output_vout: u32,
    pub error: CooperativeRecoveryError,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryTransaction)]
pub struct RecoveryTransaction {
    pub kind: RecoveryTxKind,
    pub node_id: Option<String>,
    pub txid: String,
    pub tx_hex: String,
    pub cpfp_tx_hex: Option<String>,
    pub csv_timelock_blocks: Option<u32>,
    pub depends_on: Vec<String>,
    pub status: ExitTransactionStatus,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryTxKind)]
pub enum RecoveryTxKind {
    Cooperative,
    FanOut,
    Node,
    Refund,
    Sweep,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CheckRecoverFundsRequest)]
pub struct CheckRecoverFundsRequest {
    pub recovery: RecoverFundsResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CheckRecoverFundsResponse)]
pub struct CheckRecoverFundsResponse {
    pub recovery: RecoverFundsResponse,
    pub verdict: RecoveryVerdict,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryVerdict)]
pub enum RecoveryVerdict {
    Valid,
    Done,
    Redo { reason: RecoveryRedoReason },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RecoveryRedoReason)]
pub enum RecoveryRedoReason {
    OnChainStateDiverged,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Credentials)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetInfoRequest)]
pub struct GetInfoRequest {
    pub ensure_synced: Option<bool>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetInfoResponse)]
pub struct GetInfoResponse {
    pub identity_pubkey: String,
    pub balance_sats: u64,
    pub token_balances: HashMap<String, TokenBalance>,
    pub recoverable_funds_sats: u64,
    pub last_sync_error: Option<SyncError>,
    pub last_synced_at: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SyncError)]
pub enum SyncError {
    Network { message: String },
    Generic { message: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenBalance)]
pub struct TokenBalance {
    pub balance: u128,
    pub token_metadata: TokenMetadata,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenMetadata)]
pub struct TokenMetadata {
    pub identifier: String,
    pub issuer_public_key: String,
    pub name: String,
    pub ticker: String,
    pub decimals: u32,
    pub max_supply: u128,
    pub is_freezable: bool,
    pub extra_metadata: Option<Vec<u8>>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentTokenMetadata)]
pub struct PaymentTokenMetadata {
    pub identifier: String,
    pub issuer_public_key: String,
    pub name: String,
    pub ticker: String,
    pub decimals: u32,
    pub max_supply: u128,
    pub is_freezable: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SyncWalletRequest)]
pub struct SyncWalletRequest {}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SyncWalletResponse)]
pub struct SyncWalletResponse {
    pub last_sync_error: Option<SyncError>,
    pub last_synced_at: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11InvoiceDescription)]
pub enum Bolt11InvoiceDescription {
    Memo { memo: String },
    Hash { hash: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ReceivePaymentMethod)]
pub enum ReceivePaymentMethod {
    SparkAddress,
    SparkInvoice {
        amount: Option<u128>,
        token_identifier: Option<String>,
        expiry_time: Option<u64>,
        description: Option<String>,
        sender_public_key: Option<String>,
    },
    BitcoinAddress {
        new_address: Option<bool>,
    },
    Bolt11Invoice {
        description: Bolt11InvoiceDescription,
        amount_sats: Option<u64>,
        expiry_secs: Option<u32>,
        payment_hash: Option<String>,
        receiver_identity_public_key: Option<String>,
        preimage: Option<String>,
        fee_policy: Option<FeePolicy>,
    },
    CrossChain {
        route: CrossChainRoutePair,
        amount: u128,
        destination: Option<SparkAsset>,
        fee_mode: Option<CrossChainFeeMode>,
        max_slippage_bps: Option<u32>,
        target_overpay_bps: Option<u32>,
        refund_address: Option<String>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendOnchainFeeQuote)]
pub struct SendOnchainFeeQuote {
    pub id: String,
    pub expires_at: u64,
    pub speed_fast: SendOnchainSpeedFeeQuote,
    pub speed_medium: SendOnchainSpeedFeeQuote,
    pub speed_slow: SendOnchainSpeedFeeQuote,
    pub is_estimate: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendOnchainSpeedFeeQuote)]
pub struct SendOnchainSpeedFeeQuote {
    pub user_fee_sat: u64,
    pub l1_broadcast_fee_sat: u64,
}

#[derive(Clone, Copy)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainProvider)]
pub enum CrossChainProvider {
    Orchestra,
    Boltz,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainAddressFamily)]
pub enum CrossChainAddressFamily {
    Evm,
    Solana,
    Tron,
    Xrp,
    Zcash,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainRouteFilter)]
pub enum CrossChainRouteFilter {
    Send {
        address_details: CrossChainAddressDetails,
        delivery_method: Option<DeliveryMethod>,
    },
    Receive {
        contract_address: Option<String>,
        delivery_method: Option<DeliveryMethod>,
    },
    PaymentLink {
        address_details: CrossChainAddressDetails,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkAsset)]
pub enum SparkAsset {
    Bitcoin,
    Token { token_identifier: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainRouteLimits)]
pub struct CrossChainRouteLimits {
    pub min_amount: Option<u128>,
    pub max_amount: Option<u128>,
    pub min_usd_cents: Option<u64>,
    pub max_usd_cents: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainAcceptedAsset)]
pub struct CrossChainAcceptedAsset {
    pub asset: SparkAsset,
    pub limits: Option<CrossChainRouteLimits>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::DeliveryMethod)]
pub enum DeliveryMethod {
    Spark,
    Lightning,
    Bitcoin,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainFeeMode)]
pub enum CrossChainFeeMode {
    FeesExcluded,
    FeesIncluded,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainRoutePair)]
pub struct CrossChainRoutePair {
    pub provider: CrossChainProvider,
    pub chain: String,
    #[serde(default)]
    pub chain_id: Option<String>,
    pub asset: String,
    pub contract_address: Option<String>,
    pub decimals: u8,
    pub exact_out_eligible: bool,
    pub accepted_assets: Vec<CrossChainAcceptedAsset>,
    pub delivery_methods: Vec<DeliveryMethod>,
    pub requested_amount: Option<u128>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainProviderContext)]
pub enum CrossChainProviderContext {
    Orchestra {
        quote_id: String,
        deposit_address: String,
        #[serde(default)]
        deposit_amount: u128,
    },
    Boltz {
        swap_id: String,
        invoice: String,
        #[serde(default)]
        invoice_amount_sats: u64,
        max_slippage_bps: u32,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentRequest)]
pub enum PaymentRequest {
    Input {
        input: String,
    },
    CrossChain {
        address: String,
        route: CrossChainRoutePair,
        max_slippage_bps: Option<u32>,
        target_overpay_bps: Option<u32>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LightningFeeQuote)]
pub struct LightningFeeQuote {
    pub serialized_manifest: String,
    pub issuer_signature: String,
    pub expires_at: u64,
    pub payment_msats: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendPaymentMethod)]
pub enum SendPaymentMethod {
    BitcoinAddress {
        address: BitcoinAddressDetails,
        fee_quote: SendOnchainFeeQuote,
    },
    Bolt11Invoice {
        invoice_details: Bolt11InvoiceDetails,
        spark_transfer_fee_sats: Option<u64>,
        lightning_fee_sats: u64,
        fee_quote: Option<LightningFeeQuote>,
    }, // should be replaced with the parsed invoice
    SparkAddress {
        address: String,
        fee: u128,
        token_identifier: Option<String>,
    },
    SparkInvoice {
        spark_invoice_details: SparkInvoiceDetails,
        fee: u128,
        token_identifier: Option<String>,
    },
    CrossChainAddress {
        route: CrossChainRoutePair,
        recipient_address: String,
        amount_in: u128,
        asset_amount_in: u128,
        estimated_out: u128,
        fee_amount: u128,
        service_fee_amount: u128,
        service_fee_asset: Option<String>,
        service_fee_asset_decimals: Option<u32>,
        source_transfer_fee_sats: u64,
        fee_mode: CrossChainFeeMode,
        expires_at: String,
        provider_context: CrossChainProviderContext,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ReceivePaymentRequest)]
pub struct ReceivePaymentRequest {
    pub payment_method: ReceivePaymentMethod,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ReceivePaymentResponse)]
pub struct ReceivePaymentResponse {
    pub payment_request: String,
    pub fee: ReceiveFee,
    pub cross_chain_info: Option<CrossChainReceiveInfo>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ReceiveFee)]
pub enum ReceiveFee {
    Fixed { amount: u128 },
    Rate { bps: u32, fixed_sats: u64 },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CrossChainReceiveInfo)]
pub struct CrossChainReceiveInfo {
    pub quote_id: String,
    pub deposit_address: String,
    pub deposit_amount: u128,
    pub expected_received_amount: u128,
    pub destination_asset: String,
    pub token_identifier: Option<String>,
    pub service_fee_amount: u128,
    pub service_fee_asset: Option<String>,
    pub service_fee_asset_decimals: Option<u32>,
    pub expires_at: u64,
}

#[derive(Clone, Copy, Default)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::FeePolicy)]
pub enum FeePolicy {
    /// Fees are added on top of the specified amount (default behavior).
    #[default]
    FeesExcluded,
    /// Fees are deducted from the specified amount.
    FeesIncluded,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareLnurlPayRequest)]
pub struct PrepareLnurlPayRequest {
    pub amount: u128,
    pub comment: Option<String>,
    pub pay_request: LnurlPayRequestDetails,
    pub validate_success_action_url: Option<bool>,
    pub token_identifier: Option<String>,
    pub conversion_options: Option<ConversionOptions>,
    pub fee_policy: Option<FeePolicy>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareLnurlPayResponse)]
pub struct PrepareLnurlPayResponse {
    pub amount_sats: u64,
    pub comment: Option<String>,
    pub pay_request: LnurlPayRequestDetails,
    pub fee_sats: u64,
    pub invoice_details: Bolt11InvoiceDetails,
    pub success_action: Option<SuccessAction>,
    pub conversion_estimate: Option<ConversionEstimate>,
    pub fee_policy: FeePolicy,
    pub fee_quote: Option<LightningFeeQuote>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlPayRequest)]
pub struct LnurlPayRequest {
    pub prepare_response: PrepareLnurlPayResponse,
    pub idempotency_key: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlPayResponse)]
pub struct LnurlPayResponse {
    pub payment: Payment,
    pub success_action: Option<SuccessActionProcessed>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuildUnsignedLnurlPayPackageRequest)]
pub struct BuildUnsignedLnurlPayPackageRequest {
    pub prepare_response: PrepareLnurlPayResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PublishSignedLnurlPayPackageRequest)]
pub struct PublishSignedLnurlPayPackageRequest {
    pub signed_package: SignedTransferPackage,
}

#[allow(clippy::large_enum_variant)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::PublishSignedLnurlPayResponse)]
pub enum PublishSignedLnurlPayResponse {
    SwapCompleted,
    PaymentSent { response: LnurlPayResponse },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlWithdrawRequest)]
pub struct LnurlWithdrawRequest {
    pub amount_sats: u64,
    pub withdraw_request: LnurlWithdrawRequestDetails,
    pub completion_timeout_secs: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlWithdrawResponse)]
pub struct LnurlWithdrawResponse {
    pub payment_request: String,
    pub payment: Option<Payment>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "a binding enum, which cannot box its variants"
)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::UnsignedTransferPackage)]
pub enum UnsignedTransferPackage {
    Swap {
        prepare_transfer: crate::signer::ExternalPrepareTransferRequest,
        target_amounts: Vec<u64>,
        amount_sat: u64,
        fee_sat: u64,
    },
    Transfer {
        prepare_transfer: crate::signer::ExternalPrepareTransferRequest,
        amount_sat: u64,
        fee_sat: u64,
        target: TransferTarget,
        sign_quote: Option<crate::signer::ExternalSignQuoteRequest>,
    },
    Token {
        prepare_token_transaction: crate::signer::ExternalPrepareTokenTransactionRequest,
        token_context: Vec<u8>,
        token_identifier: String,
        amount: u128,
        fee: u128,
        is_swap: bool,
    },
    TokenBatch {
        prepare_token_transaction: crate::signer::ExternalPrepareTokenTransactionRequest,
        token_context: Vec<u8>,
        totals: Vec<BatchTotal>,
        is_swap: bool,
    },
    TokenPull {
        prepare_token_transaction: crate::signer::ExternalPrepareTokenTransactionRequest,
        pull_context: Vec<u8>,
        payer_address: String,
        token_identifier: String,
        receivers: Vec<PullReceiver>,
        amount: u128,
        expiry_time: u64,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TransferTarget)]
pub enum TransferTarget {
    Spark {
        address: String,
        spark_invoice: Option<String>,
    },
    Lightning {
        bolt11: String,
        lnurl_pay: Option<LnurlPayContext>,
        fee_policy: FeePolicy,
        completion_timeout_secs: Option<u32>,
        fee_quote: Option<LightningFeeQuote>,
    },
    CoopExit {
        address: String,
        fee_quote: SendOnchainFeeQuote,
        confirmation_speed: OnchainConfirmationSpeed,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlPayContext)]
pub struct LnurlPayContext {
    pub pay_request: LnurlPayRequestDetails,
    pub comment: Option<String>,
    pub success_action: Option<SuccessAction>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SignedTransferPackage)]
pub struct SignedTransferPackage {
    pub unsigned: UnsignedTransferPackage,
    pub signature: TransferSignature,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TransferSignature)]
pub enum TransferSignature {
    Transfer {
        signed: crate::signer::ExternalPreparedTransfer,
        signed_quote: Option<crate::signer::ExternalSignedQuote>,
    },
    Token {
        signed: crate::signer::ExternalPreparedTokenTransaction,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuildTransferPackageOptions)]
pub enum BuildTransferPackageOptions {
    BitcoinAddress {
        confirmation_speed: OnchainConfirmationSpeed,
    },
    Bolt11Invoice {
        prefer_spark: bool,
        completion_timeout_secs: Option<u32>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuildUnsignedTransferPackageRequest)]
pub struct BuildUnsignedTransferPackageRequest {
    pub prepare_response: PrepareSendPaymentResponse,
    pub options: Option<BuildTransferPackageOptions>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareSendPaymentRequest)]
pub struct PrepareSendPaymentRequest {
    pub payment_request: PaymentRequest,
    pub amount: Option<u128>,
    pub token_identifier: Option<String>,
    pub conversion_options: Option<ConversionOptions>,
    pub fee_policy: Option<FeePolicy>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareSendPaymentResponse)]
pub struct PrepareSendPaymentResponse {
    pub payment_method: SendPaymentMethod,
    pub amount: u128,
    pub token_identifier: Option<String>,
    pub conversion_estimate: Option<ConversionEstimate>,
    pub fee_policy: FeePolicy,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::OnchainConfirmationSpeed)]
pub enum OnchainConfirmationSpeed {
    Fast,
    Medium,
    Slow,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendPaymentOptions)]
pub enum SendPaymentOptions {
    BitcoinAddress {
        confirmation_speed: OnchainConfirmationSpeed,
    },
    Bolt11Invoice {
        prefer_spark: bool,
        completion_timeout_secs: Option<u32>,
    },
    SparkAddress {
        htlc_options: Option<SparkHtlcOptions>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkHtlcOptions)]
pub struct SparkHtlcOptions {
    pub payment_hash: String,
    pub expiry_duration_secs: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendPaymentRequest)]
pub struct SendPaymentRequest {
    pub prepare_response: PrepareSendPaymentResponse,
    pub options: Option<SendPaymentOptions>,
    pub idempotency_key: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BatchRecipient)]
pub struct BatchRecipient {
    pub payment_request: String,
    pub amount: Option<u128>,
    pub token_identifier: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareSendBatchRequest)]
pub struct PrepareSendBatchRequest {
    pub recipients: Vec<BatchRecipient>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BatchDestination)]
pub enum BatchDestination {
    SparkAddress {
        address: String,
    },
    SparkInvoice {
        invoice_details: SparkInvoiceDetails,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ResolvedBatchRecipient)]
pub struct ResolvedBatchRecipient {
    pub destination: BatchDestination,
    pub amount: u128,
    pub token_identifier: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BatchTotal)]
pub struct BatchTotal {
    pub token_identifier: Option<String>,
    pub amount: u128,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PrepareSendBatchResponse)]
pub struct PrepareSendBatchResponse {
    pub recipients: Vec<ResolvedBatchRecipient>,
    pub totals: Vec<BatchTotal>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendBatchRequest)]
pub struct SendBatchRequest {
    pub prepare_response: PrepareSendBatchResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendBatchResponse)]
pub struct SendBatchResponse {
    pub payments: Vec<Payment>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuildUnsignedBatchPackageRequest)]
pub struct BuildUnsignedBatchPackageRequest {
    pub prepare_response: PrepareSendBatchResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PublishSignedTransferPackageRequest)]
pub struct PublishSignedTransferPackageRequest {
    pub signed_package: SignedTransferPackage,
}

#[allow(clippy::large_enum_variant)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::PublishSignedTransferPackageResponse)]
pub enum PublishSignedTransferPackageResponse {
    SwapCompleted,
    PaymentSent { payment: Payment },
    PaymentsSent { payments: Vec<Payment> },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SendPaymentResponse)]
pub struct SendPaymentResponse {
    pub payment: Payment,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentDetailsFilter)]
pub enum PaymentDetailsFilter {
    Spark {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
        conversion_refund_needed: Option<bool>,
    },
    Token {
        conversion_refund_needed: Option<bool>,
        tx_hash: Option<String>,
        tx_type: Option<TokenTransactionType>,
    },
    Lightning {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionFilter)]
pub enum ConversionFilter {
    AmmRefundNeeded,
    OrchestraPending,
    AmmUnsettled,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StoragePaymentDetailsFilter)]
pub enum StoragePaymentDetailsFilter {
    Spark {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
        conversion_filter: Option<ConversionFilter>,
    },
    Token {
        conversion_filter: Option<ConversionFilter>,
        tx_hash: Option<String>,
        tx_type: Option<TokenTransactionType>,
    },
    Lightning {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
        conversion_filter: Option<ConversionFilter>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListPaymentsRequest)]
pub struct ListPaymentsRequest {
    pub type_filter: Option<Vec<PaymentType>>,
    pub status_filter: Option<Vec<PaymentStatus>>,
    pub asset_filter: Option<AssetFilter>,
    pub payment_details_filter: Option<Vec<PaymentDetailsFilter>>,
    pub from_timestamp: Option<u64>,
    pub to_timestamp: Option<u64>,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
    pub sort_ascending: Option<bool>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StorageListPaymentsRequest)]
pub struct StorageListPaymentsRequest {
    pub type_filter: Option<Vec<PaymentType>>,
    pub status_filter: Option<Vec<PaymentStatus>>,
    pub asset_filter: Option<AssetFilter>,
    pub payment_details_filter: Option<Vec<StoragePaymentDetailsFilter>>,
    pub conversion_status_filter: Option<Vec<ConversionStatus>>,
    pub from_timestamp: Option<u64>,
    pub to_timestamp: Option<u64>,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
    pub sort_ascending: Option<bool>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AssetFilter)]
pub enum AssetFilter {
    Bitcoin,
    Token { token_identifier: Option<String> },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListPaymentsResponse)]
pub struct ListPaymentsResponse {
    pub payments: Vec<Payment>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetPaymentRequest)]
pub struct GetPaymentRequest {
    pub payment_id: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetPaymentResponse)]
pub struct GetPaymentResponse {
    pub payment: Payment,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchLightningSendStatusRequest)]
pub struct FetchLightningSendStatusRequest {
    pub invoice: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchLightningSendStatusResponse)]
pub struct FetchLightningSendStatusResponse {
    pub status: Option<PaymentStatus>,
    pub preimage: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LogEntry)]
pub struct LogEntry {
    pub line: String,
    pub level: String,
    pub instance_id: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentMetadata)]
pub struct PaymentMetadata {
    pub parent_payment_id: Option<String>,
    pub lnurl_pay_info: Option<LnurlPayInfo>,
    pub lnurl_withdraw_info: Option<LnurlWithdrawInfo>,
    pub lnurl_description: Option<String>,
    pub conversion_info: Option<ConversionInfo>,
    pub conversion_status: Option<ConversionStatus>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SetLnurlMetadataItem)]
pub struct SetLnurlMetadataItem {
    pub payment_hash: String,
    pub sender_comment: Option<String>,
    pub nostr_zap_request: Option<String>,
    pub nostr_zap_receipt: Option<String>,
    pub lightning_address: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UpdateDepositPayload)]
pub enum UpdateDepositPayload {
    ClaimError {
        error: DepositClaimError,
    },
    Refund {
        refund_txid: String,
        refund_tx: String,
        state: RefundState,
    },
    InstantClaim {
        status: InstantClaimStatus,
    },
    RefundBroadcastState {
        refund_txid: String,
        state: RefundState,
    },
    MaxClaimFee {
        max_fee: Option<MaxFee>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::WatchedDepositAddress)]
pub struct WatchedDepositAddress {
    pub address: String,
    pub issued_at: u64,
    pub seen: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UpdateWatchedAddressPayload)]
pub enum UpdateWatchedAddressPayload {
    Watch { issued_at: u64 },
    Seen,
    Unwatch { issued_at: u64 },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ChainTransaction)]
pub struct ChainTransaction {
    pub txid: String,
    pub block_height: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StoredWatchtowerExitOutput)]
pub struct StoredWatchtowerExitOutput {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub script_pubkey: String,
    pub block_height: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::WatchtowerExitRecovery)]
pub struct WatchtowerExitRecovery {
    pub txid: String,
    pub transaction_hex: String,
    pub output_amount_sats: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LeafRecovery)]
pub struct LeafRecovery {
    pub leaf_id: String,
    pub chain_checked_at: Option<u64>,
    pub watchtower_exit_output: Option<StoredWatchtowerExitOutput>,
    pub watchtower_exit_recoveries: Vec<WatchtowerExitRecovery>,
    pub watchtower_exit_spend: Option<ChainTransaction>,
    pub unilateral_exit_sweep: Option<ChainTransaction>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UpdateLeafRecovery)]
pub struct UpdateLeafRecovery {
    pub leaf_id: String,
    pub chain_checked_at: Option<u64>,
    pub watchtower_exit_output: Option<StoredWatchtowerExitOutput>,
    pub watchtower_exit_recovery: Option<WatchtowerExitRecovery>,
    pub watchtower_exit_spend: Option<ChainTransaction>,
    pub unilateral_exit_sweep: Option<ChainTransaction>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CheckLightningAddressRequest)]
pub struct CheckLightningAddressRequest {
    pub username: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RegisterLightningAddressRequest)]
pub struct RegisterLightningAddressRequest {
    pub username: String,
    pub description: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TransferAuthorization)]
pub struct TransferAuthorization {
    pub username: String,
    pub pubkey: String,
    pub signature: String,
    pub domain: String,
    pub timestamp: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AuthorizeTransferRequest)]
pub struct AuthorizeTransferRequest {
    pub transferee_pubkey: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimTransferRequest)]
pub struct ClaimTransferRequest {
    pub authorization: TransferAuthorization,
    pub description: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlInfo)]
pub struct LnurlInfo {
    pub url: String,
    pub bech32: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LightningAddressInfo)]
pub struct LightningAddressInfo {
    pub description: String,
    pub lightning_address: String,
    pub lnurl: LnurlInfo,
    pub username: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListFiatCurrenciesResponse)]
pub struct ListFiatCurrenciesResponse {
    pub currencies: Vec<FiatCurrency>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListFiatRatesResponse)]
pub struct ListFiatRatesResponse {
    pub rates: Vec<Rate>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Rate)]
pub struct Rate {
    pub coin: String,
    pub value: f64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FiatCurrency)]
pub struct FiatCurrency {
    pub id: String,
    pub info: CurrencyInfo,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CurrencyInfo)]
pub struct CurrencyInfo {
    pub name: String,
    pub fraction_size: u32,
    pub spacing: Option<u32>,
    pub symbol: Option<Symbol>,
    pub uniq_symbol: Option<Symbol>,
    pub localized_name: Vec<LocalizedName>,
    pub locale_overrides: Vec<LocaleOverrides>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LocaleOverrides)]
pub struct LocaleOverrides {
    pub locale: String,
    pub spacing: Option<u32>,
    pub symbol: Symbol,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LocalizedName)]
pub struct LocalizedName {
    pub locale: String,
    pub name: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Symbol)]
pub struct Symbol {
    pub grapheme: Option<String>,
    pub template: Option<String>,
    pub rtl: Option<bool>,
    pub position: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetTokensMetadataRequest)]
pub struct GetTokensMetadataRequest {
    pub token_identifiers: Vec<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetTokensMetadataResponse)]
pub struct GetTokensMetadataResponse {
    pub tokens_metadata: Vec<TokenMetadata>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Session)]
pub struct Session {
    pub token: String,
    pub expiration: u64,
    pub refresh_token: Option<String>,
    pub refresh_token_expiration: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SessionStoreError)]
pub enum SessionStoreError {
    NotFound,
    Generic(String),
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ProvisionalPayment)]
pub struct ProvisionalPayment {
    pub payment_id: String,
    pub amount: u128,
    pub details: ProvisionalPaymentDetails,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ProvisionalPaymentDetails)]
pub enum ProvisionalPaymentDetails {
    Bitcoin {
        withdrawal_address: String,
    },
    Lightning {
        invoice: String,
    },
    Spark {
        pay_request: String,
    },
    Token {
        token_id: String,
        pay_request: String,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PaymentIdUpdate)]
pub struct PaymentIdUpdate {
    pub provisional_payment_id: String,
    pub final_payment_id: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SignMessageRequest)]
pub struct SignMessageRequest {
    pub message: String,
    pub compact: bool,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SignMessageResponse)]
pub struct SignMessageResponse {
    pub pubkey: String,
    pub signature: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CheckMessageRequest)]
pub struct CheckMessageRequest {
    pub message: String,
    pub pubkey: String,
    pub signature: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CheckMessageResponse)]
pub struct CheckMessageResponse {
    pub is_valid: bool,
}

// Sync types
#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::RecordId)]
pub struct RecordId {
    pub r#type: String,
    pub data_id: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::UnversionedRecordChange)]
pub struct UnversionedRecordChange {
    pub id: RecordId,
    pub schema_version: String,
    pub updated_fields: HashMap<String, String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::RecordChange)]
pub struct RecordChange {
    pub id: RecordId,
    pub schema_version: String,
    pub updated_fields: HashMap<String, String>,
    pub local_revision: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::Record)]
pub struct Record {
    pub id: RecordId,
    pub revision: u64,
    pub schema_version: String,
    pub data: HashMap<String, String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::IncomingChange)]
pub struct IncomingChange {
    pub new_state: Record,
    pub old_state: Option<Record>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::sync_storage::OutgoingChange)]
pub struct OutgoingChange {
    pub change: RecordChange,
    pub parent: Option<Record>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UserSettings)]
pub struct UserSettings {
    pub spark_private_mode_enabled: bool,
    pub stable_balance_active_label: Option<String>,
    pub spark_master_identity_public_key: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StableBalanceActiveLabel)]
pub enum StableBalanceActiveLabel {
    Set { label: String },
    Unset,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkMasterIdentityPublicKey)]
pub enum SparkMasterIdentityPublicKey {
    Set { public_key: String },
    Unset,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UpdateUserSettingsRequest)]
pub struct UpdateUserSettingsRequest {
    pub spark_private_mode_enabled: Option<bool>,
    pub stable_balance_active_label: Option<StableBalanceActiveLabel>,
    pub spark_master_identity_public_key: Option<SparkMasterIdentityPublicKey>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimHtlcPaymentRequest)]
pub struct ClaimHtlcPaymentRequest {
    pub preimage: String,
    pub transfer_id: Option<String>,
    pub min_amount_sats: Option<u64>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ClaimHtlcPaymentResponse)]
pub struct ClaimHtlcPaymentResponse {
    pub payment: Payment,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchHtlcPaymentsRequest)]
pub struct FetchHtlcPaymentsRequest {
    pub payment_hash: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::HtlcPayment)]
pub struct HtlcPayment {
    pub id: String,
    pub payment_type: PaymentType,
    pub amount_sats: u64,
    pub timestamp: u64,
    pub htlc_details: SparkHtlcDetails,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchHtlcPaymentsResponse)]
pub struct FetchHtlcPaymentsResponse {
    pub payments: Vec<HtlcPayment>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::LnurlReceiveMetadata)]
pub struct LnurlReceiveMetadata {
    pub nostr_zap_request: Option<String>,
    pub nostr_zap_receipt: Option<String>,
    pub sender_comment: Option<String>,
    pub lightning_address: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::OptimizationMode)]
pub enum OptimizationMode {
    Full,
    SingleRound,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::OptimizeLeavesRequest)]
pub struct OptimizeLeavesRequest {
    pub mode: OptimizationMode,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::OptimizationOutcome)]
pub enum OptimizationOutcome {
    Completed { rounds_executed: u32 },
    InProgress,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::OptimizeLeavesResponse)]
pub struct OptimizeLeavesResponse {
    pub outcome: OptimizationOutcome,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionEstimate)]
pub struct ConversionEstimate {
    pub options: ConversionOptions,
    pub amount_in: u128,
    pub amount_out: u128,
    pub fee: u128,
    pub amount_adjustment: Option<AmountAdjustmentReason>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionPurpose)]
pub enum ConversionPurpose {
    OngoingPayment { payment_request: String },
    SelfTransfer,
    AutoConversion,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AmountAdjustmentReason)]
pub enum AmountAdjustmentReason {
    FlooredToMinLimit,
    IncreasedToAvoidDust,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SwapDegradation)]
pub enum SwapDegradation {
    BelowMinimum,
    UnexpectedAsset,
    MissingInfo,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionStatus)]
pub enum ConversionStatus {
    Pending,
    Completed,
    Failed,
    RefundNeeded,
    Refunded,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionInfo)]
pub enum ConversionInfo {
    Amm {
        pool_id: String,
        conversion_id: String,
        status: ConversionStatus,
        fee: Option<u128>,
        purpose: Option<ConversionPurpose>,
        #[serde(default)]
        amount_adjustment: Option<AmountAdjustmentReason>,
        #[serde(default)]
        degradation: Option<SwapDegradation>,
    },
    Orchestra {
        chain: String,
        #[serde(default)]
        chain_id: Option<String>,
        #[serde(default)]
        asset: String,
        #[serde(default)]
        asset_contract: Option<String>,
        recipient_address: String,
        asset_amount_in: Option<u128>,
        estimated_out: u128,
        delivered_amount: Option<u128>,
        #[serde(default)]
        external_tx_hash: Option<String>,
        #[serde(default)]
        refund_tx_hash: Option<String>,
        status: ConversionStatus,
        fee_amount: Option<u128>,
        service_fee_amount: Option<u128>,
        #[serde(default)]
        service_fee_asset: Option<String>,
        #[serde(default)]
        service_fee_asset_decimals: Option<u32>,
        asset_decimals: u32,
        order_id: String,
        quote_id: String,
        #[serde(default)]
        read_token: Option<String>,
    },
    Boltz {
        chain: String,
        #[serde(default)]
        chain_id: Option<String>,
        #[serde(default)]
        asset: String,
        #[serde(default)]
        asset_contract: Option<String>,
        recipient_address: String,
        asset_amount_in: Option<u128>,
        estimated_out: u128,
        delivered_amount: Option<u128>,
        status: ConversionStatus,
        fee_amount: Option<u128>,
        service_fee_amount: Option<u128>,
        #[serde(default)]
        service_fee_asset: Option<String>,
        asset_decimals: u32,
        swap_id: String,
        invoice: String,
        invoice_amount_sats: u64,
        #[serde(default)]
        bridge_ref: Option<String>,
        max_slippage_bps: u32,
        #[serde(default)]
        quote_degraded: bool,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionOptions)]
pub struct ConversionOptions {
    pub conversion_type: ConversionType,
    pub max_slippage_bps: Option<u32>,
    pub completion_timeout_secs: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ConversionType)]
pub enum ConversionType {
    FromBitcoin,
    ToBitcoin { from_token_identifier: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchConversionLimitsRequest)]
pub struct FetchConversionLimitsRequest {
    pub conversion_type: ConversionType,
    pub token_identifier: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::FetchConversionLimitsResponse)]
pub struct FetchConversionLimitsResponse {
    pub min_from_amount: Option<u128>,
    pub min_to_amount: Option<u128>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ServiceStatus)]
pub enum ServiceStatus {
    Operational,
    Degraded,
    Partial,
    Unknown,
    Major,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::SparkStatus)]
pub struct SparkStatus {
    pub status: ServiceStatus,
    pub last_updated: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuyBitcoinRequest)]
pub enum BuyBitcoinRequest {
    Moonpay {
        delivery: Option<MoonpayDelivery>,
        redirect_url: Option<String>,
    },
    CashApp {
        amount_sats: u64,
    },
    MtPelerin {
        amount: MtPelerinAmount,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::MoonpayDelivery)]
pub enum MoonpayDelivery {
    Bitcoin {
        amount_sat: Option<u64>,
    },
    CrossChain {
        amount: u128,
        fee_mode: Option<CrossChainFeeMode>,
    },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::MtPelerinAmount)]
pub enum MtPelerinAmount {
    Destination { amount_sats: u64 },
    Source { amount: u64, currency: String },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuyBitcoinResponse)]
pub struct BuyBitcoinResponse {
    pub url: String,
    pub cross_chain_info: Option<CrossChainReceiveInfo>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RefundPendingConversionsResponse)]
pub struct RefundPendingConversionsResponse {
    pub refunded: u32,
    pub skipped: u32,
    pub failed: u32,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PreparePaymentLinkRequest)]
pub struct PreparePaymentLinkRequest {
    pub address: String,
    pub route: CrossChainRoutePair,
    pub amount: u128,
    pub fee_policy: Option<FeePolicy>,
    pub max_slippage_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PreparePaymentLinkResponse)]
pub struct PreparePaymentLinkResponse {
    pub url: String,
    pub amount_sats: u64,
    pub estimated_out: u128,
    pub asset: String,
    pub service_fee_amount: u128,
    pub service_fee_asset: Option<String>,
    pub service_fee_asset_decimals: Option<u32>,
    pub expires_at: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeFromCashAppRequest)]
pub struct BridgeFromCashAppRequest {
    pub address: String,
    pub route: CrossChainRoutePair,
    pub amount: u128,
    pub fee_policy: Option<FeePolicy>,
    pub max_slippage_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeFromCashAppResponse)]
pub struct BridgeFromCashAppResponse {
    pub url: String,
    pub amount_sats: u64,
    pub estimated_out: u128,
    pub asset: String,
    pub service_fee_amount: u128,
    pub service_fee_asset: Option<String>,
    pub service_fee_asset_decimals: Option<u32>,
    pub expires_at: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeToCashAppRequest)]
pub struct BridgeToCashAppRequest {
    pub recipient: String,
    pub route: CrossChainRoutePair,
    pub amount: u128,
    pub fee_policy: Option<FeePolicy>,
    pub refund_address: String,
    pub max_slippage_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeToCashAppResponse)]
pub struct BridgeToCashAppResponse {
    pub payment_request: String,
    pub info: CrossChainReceiveInfo,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgingConfig)]
pub struct BridgingConfig {
    pub api_key: String,
    /// Not supported on WASM: setting this always fails validation.
    pub proxy: Option<ProxyConfig>,
    pub cross_chain_config: Option<CrossChainConfig>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetBridgeRoutesRequest)]
pub struct GetBridgeRoutesRequest {
    pub recipient: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetBridgeRoutesResponse)]
pub struct GetBridgeRoutesResponse {
    pub routes: Vec<BridgeRoutePair>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeRoutePair)]
pub struct BridgeRoutePair {
    pub provider: CrossChainProvider,
    pub source: BridgeRoutePairSide,
    pub destination: BridgeRoutePairSide,
    pub limits: Option<CrossChainRouteLimits>,
    pub amount_side: BridgeAmountSide,
    pub requested_amount: Option<u128>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeAmountSide)]
pub enum BridgeAmountSide {
    Source,
    Destination,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeRoutePairSide)]
pub struct BridgeRoutePairSide {
    pub chain: String,
    pub chain_id: Option<String>,
    pub asset: String,
    pub contract_address: Option<String>,
    pub decimals: u8,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CreateBridgeRequest)]
pub struct CreateBridgeRequest {
    pub recipient: String,
    pub route: BridgeRoutePair,
    pub amount: Option<u128>,
    pub refund_address: Option<String>,
    pub fee_policy: Option<FeePolicy>,
    pub max_slippage_bps: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CreateBridgeResponse)]
pub struct CreateBridgeResponse {
    pub bridge_id: String,
    pub status_token: Option<String>,
    pub payment_request: String,
    pub info: CrossChainReceiveInfo,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetBridgeStatusRequest)]
pub struct GetBridgeStatusRequest {
    pub bridge_id: String,
    pub status_token: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BridgeStatus)]
pub enum BridgeStatus {
    Created,
    Pending,
    Refunding,
    Completed,
    Refunded,
    Failed,
    Expired,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::GetBridgeStatusResponse)]
pub struct GetBridgeStatusResponse {
    pub status: BridgeStatus,
    pub provider_status: Option<String>,
    pub order_id: Option<String>,
    pub amount_in: Option<u128>,
    pub amount_out: Option<u128>,
    pub deposit_tx_hash: Option<String>,
    pub delivery_tx_hash: Option<String>,
    pub delivery_payment_hash: Option<String>,
    pub refund_tx_hash: Option<String>,
    pub error_code: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Contact)]
pub struct Contact {
    pub id: String,
    pub name: String,
    pub payment_identifier: String,
    pub created_at: u64,
    pub updated_at: u64,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::AddContactRequest)]
pub struct AddContactRequest {
    pub name: String,
    pub payment_identifier: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UpdateContactRequest)]
pub struct UpdateContactRequest {
    pub id: String,
    pub name: String,
    pub payment_identifier: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListContactsRequest)]
pub struct ListContactsRequest {
    pub offset: Option<u32>,
    pub limit: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenAllowanceLimit)]
pub enum TokenAllowanceLimit {
    Unlimited,
    Amount { amount: u128 },
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CreateTokenAllowanceRequest)]
pub struct CreateTokenAllowanceRequest {
    pub spender_address: String,
    pub token_identifier: String,
    pub max_per_payment: TokenAllowanceLimit,
    pub max_total: TokenAllowanceLimit,
    pub expiry_time: u64,
    pub allowed_recipients: Vec<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::CreateTokenAllowanceResponse)]
pub struct CreateTokenAllowanceResponse {
    pub allowance: TokenAllowance,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RevokeTokenAllowanceRequest)]
pub struct RevokeTokenAllowanceRequest {
    pub allowance_id: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenAllowanceRole)]
pub enum TokenAllowanceRole {
    Owner,
    Spender,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListTokenAllowancesRequest)]
pub struct ListTokenAllowancesRequest {
    pub role: TokenAllowanceRole,
    pub counterparty_address: Option<String>,
    pub token_identifier: Option<String>,
    pub include_inactive: Option<bool>,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::ListTokenAllowancesResponse)]
pub struct ListTokenAllowancesResponse {
    pub allowances: Vec<TokenAllowance>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenAllowanceStatus)]
pub enum TokenAllowanceStatus {
    Active,
    Exhausted,
    Expired,
    Revoked,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::TokenAllowance)]
pub struct TokenAllowance {
    pub id: String,
    pub owner_address: String,
    pub spender_address: String,
    pub token_identifier: String,
    pub max_per_payment: TokenAllowanceLimit,
    pub max_total: TokenAllowanceLimit,
    pub spent_amount: u128,
    pub allowed_recipients: Vec<String>,
    pub expiry_time: u64,
    pub created_at: u64,
    pub revoked_at: Option<u64>,
    pub status: TokenAllowanceStatus,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PullReceiver)]
pub struct PullReceiver {
    pub amount: u128,
    pub receiver_address: Option<String>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PreparePullPaymentRequest)]
pub struct PreparePullPaymentRequest {
    pub payer_address: String,
    pub token_identifier: String,
    pub receivers: Vec<PullReceiver>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PreparePullPaymentResponse)]
pub struct PreparePullPaymentResponse {
    pub payer_address: String,
    pub token_identifier: String,
    pub receivers: Vec<PullReceiver>,
    pub amount: u128,
    pub allowance_id: String,
    pub expiry_time: u64,
    pub pull_context: Vec<u8>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PullPaymentRequest)]
pub struct PullPaymentRequest {
    pub prepare_response: PreparePullPaymentResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PullPaymentResponse)]
pub struct PullPaymentResponse {
    pub tx_hash: String,
    pub status: PaymentStatus,
    pub payment: Option<Payment>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::BuildUnsignedPullPackageRequest)]
pub struct BuildUnsignedPullPackageRequest {
    pub prepare_response: PreparePullPaymentResponse,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::PublishSignedPullPackageRequest)]
pub struct PublishSignedPullPackageRequest {
    pub signed_package: SignedTransferPackage,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::StoredCrossChainSwap)]
pub struct StoredCrossChainSwap {
    pub provider: String,
    pub id: String,
    pub is_terminal: bool,
    pub updated_at: u64,
    pub data: String,
    pub secrets: String,
}

#[allow(clippy::enum_variant_names)]
#[macros::extern_wasm_bindgen(breez_sdk_spark::WebhookEventType)]
pub enum WebhookEventType {
    LightningReceiveFinished,
    LightningSendFinished,
    CoopExitFinished,
    StaticDepositFinished,
    Unknown(String),
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::Webhook)]
pub struct Webhook {
    pub id: String,
    pub url: String,
    pub event_types: Vec<WebhookEventType>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RegisterWebhookRequest)]
pub struct RegisterWebhookRequest {
    pub url: String,
    pub secret: String,
    pub event_types: Vec<WebhookEventType>,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::RegisterWebhookResponse)]
pub struct RegisterWebhookResponse {
    pub webhook_id: String,
}

#[macros::extern_wasm_bindgen(breez_sdk_spark::UnregisterWebhookRequest)]
pub struct UnregisterWebhookRequest {
    pub webhook_id: String,
}

#[cfg(test)]
mod tests;
