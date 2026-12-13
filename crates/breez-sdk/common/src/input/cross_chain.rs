//! Cross-chain address detection and URI parsing.
//!
//! This module lives in `breez-sdk-common` so it has **zero** provider
//! dependencies (no flashnet, no Orchestra client). It handles:
//!
//! * Detecting whether a bare string is an EVM, Solana, Tron, XRP or Zcash
//!   address.
//! * Parsing canonical URIs of the form
//!   `ethereum:<addr>?chain=base&asset=usdc&amount=1000`.
//!
//! Chain and asset are passed through as plain strings: the SDK does not
//! maintain a curated enum of supported chains/assets. Route availability
//! is checked at prepare time via `get_cross_chain_routes()`.

use serde::{Deserialize, Serialize};

use super::{error::CrossChainUriError, models::CrossChainAmount};

// ---------------------------------------------------------------------------
// Address family + route pair types
// ---------------------------------------------------------------------------

/// Address family determines which chains a recipient address can belong to.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CrossChainAddressFamily {
    /// Ethereum-compatible (checksummed or lowercase hex, 0x-prefixed, 20 bytes).
    Evm,
    /// Solana (base58, 32 bytes).
    Solana,
    /// Tron (base58check, `T` prefix).
    Tron,
    /// XRP Ledger classic address (base58check in the Ripple alphabet, `r`
    /// prefix). X-addresses, which carry a destination tag, are not detected.
    Xrp,
    /// Zcash transparent address (base58check, `t1` or `t3` prefix).
    Zcash,
}

impl CrossChainAddressFamily {
    /// The canonical URI scheme for this family.
    pub fn canonical_scheme(self) -> &'static str {
        match self {
            Self::Evm => "ethereum",
            Self::Solana => "solana",
            Self::Tron => "tron",
            Self::Xrp => "xrpl",
            Self::Zcash => "zcash",
        }
    }

    /// Whether a route is compatible with this address family.
    ///
    /// For **EVM**, a route matches if the chain is `"ethereum"` (native ETH)
    /// or the route's `contract_address` is detected as an EVM address
    /// (`0x` + 40 hex chars). This avoids false positives for non-EVM chains
    /// like `"bitcoin"` or `"spark"` that lack EVM contract addresses.
    ///
    /// For **Solana**, **Tron**, **XRP** and **Zcash**, matching is by chain
    /// name only.
    pub fn matches_chain(self, chain: &str, contract_address: Option<&str>) -> bool {
        match self {
            Self::Solana => chain.eq_ignore_ascii_case("solana"),
            Self::Tron => chain.eq_ignore_ascii_case("tron"),
            Self::Xrp => chain.eq_ignore_ascii_case("xrp"),
            Self::Zcash => chain.eq_ignore_ascii_case("zcash"),
            Self::Evm => {
                chain.eq_ignore_ascii_case("ethereum")
                    || contract_address
                        .is_some_and(|addr| detect_address_family(addr).is_some_and(|f| f == self))
            }
        }
    }

    /// The address family of a route's chain: the family [`Self::matches_chain`]
    /// finds, else EVM for a decimal EIP-155 chain id. `hypercore` is EVM by
    /// its chain id, as its token ids are not EVM addresses.
    pub fn of_route(
        chain: &str,
        chain_id: Option<&str>,
        contract_address: Option<&str>,
    ) -> Option<Self> {
        [Self::Solana, Self::Tron, Self::Xrp, Self::Zcash, Self::Evm]
            .into_iter()
            .find(|family| family.matches_chain(chain, contract_address))
            .or_else(|| chain_id?.parse::<u64>().ok().map(|_| Self::Evm))
    }

    /// Whether two addresses of this family refer to the same account.
    ///
    /// EVM hex is compared case-insensitively so a lowercase address matches
    /// its EIP-55 checksummed form. The other families are base58, where
    /// case carries information, so those compare exactly.
    pub fn addresses_equal(self, a: &str, b: &str) -> bool {
        let (a, b) = (a.trim(), b.trim());
        match self {
            Self::Evm => a.eq_ignore_ascii_case(b),
            Self::Solana | Self::Tron | Self::Xrp | Self::Zcash => a == b,
        }
    }
}

// ---------------------------------------------------------------------------
// Address detection
// ---------------------------------------------------------------------------

/// Detect the address family of a bare recipient string, returning `None`
/// if the string is not a recognizable cross-chain address.
pub fn detect_address_family(input: &str) -> Option<CrossChainAddressFamily> {
    let trimmed = input.trim();

    // EVM: 0x + 40 hex chars.
    if trimmed.len() == 42
        && trimmed
            .strip_prefix("0x")
            .is_some_and(|hex| hex.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Some(CrossChainAddressFamily::Evm);
    }

    // Tron: T + 33 base58check chars (total 34). Keep this check before Solana so
    // that T-prefixed strings aren't mis-detected as Solana base58.
    if trimmed.len() == 34
        && trimmed.starts_with('T')
        && bitcoin::base58::decode_check(trimmed).is_ok()
    {
        return Some(CrossChainAddressFamily::Tron);
    }

    if is_zcash_transparent_address(trimmed) {
        return Some(CrossChainAddressFamily::Zcash);
    }

    if is_xrp_classic_address(trimmed) {
        return Some(CrossChainAddressFamily::Xrp);
    }

    // Solana: base58 encoding of a 32-byte public key. Length is 43-44 chars
    // typically; we just try to decode and check the byte length.
    if (32..=44).contains(&trimmed.len())
        && bitcoin::base58::decode(trimmed).is_ok_and(|decoded| decoded.len() == 32)
    {
        return Some(CrossChainAddressFamily::Solana);
    }

    None
}

/// Zcash transparent P2PKH (`t1`) or P2SH (`t3`): a 2-byte version and a
/// 20-byte hash in base58check. Shielded, unified and TEX (ZIP-320) addresses
/// are not transparent and don't match.
fn is_zcash_transparent_address(input: &str) -> bool {
    input.len() == 35
        && (input.starts_with("t1") || input.starts_with("t3"))
        && bitcoin::base58::decode_check(input).is_ok_and(|decoded| {
            decoded.len() == 22 && matches!(decoded.as_slice(), [0x1C, 0xB8 | 0xBD, ..])
        })
}

/// XRP Ledger classic address: a `0x00` version and a 20-byte account id in
/// base58check, written in the Ripple alphabet.
fn is_xrp_classic_address(input: &str) -> bool {
    const RIPPLE: &[u8; 58] = b"rpshnaf39wBUDNEGHJKLM4PQRST7VWXYZ2bcdeCg65jkm8oFqi1tuvAxyz";
    const BITCOIN: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    if !(25..=35).contains(&input.len()) || !input.starts_with('r') {
        return false;
    }
    // Same 58 characters in a different order, so translating to the Bitcoin
    // alphabet lets `bitcoin::base58` check the double-SHA256 checksum.
    let translated: Option<String> = input
        .bytes()
        .map(|c| {
            RIPPLE
                .iter()
                .position(|&r| r == c)
                .and_then(|i| BITCOIN.get(i))
                .map(|&b| char::from(b))
        })
        .collect();
    translated.is_some_and(|encoded| {
        bitcoin::base58::decode_check(&encoded)
            .is_ok_and(|decoded| decoded.len() == 21 && decoded.first() == Some(&0x00))
    })
}

// ---------------------------------------------------------------------------
// URI parsing
// ---------------------------------------------------------------------------

/// Parsed representation of a cross-chain URI.
///
/// Supports:
/// - **EIP-681** (EVM): `ethereum:[pay-]<address>[@<chain_id>][/transfer?address=<to>&uint256=<amount>]`
/// - **Solana**: `solana:<address>?amount=<amount>&spl-token=<mint>`
/// - **Tron**: `tron:<address>?amount=<amount>&token=<contract>`
///
/// Unknown query params are ignored.
pub struct ParsedCrossChainUri {
    pub scheme: String,
    /// The recipient address (for ERC-20 transfer URIs this is extracted from
    /// the `address=` query param, not the path position).
    pub address: String,
    /// Token contract / mint address parsed from the URI.
    /// - EVM: the contract in the path position of a `/transfer` call
    /// - Solana: `spl-token=` query param
    /// - Tron: `token=` query param
    pub contract_address: Option<String>,
    /// EIP-681 chain ID parsed from `@<chain_id>` suffix on the address.
    pub chain_id: Option<u64>,
    /// Base units from EIP-681's `value=` or `uint256=`, scientific notation
    /// expanded, or a decimal number of the asset from `amount=`: Solana's and
    /// Tron's, and an EVM URI's in place of `value=` or `uint256=`.
    pub amount: Option<CrossChainAmount>,
}

/// Attempt to parse a cross-chain URI. Supports:
///
/// - **EIP-681** (EVM): `ethereum:[pay-]<addr>[@<chain_id>]?value=<wei>&...`
///   or ERC-20 transfer: `ethereum:[pay-]<contract>[@<chain_id>]/transfer?address=<to>&uint256=<amount>`
/// - **Solana**: `solana:<addr>?amount=<amount>&spl-token=<mint>`
/// - **Tron**: `tron:<addr>?amount=<amount>&token=<contract>`
///
/// Returns `Ok(None)` if the input is not a recognized cross-chain URI, as when
/// the recipient isn't an address on the scheme's chain. Returns an error if it
/// is one that can't be paid: a malformed amount, or a Solana Pay request with
/// a `reference=` or `memo=`.
pub fn parse_cross_chain_uri(
    input: &str,
) -> Result<Option<ParsedCrossChainUri>, CrossChainUriError> {
    let Some((scheme, rest)) = input.split_once(':') else {
        return Ok(None);
    };
    if scheme.is_empty() || rest.is_empty() {
        return Ok(None);
    }

    let (path_part, query_part) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };

    let params = parse_query_params(query_part);

    match scheme {
        "ethereum" => parse_evm_uri(scheme, path_part, &params),
        // Checked before the parameters, so a link that isn't a payment to this
        // chain, such as a Solana Pay transaction request, is left to other parsers.
        "solana" | "tron" if detect_address_family(path_part) != family_from_scheme(scheme) => {
            Ok(None)
        }
        "solana" => {
            // Solana Pay requires the payment to carry these, and a provider's
            // transfer can't, so the requester would never detect it.
            if let Some(param) = ["reference", "memo"]
                .into_iter()
                .find(|param| params.contains_key(*param))
            {
                return Err(CrossChainUriError::UnsupportedParameter(param.to_string()));
            }
            parse_decimal_amount_uri(scheme, path_part, &params, "spl-token").map(Some)
        }
        "tron" => parse_decimal_amount_uri(scheme, path_part, &params, "token").map(Some),
        _ => Ok(None),
    }
}

type QueryParams = std::collections::HashMap<String, String>;

fn parse_query_params(query_part: Option<&str>) -> QueryParams {
    let mut params = QueryParams::new();
    if let Some(qs) = query_part {
        for pair in qs.split('&').filter(|s| !s.is_empty()) {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let decoded =
                super::percent_encode::decode(value).unwrap_or_else(|_| value.to_string());
            params.insert(key.to_string(), decoded);
        }
    }
    params
}

/// EIP-681: `ethereum:[pay-]<addr>[@<chain_id>]?value=<wei>`
/// or ERC-20: `ethereum:[pay-]<contract>[@<chain_id>]/transfer?address=<to>&uint256=<amount>`
fn parse_evm_uri(
    scheme: &str,
    path: &str,
    params: &QueryParams,
) -> Result<Option<ParsedCrossChainUri>, CrossChainUriError> {
    // The optional `pay-` prefix is an ABNF literal, so case-insensitive.
    let path = path
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("pay-"))
        .and_then(|_| path.get(4..))
        .unwrap_or(path);

    // ERC-20 transfer: `<contract>/transfer?address=<to>&uint256=<amount>`
    if let Some((addr_or_contract, function)) = path.split_once('/') {
        if function == "transfer" {
            let (contract, chain_id) = parse_evm_address_and_chain_id(addr_or_contract);
            let Some(recipient) = params.get("address").cloned() else {
                return Ok(None);
            };
            // Checked before the amount, so a link that isn't a payment to an
            // EVM address is left to other parsers.
            if detect_address_family(&recipient) != Some(CrossChainAddressFamily::Evm) {
                return Ok(None);
            }
            let amount = parse_evm_amount(params, "uint256")?;
            return Ok(Some(ParsedCrossChainUri {
                scheme: scheme.to_string(),
                address: recipient,
                contract_address: Some(contract),
                chain_id,
                amount,
            }));
        }
        return Ok(None); // Unknown function
    }

    // Simple send: `ethereum:<addr>[@<chain_id>]?value=<wei>`
    let (address, chain_id) = parse_evm_address_and_chain_id(path);
    if detect_address_family(&address) != Some(CrossChainAddressFamily::Evm) {
        return Ok(None);
    }
    let amount = parse_evm_amount(params, "value")?;
    Ok(Some(ParsedCrossChainUri {
        scheme: scheme.to_string(),
        address,
        contract_address: None,
        chain_id,
        amount,
    }))
}

/// The amount in `base_units_param` (`value=` or `uint256=`), as EIP-681 gives
/// it, or else in `amount=`. EIP-681 doesn't define `amount=`, and wallets such
/// as Edge and Ledger Live write it as a decimal number of the asset, as BIP21
/// does.
fn parse_evm_amount(
    params: &QueryParams,
    base_units_param: &str,
) -> Result<Option<CrossChainAmount>, CrossChainUriError> {
    if let Some(value) = params.get(base_units_param) {
        return parse_eip681_integer(value)
            .map(|amount| Some(CrossChainAmount::BaseUnits { amount }))
            .ok_or_else(|| CrossChainUriError::InvalidAmount(value.clone()));
    }
    params
        .get("amount")
        .map(|value| decimal_amount(value))
        .transpose()
}

fn decimal_amount(value: &str) -> Result<CrossChainAmount, CrossChainUriError> {
    let amount =
        parse_decimal(value).ok_or_else(|| CrossChainUriError::InvalidAmount(value.to_string()))?;
    Ok(CrossChainAmount::Decimal {
        amount: amount.to_string(),
    })
}

/// Reads an EIP-681 `number` as an exact integer, expanding scientific
/// notation (`2.014e18`). `None` if it is malformed, negative or over u128,
/// or has more decimal places than its exponent, which EIP-681 forbids.
fn parse_eip681_integer(value: &str) -> Option<u128> {
    let unsigned = value.strip_prefix('+').unwrap_or(value);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, ""));
    if !exponent.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let exponent: u32 = if exponent.is_empty() {
        0
    } else {
        exponent.parse().ok()?
    };
    let mantissa = if mantissa.starts_with('.') {
        format!("0{mantissa}")
    } else {
        mantissa.to_string()
    };
    let (_, fraction) = split_decimal(&mantissa)?;
    if u32::try_from(fraction.len()).ok()? > exponent {
        return None;
    }
    decimal_to_base_units(&mantissa, exponent)
}

/// Solana Pay transfer request (`solana:<addr>?amount=<amount>&spl-token=<mint>`)
/// or Tron (`tron:<addr>?amount=<amount>&token=<contract>`), where `token_param`
/// names the token. `amount` is a decimal number of the asset, and a malformed
/// one rejects the URI. See <https://github.com/solana-foundation/pay/blob/main/typescript/packages/solana-pay/spec/SPEC.md#amount>.
fn parse_decimal_amount_uri(
    scheme: &str,
    path: &str,
    params: &QueryParams,
    token_param: &str,
) -> Result<ParsedCrossChainUri, CrossChainUriError> {
    let amount = params
        .get("amount")
        .map(|value| decimal_amount(value))
        .transpose()?;
    Ok(ParsedCrossChainUri {
        scheme: scheme.to_string(),
        address: path.to_string(),
        contract_address: params.get(token_param).cloned(),
        chain_id: None,
        amount,
    })
}

/// Checks `value` is a non-negative decimal (`^\d+(\.\d+)?$`) whose whole
/// part fits a u128, and returns it as written.
fn parse_decimal(value: &str) -> Option<&str> {
    let (whole, _) = split_decimal(value)?;
    whole.parse::<u128>().ok()?;
    Some(value)
}

/// Splits a non-negative decimal (`^\d+(\.\d+)?$`) into its whole and
/// fractional digits.
fn split_decimal(value: &str) -> Option<(&str, &str)> {
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) if is_digits(fraction) => (whole, fraction),
        Some(_) => return None,
        None => (value, ""),
    };
    is_digits(whole).then_some((whole, fraction))
}

/// Converts a decimal number of an asset (`"5.50"`) to its base units at
/// `decimals` places, rounding digits beyond them up so the result is never
/// less than the number. Returns `None` if it is malformed or overflows.
pub fn decimal_to_base_units(value: &str, decimals: u32) -> Option<u128> {
    let (whole, fraction) = split_decimal(value)?;
    let places = usize::try_from(decimals).ok()?;
    let (kept, dropped) = fraction.split_at(fraction.len().min(places));
    let padding = u32::try_from(places.saturating_sub(kept.len())).ok()?;
    let base_units = format!("{whole}{kept}")
        .parse::<u128>()
        .ok()?
        .checked_mul(10u128.checked_pow(padding)?)?;
    if dropped.bytes().any(|b| b != b'0') {
        base_units.checked_add(1)
    } else {
        Some(base_units)
    }
}

/// Builds the string surfaced to the sender on a cross-chain receive.
///
/// `chain_id` is the EIP-681 chain id as a decimal string, and `amount` is in
/// base units. Both are used only for EVM.
///
/// - **EVM with contract** → `ethereum:<contract>[@<chain_id>]/transfer?address=<addr>&uint256=<amount>`
/// - **EVM without contract** → `ethereum:<addr>[@<chain_id>]?value=<amount>`
/// - **Solana**, **Tron**, **XRP** and **Zcash** → `<address>`
pub fn format_cross_chain_uri(
    family: CrossChainAddressFamily,
    address: &str,
    contract_address: Option<&str>,
    chain_id: Option<&str>,
    amount: u128,
) -> String {
    let scheme = family.canonical_scheme();
    let chain_id_suffix = chain_id
        .filter(|_| matches!(family, CrossChainAddressFamily::Evm))
        .map(|id| format!("@{id}"))
        .unwrap_or_default();
    match (family, contract_address) {
        (CrossChainAddressFamily::Evm, Some(contract)) => {
            format!(
                "{scheme}:{contract}{chain_id_suffix}/transfer?address={address}&uint256={amount}"
            )
        }
        (CrossChainAddressFamily::Evm, None) => {
            format!("{scheme}:{address}{chain_id_suffix}?value={amount}")
        }
        (
            CrossChainAddressFamily::Solana
            | CrossChainAddressFamily::Tron
            | CrossChainAddressFamily::Xrp
            | CrossChainAddressFamily::Zcash,
            _,
        ) => address.to_string(),
    }
}

/// Top-level entry point: attempt to classify `input` as a cross-chain
/// address (or canonical URI). Returns `Ok(None)` if the input is not
/// recognized, and an error for a URI that can't be paid (see
/// [`parse_cross_chain_uri`]).
///
/// This is a pure function with no network calls: route availability is
/// checked separately via `get_cross_chain_routes()`.
pub fn try_parse_cross_chain_address(
    input: &str,
) -> Result<Option<super::models::CrossChainAddressDetails>, CrossChainUriError> {
    // Case 1: URI form.
    if let Some(parsed) = parse_cross_chain_uri(input)? {
        let Some(family) = family_from_scheme(&parsed.scheme) else {
            return Ok(None);
        };
        // Sanity check: the recipient address must match the claimed family.
        if detect_address_family(&parsed.address) != Some(family) {
            return Ok(None);
        }
        return Ok(Some(super::models::CrossChainAddressDetails {
            address: parsed.address,
            address_family: family,
            contract_address: parsed.contract_address,
            chain_id: parsed.chain_id,
            amount: parsed.amount,
        }));
    }

    // Case 2: bare address.
    let Some(family) = detect_address_family(input) else {
        return Ok(None);
    };
    Ok(Some(super::models::CrossChainAddressDetails {
        address: input.trim().to_string(),
        address_family: family,
        contract_address: None,
        chain_id: None,
        amount: None,
    }))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn family_from_scheme(scheme: &str) -> Option<CrossChainAddressFamily> {
    match scheme {
        "ethereum" => Some(CrossChainAddressFamily::Evm),
        "solana" => Some(CrossChainAddressFamily::Solana),
        "tron" => Some(CrossChainAddressFamily::Tron),
        _ => None,
    }
}

/// Parse an EVM address that may have an `@<chain_id>` suffix (EIP-681).
/// Returns `(address_string, optional_chain_id)`.
fn parse_evm_address_and_chain_id(input: &str) -> (String, Option<u64>) {
    if let Some((addr, chain_id_str)) = input.split_once('@') {
        let chain_id = chain_id_str.parse::<u64>().ok();
        (addr.to_string(), chain_id)
    } else {
        (input.to_string(), None)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn base_units(amount: u128) -> CrossChainAmount {
        CrossChainAmount::BaseUnits { amount }
    }

    fn decimal(amount: &str) -> CrossChainAmount {
        CrossChainAmount::Decimal {
            amount: amount.to_string(),
        }
    }

    /// Parses a URI that is expected to be payable, if recognized.
    fn parse_uri(input: &str) -> Option<ParsedCrossChainUri> {
        parse_cross_chain_uri(input).unwrap()
    }

    fn try_parse(input: &str) -> Option<crate::input::CrossChainAddressDetails> {
        try_parse_cross_chain_address(input).unwrap()
    }

    fn rejects_amount(input: &str, value: &str) -> bool {
        matches!(
            parse_cross_chain_uri(input),
            Err(CrossChainUriError::InvalidAmount(v)) if v == value
        )
    }

    // -- Address detection --------------------------------------------------

    #[test]
    fn detects_evm_address() {
        assert_eq!(
            detect_address_family("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
            Some(CrossChainAddressFamily::Evm)
        );
    }

    #[test]
    fn rejects_short_evm_address() {
        assert_eq!(detect_address_family("0xdeadbeef"), None);
    }

    #[test]
    fn accepts_lowercase_evm_address() {
        assert_eq!(
            detect_address_family("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
            Some(CrossChainAddressFamily::Evm)
        );
    }

    #[test]
    fn rejects_evm_with_non_hex() {
        assert_eq!(
            detect_address_family("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA0291Z"),
            None
        );
    }

    #[test]
    fn rejects_evm_missing_prefix() {
        assert_eq!(
            detect_address_family("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
            None
        );
    }

    const SOLANA_ADDR: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

    #[test]
    fn detects_solana_address() {
        assert_eq!(
            detect_address_family(SOLANA_ADDR),
            Some(CrossChainAddressFamily::Solana)
        );
    }

    #[test]
    fn rejects_non_base58_solana_string() {
        assert_eq!(
            detect_address_family("0PjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"),
            None
        );
    }

    const TRON_ADDR: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";

    #[test]
    fn detects_tron_address() {
        assert_eq!(
            detect_address_family(TRON_ADDR),
            Some(CrossChainAddressFamily::Tron)
        );
    }

    #[test]
    fn rejects_tron_with_bad_checksum() {
        let mut bad = TRON_ADDR.to_string();
        bad.pop();
        bad.push('X');
        assert_eq!(detect_address_family(&bad), None);
    }

    // -- Address equality ---------------------------------------------------

    #[test]
    fn evm_equality_ignores_checksum_case() {
        let checksummed = "0xaf88d065e77c8cC2239327C5EDb3A432268e5831";
        assert!(
            CrossChainAddressFamily::Evm.addresses_equal(checksummed, &checksummed.to_lowercase())
        );
    }

    #[test]
    fn base58_equality_is_case_sensitive() {
        let tron = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
        assert!(CrossChainAddressFamily::Tron.addresses_equal(tron, tron));
        assert!(!CrossChainAddressFamily::Tron.addresses_equal(tron, &tron.to_lowercase()));
    }

    #[test]
    fn equality_ignores_surrounding_whitespace() {
        let sol = "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM";
        assert!(CrossChainAddressFamily::Solana.addresses_equal(sol, &format!("  {sol}\n")));
    }

    #[test]
    fn distinct_addresses_are_not_equal() {
        assert!(!CrossChainAddressFamily::Evm.addresses_equal(
            "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
            "0x9d9089eE0D37EF0815336de64FbBCB8a99da8344",
        ));
    }

    // -- URI parsing: EVM (EIP-681) -----------------------------------------

    const EVM_ADDR: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
    const USDC_CONTRACT: &str = "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48";

    #[test]
    fn evm_simple_send() {
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}")).unwrap();
        assert_eq!(parsed.scheme, "ethereum");
        assert_eq!(parsed.address, EVM_ADDR);
        assert!(parsed.contract_address.is_none());
        assert!(parsed.chain_id.is_none());
        assert!(parsed.amount.is_none());
    }

    #[test]
    fn evm_simple_send_with_value() {
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?value=1000000")).unwrap();
        assert_eq!(parsed.amount, Some(base_units(1_000_000)));
        assert!(parsed.contract_address.is_none());
    }

    #[test]
    fn evm_with_chain_id() {
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}@8453?value=1000")).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        assert_eq!(parsed.chain_id, Some(8453)); // Base chain ID
        assert_eq!(parsed.amount, Some(base_units(1000)));
    }

    #[test]
    fn evm_erc20_transfer() {
        let uri = format!("ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&uint256=1000000");
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        assert_eq!(parsed.contract_address.as_deref(), Some(USDC_CONTRACT));
        assert_eq!(parsed.amount, Some(base_units(1_000_000)));
        assert!(parsed.chain_id.is_none());
    }

    #[test]
    fn evm_erc20_transfer_with_chain_id() {
        let uri =
            format!("ethereum:{USDC_CONTRACT}@8453/transfer?address={EVM_ADDR}&uint256=5000000");
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        assert_eq!(parsed.contract_address.as_deref(), Some(USDC_CONTRACT));
        assert_eq!(parsed.chain_id, Some(8453));
        assert_eq!(parsed.amount, Some(base_units(5_000_000)));
    }

    #[test]
    fn evm_erc20_transfer_missing_address_returns_none() {
        // /transfer without address= query param should fail
        let uri = format!("ethereum:{USDC_CONTRACT}/transfer?uint256=1000");
        assert!(parse_uri(&uri).is_none());
    }

    #[test]
    fn evm_unknown_function_returns_none() {
        let uri = format!("ethereum:{EVM_ADDR}/approve?spender={USDC_CONTRACT}");
        assert!(parse_uri(&uri).is_none());
    }

    #[test]
    fn evm_amount_param_is_a_decimal() {
        // `amount=` stands in for a missing `value=` or `uint256=`, as Edge
        // writes it for 0.5 ETH.
        for value in ["0.5", "500", "5.50"] {
            let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?amount={value}")).unwrap();
            assert_eq!(parsed.amount, Some(decimal(value)), "{value}");
        }
        let parsed = parse_uri(&format!(
            "ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&amount=5.50"
        ))
        .unwrap();
        assert_eq!(parsed.amount, Some(decimal("5.50")));

        // Read as Solana's and Tron's are, so no scientific notation.
        for value in ["1e6", "", ".5", "-1", "abc"] {
            assert!(
                rejects_amount(&format!("ethereum:{EVM_ADDR}?amount={value}"), value),
                "{value}"
            );
        }
    }

    #[test]
    fn evm_malformed_chain_id_ignored() {
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}@notanumber")).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        assert!(parsed.chain_id.is_none());
    }

    #[test]
    fn evm_amount_in_scientific_notation_is_expanded() {
        // EIP-681's own example: 2.014 ETH in wei.
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?value=2.014e18")).unwrap();
        assert_eq!(parsed.amount, Some(base_units(2_014_000_000_000_000_000)));
        // MetaMask's send deeplink.
        let parsed = parse_uri(&format!(
            "ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&uint256=1e6"
        ))
        .unwrap();
        assert_eq!(parsed.amount, Some(base_units(1_000_000)));

        for (value, expected) in [
            ("1E6", 1_000_000),
            ("+5", 5),
            (".5e1", 5),
            ("1e", 1),
            ("0", 0),
            ("100", 100),
            ("1e38", 100_000_000_000_000_000_000_000_000_000_000_000_000),
        ] {
            let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?value={value}")).unwrap();
            assert_eq!(parsed.amount, Some(base_units(expected)), "{value}");
        }
    }

    #[test]
    fn evm_amount_that_is_not_an_integer_rejects_the_uri() {
        for value in [
            // More decimal places than the exponent, even when only zeros.
            "2.014e2",
            "1.50e1",
            "1.5",
            "-1",
            "1e-3",
            "e5",
            "1.e3",
            "abc",
            // Over u128, and an exponent over u32.
            "1e39",
            "1e99999999999",
        ] {
            assert!(
                rejects_amount(&format!("ethereum:{EVM_ADDR}?value={value}"), value),
                "{value}"
            );
            assert!(
                rejects_amount(
                    &format!(
                        "ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&uint256={value}"
                    ),
                    value
                ),
                "{value}"
            );
        }
    }

    #[test]
    fn evm_pay_prefix_is_stripped() {
        let parsed = parse_uri(&format!("ethereum:pay-{EVM_ADDR}?value=1")).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        let parsed = parse_uri(&format!("ethereum:PAY-{EVM_ADDR}@8453")).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        assert_eq!(parsed.chain_id, Some(8453));
        let parsed = parse_uri(&format!(
            "ethereum:pay-{USDC_CONTRACT}@8453/transfer?address={EVM_ADDR}&uint256=1e6"
        ))
        .unwrap();
        assert_eq!(parsed.contract_address.as_deref(), Some(USDC_CONTRACT));
        assert_eq!(parsed.address, EVM_ADDR);
        assert_eq!(parsed.amount, Some(base_units(1_000_000)));

        let details = try_parse(&format!("ethereum:pay-{EVM_ADDR}")).unwrap();
        assert_eq!(details.address_family, CrossChainAddressFamily::Evm);
        assert_eq!(details.address, EVM_ADDR);
    }

    #[test]
    fn evm_pay_prefix_edge_cases() {
        let parsed = parse_uri(&format!("ethereum:Pay-{EVM_ADDR}")).unwrap();
        assert_eq!(parsed.address, EVM_ADDR);
        // Stripped once, so a doubled prefix leaves no EVM address.
        assert!(parse_uri(&format!("ethereum:pay-pay-{EVM_ADDR}")).is_none());
        assert!(parse_uri("ethereum:pay-").is_none());
        // Too short for the prefix, or a character straddling its fourth byte:
        // no panic, and no EVM address.
        assert!(parse_uri("ethereum:pay").is_none());
        assert!(parse_uri("ethereum:€€").is_none());
    }

    #[test]
    fn evm_value_and_uint256_params() {
        // Only the parameter read decides.
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?value=5&amount=abc")).unwrap();
        assert_eq!(parsed.amount, Some(base_units(5)));
        assert!(rejects_amount(
            &format!("ethereum:{EVM_ADDR}?value=abc&amount=5"),
            "abc"
        ));
        let parsed = parse_uri(&format!(
            "ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&uint256=7&amount=abc"
        ))
        .unwrap();
        assert_eq!(parsed.amount, Some(base_units(7)));

        assert!(rejects_amount(&format!("ethereum:{EVM_ADDR}?value="), ""));
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?value=2.014%6518")).unwrap();
        assert_eq!(parsed.amount, Some(base_units(2_014_000_000_000_000_000)));
    }

    #[test]
    fn eip681_integer_round_trips_through_scientific_notation() {
        for n in [1u128, 7, 15, 2014, 1_000_000, 123_456_789, u128::MAX] {
            let digits = n.to_string();
            assert_eq!(parse_eip681_integer(&digits), Some(n), "{digits}");
            // The point at every position, the exponent moving it back.
            for places in 0..=digits.len() {
                let (whole, fraction) = digits.split_at(digits.len() - places);
                if places == 0 {
                    let value = format!("{whole}e0");
                    assert_eq!(parse_eip681_integer(&value), Some(n), "{value}");
                    continue;
                }
                let exact = format!("{whole}.{fraction}e{places}");
                assert_eq!(parse_eip681_integer(&exact), Some(n), "{exact}");
                let scaled = format!("{whole}.{fraction}00e{}", places + 2);
                assert_eq!(
                    parse_eip681_integer(&scaled),
                    n.checked_mul(100),
                    "{scaled}"
                );
                let short = format!("{whole}.{fraction}e{}", places - 1);
                assert_eq!(parse_eip681_integer(&short), None, "{short}");
                let zero_padded = format!("{whole}.{fraction}0e{places}");
                assert_eq!(parse_eip681_integer(&zero_padded), None, "{zero_padded}");
            }
            // Scaling up to and past u128::MAX.
            for exponent in 0..=40 {
                let expected = 10u128.checked_pow(exponent).and_then(|p| n.checked_mul(p));
                let value = format!("{n}e{exponent}");
                assert_eq!(parse_eip681_integer(&value), expected, "{value}");
            }
        }
    }

    #[test]
    fn eip681_integer_reads_leading_zeros_and_signs() {
        let tiny = format!("0.{}1e51", "0".repeat(50));
        for (value, expected) in [
            ("007", 7),
            ("0e0", 0),
            ("0.5e1", 5),
            ("00.50e2", 50),
            ("+.5e1", 5),
            ("+0", 0),
            (tiny.as_str(), 1),
        ] {
            assert_eq!(parse_eip681_integer(value), Some(expected), "{value}");
        }
    }

    #[test]
    fn eip681_integer_rejects_what_is_not_a_number() {
        for value in [
            "",
            "+",
            "-",
            "e",
            ".",
            ".e1",
            "1.",
            "++5",
            "+-5",
            "-+5",
            "-0",
            "1e2e3",
            "1e+3",
            "1.5.5",
            " 1",
            "1 ",
            "1_000",
            "0x10",
            "1,5",
            "NaN",
            "inf",
            "１",
            "1e٣",
            "340282366920938463463374607431768211456",
            "3.40282366920938463463374607431768211456e38",
        ] {
            assert_eq!(parse_eip681_integer(value), None, "{value:?}");
        }
    }

    // -- URI parsing: Solana ------------------------------------------------

    #[test]
    fn solana_simple_send() {
        let parsed = parse_uri(&format!("solana:{SOLANA_ADDR}?amount=1.5")).unwrap();
        assert_eq!(parsed.scheme, "solana");
        assert_eq!(parsed.address, SOLANA_ADDR);
        assert_eq!(parsed.amount, Some(decimal("1.5")));
        assert!(parsed.contract_address.is_none());
    }

    #[test]
    fn solana_spl_token() {
        let mint = SOLANA_ADDR; // reuse as a plausible mint address
        let recipient = "mvines9iiHiQTysrwkJjGf2gb9Ex9jXJX8ns3qwf2kN";
        let uri = format!("solana:{recipient}?amount=100&spl-token={mint}");
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.address, recipient);
        assert_eq!(parsed.contract_address.as_deref(), Some(mint));
        assert_eq!(parsed.amount, Some(decimal("100")));
    }

    #[test]
    fn solana_no_query() {
        let parsed = parse_uri(&format!("solana:{SOLANA_ADDR}")).unwrap();
        assert_eq!(parsed.address, SOLANA_ADDR);
        assert!(parsed.contract_address.is_none());
        assert!(parsed.amount.is_none());
    }

    /// The transfer request in the Solana Pay spec, which asks for 0.01 USDC.
    #[test]
    fn solana_pay_spec_example_is_whole_tokens() {
        let info = try_parse(
            "solana:mvines9iiHiQTysrwkJjGf2gb9Ex9jXJX8ns3qwf2kN\
             ?amount=0.01&spl-token=EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
        )
        .unwrap();
        assert_eq!(info.address, "mvines9iiHiQTysrwkJjGf2gb9Ex9jXJX8ns3qwf2kN");
        assert_eq!(
            info.contract_address.as_deref(),
            Some("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v")
        );
        assert_eq!(info.amount, Some(decimal("0.01")));
    }

    #[test]
    fn solana_pay_reference_or_memo_rejects_the_uri() {
        let reference = "7owWEdgKbmUGFVRrHPZo6dcBjjVgpyLYLsxSN6ULBnYq";
        for (query, param) in [
            (format!("amount=1&reference={reference}"), "reference"),
            (
                format!("reference={reference}&reference={SOLANA_ADDR}"),
                "reference",
            ),
            ("amount=1&memo=OrderId12345".to_string(), "memo"),
            // The spec's own example.
            (
                "amount=1&label=Michael&message=Thanks%20for%20all%20the%20fish&memo=OrderId12345"
                    .to_string(),
                "memo",
            ),
        ] {
            let uri = format!("solana:{SOLANA_ADDR}?{query}");
            assert!(
                matches!(
                    parse_cross_chain_uri(&uri),
                    Err(CrossChainUriError::UnsupportedParameter(p)) if p == param
                ),
                "{uri}"
            );
            assert!(try_parse_cross_chain_address(&uri).is_err(), "{uri}");
        }

        // `label` and `message` are only shown to the payer.
        let parsed = parse_uri(&format!(
            "solana:{SOLANA_ADDR}?amount=1&label=Michael&message=Thanks"
        ))
        .unwrap();
        assert_eq!(parsed.amount, Some(decimal("1")));
    }

    #[test]
    fn solana_amount_is_kept_as_written() {
        for value in ["0", "0.01", "5.50", "1.0", "007", "1000000", "0.000000001"] {
            let parsed = parse_uri(&format!("solana:{SOLANA_ADDR}?amount={value}")).unwrap();
            assert_eq!(parsed.amount, Some(decimal(value)), "{value}");
        }
    }

    #[test]
    fn solana_malformed_amount_rejects_the_uri() {
        let mint = "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB";
        for value in [
            "",
            ".5",
            "1.",
            "1e3",
            "-1",
            "+1",
            "1,5",
            "1.2.3",
            "abc",
            // 2^128 overflows the amount.
            "340282366920938463463374607431768211456",
        ] {
            for uri in [
                format!("solana:{SOLANA_ADDR}?amount={value}"),
                format!("solana:{SOLANA_ADDR}?amount={value}&spl-token={mint}"),
            ] {
                assert!(
                    matches!(
                        parse_cross_chain_uri(&uri),
                        Err(CrossChainUriError::InvalidAmount(v)) if v == value
                    ),
                    "{uri}"
                );
                assert!(try_parse_cross_chain_address(&uri).is_err(), "{uri}");
            }
        }
    }

    #[test]
    fn uri_with_another_chains_address_is_not_recognized() {
        for uri in [
            format!("solana:{EVM_ADDR}?amount=abc"),
            format!("solana:{EVM_ADDR}?reference={SOLANA_ADDR}"),
            // A Solana Pay transaction request whose link isn't URL-encoded.
            "solana:https://shop.example/pay?reference=abc&amount=abc".to_string(),
            format!("tron:{SOLANA_ADDR}?amount=abc"),
            format!("ethereum:{SOLANA_ADDR}?value=abc"),
            format!("ethereum:pay-{TRON_ADDR}?value=1.5"),
            format!("ethereum:{USDC_CONTRACT}/transfer?address={SOLANA_ADDR}&uint256=abc"),
        ] {
            assert!(parse_uri(&uri).is_none(), "{uri}");
            assert!(try_parse(&uri).is_none(), "{uri}");
        }
    }

    /// Places beyond the asset's are rounded when a route converts the amount,
    /// so they don't reject the URI.
    #[test]
    fn amount_places_beyond_the_asset_are_kept() {
        for uri in [
            format!("solana:{SOLANA_ADDR}?amount=0.0000000001"),
            format!(
                "solana:{SOLANA_ADDR}?amount=0.0000000001\
                 &spl-token=Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB"
            ),
            format!("tron:{TRON_ADDR}?amount=0.0000001"),
            // More places than a u128 holds digits.
            format!("solana:{SOLANA_ADDR}?amount=1.{}", "0".repeat(40)),
        ] {
            let info = try_parse(&uri).unwrap();
            assert!(
                matches!(info.amount, Some(CrossChainAmount::Decimal { .. })),
                "{uri}"
            );
        }
    }

    // -- URI parsing: Tron --------------------------------------------------

    #[test]
    fn tron_simple_send() {
        let parsed = parse_uri(&format!("tron:{TRON_ADDR}?amount=100")).unwrap();
        assert_eq!(parsed.scheme, "tron");
        assert_eq!(parsed.address, TRON_ADDR);
        assert_eq!(parsed.amount, Some(decimal("100")));
        assert!(parsed.contract_address.is_none());
    }

    #[test]
    fn tron_trc20_token() {
        let trc20_contract = TRON_ADDR; // reuse as plausible contract
        let recipient = "TN3W4H6rK2ce4vX9YnFQHwKENnHjoxb3m9";
        let uri = format!("tron:{recipient}?amount=1.5&token={trc20_contract}");
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.address, recipient);
        assert_eq!(parsed.contract_address.as_deref(), Some(trc20_contract));
        assert_eq!(parsed.amount, Some(decimal("1.5")));
    }

    #[test]
    fn tron_amount_is_a_decimal() {
        let parsed = parse_uri(&format!("tron:{TRON_ADDR}?amount=0.000001")).unwrap();
        assert_eq!(parsed.amount, Some(decimal("0.000001")));

        for value in ["1e3", ".5"] {
            let uri = format!("tron:{TRON_ADDR}?amount={value}");
            assert!(
                matches!(
                    try_parse_cross_chain_address(&uri),
                    Err(CrossChainUriError::InvalidAmount(v)) if v == value
                ),
                "{uri}"
            );
        }
    }

    // -- Decimal amounts to base units --------------------------------------

    #[test]
    fn decimal_scales_to_base_units() {
        for (value, decimals, expected) in [
            ("5.50", 6, 5_500_000),
            ("0.01", 6, 10_000),
            ("5", 6, 5_000_000),
            ("007", 0, 7),
            ("5.50", 18, 5_500_000_000_000_000_000),
            // Zeros beyond the asset's places change nothing.
            ("1.0000000", 6, 1_000_000),
        ] {
            assert_eq!(
                decimal_to_base_units(value, decimals),
                Some(expected),
                "{value} at {decimals}"
            );
        }
        assert_eq!(
            decimal_to_base_units(&format!("1.{}", "0".repeat(40)), 6),
            Some(1_000_000)
        );
    }

    #[test]
    fn decimal_rounds_up_places_beyond_the_asset() {
        assert_eq!(decimal_to_base_units("1.5", 0), Some(2));
        assert_eq!(
            decimal_to_base_units("0.30000000000000004", 6),
            Some(300_001)
        );
        assert_eq!(decimal_to_base_units("0.0000001", 6), Some(1));
    }

    #[test]
    fn malformed_or_overflowing_decimal_has_no_base_units() {
        for value in ["", ".5", "1.", "1e3", "-1", "abc"] {
            assert_eq!(decimal_to_base_units(value, 6), None, "{value}");
        }
        assert_eq!(
            decimal_to_base_units("340282366920938463463374607431768211455", 1),
            None
        );
    }

    // -- URI parsing: general -----------------------------------------------

    #[test]
    fn uri_rejects_unknown_scheme() {
        assert!(parse_uri("bitcoin:bc1qxyz?amount=1").is_none());
        assert!(parse_uri("lightning:lnbc1...").is_none());
    }

    #[test]
    fn uri_malformed_amount_rejects_the_uri() {
        assert!(matches!(
            parse_cross_chain_uri(&format!("ethereum:{EVM_ADDR}?value=notanumber")),
            Err(CrossChainUriError::InvalidAmount(v)) if v == "notanumber"
        ));
    }

    #[test]
    fn uri_ignores_unknown_query_params() {
        let parsed = parse_uri(&format!("ethereum:{EVM_ADDR}?foo=bar&value=100")).unwrap();
        assert_eq!(parsed.amount, Some(base_units(100)));
    }

    // -- canonical_scheme / matches_chain -------------------------------------

    #[test]
    fn canonical_scheme_evm() {
        assert_eq!(CrossChainAddressFamily::Evm.canonical_scheme(), "ethereum");
    }

    #[test]
    fn canonical_scheme_solana() {
        assert_eq!(CrossChainAddressFamily::Solana.canonical_scheme(), "solana");
    }

    #[test]
    fn canonical_scheme_tron() {
        assert_eq!(CrossChainAddressFamily::Tron.canonical_scheme(), "tron");
    }

    #[test]
    fn matches_chain_evm_by_chain_name() {
        let evm = CrossChainAddressFamily::Evm;
        // Only "ethereum" matches EVM by chain name alone (native ETH)
        assert!(evm.matches_chain("ethereum", None));
        assert!(evm.matches_chain("Ethereum", None));
        // Other chains without a contract address do NOT match
        assert!(!evm.matches_chain("base", None));
        assert!(!evm.matches_chain("arbitrum", None));
        assert!(!evm.matches_chain("solana", None));
        assert!(!evm.matches_chain("bitcoin", None));
        assert!(!evm.matches_chain("spark", None));
    }

    #[test]
    fn matches_chain_evm_by_contract_address() {
        let evm = CrossChainAddressFamily::Evm;
        // EVM contract address → matches EVM regardless of chain name
        assert!(evm.matches_chain("base", Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913")));
        assert!(evm.matches_chain(
            "arbitrum",
            Some("0xaf88d065e77c8cC2239327C5EDb3A432268e5831")
        ));
        assert!(evm.matches_chain(
            "polygon",
            Some("0x3c499c542cEF5E3811e1192ce70d8cC03d5c3359")
        ));
        // Non-EVM contract addresses → do not match EVM
        assert!(!evm.matches_chain(
            "solana",
            Some("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v")
        ));
        assert!(!evm.matches_chain("tron", Some("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")));
    }

    #[test]
    fn matches_chain_solana() {
        let sol = CrossChainAddressFamily::Solana;
        assert!(sol.matches_chain("solana", None));
        assert!(sol.matches_chain("Solana", None));
        assert!(!sol.matches_chain("ethereum", None));
        assert!(!sol.matches_chain("tron", None));
    }

    #[test]
    fn matches_chain_tron() {
        let tron = CrossChainAddressFamily::Tron;
        assert!(tron.matches_chain("tron", None));
        assert!(tron.matches_chain("TRON", None));
        assert!(!tron.matches_chain("ethereum", None));
        assert!(!tron.matches_chain("solana", None));
    }

    #[test]
    fn of_route_is_named_by_the_chain_its_contract_or_its_chain_id() {
        use CrossChainAddressFamily::{Evm, Solana, Tron, Xrp, Zcash};
        for (chain, chain_id, contract, family) in [
            ("base", Some("8453"), Some(EVM_ADDR), Some(Evm)),
            ("base", Some("8453"), None, Some(Evm)),
            ("ethereum", None, None, Some(Evm)),
            (
                "hypercore",
                Some("1337"),
                Some("0x00000000000000000000000000000000"),
                Some(Evm),
            ),
            // Tron's chain id is decimal too, but its name comes first.
            ("tron", Some("728126428"), None, Some(Tron)),
            (
                "solana",
                Some("solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp"),
                None,
                Some(Solana),
            ),
            ("xrp", Some("xrp:mainnet"), None, Some(Xrp)),
            ("zcash", Some("zcash:mainnet"), None, Some(Zcash)),
            ("plasma", None, None, None),
            ("sui", Some("sui:mainnet"), None, None),
        ] {
            assert_eq!(
                CrossChainAddressFamily::of_route(chain, chain_id, contract),
                family,
                "{chain}"
            );
        }
    }

    // -- try_parse_cross_chain_address ----------------------------------------

    #[test]
    fn try_parse_bare_evm_address() {
        let info = try_parse(EVM_ADDR).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Evm);
        assert_eq!(info.address, EVM_ADDR);
        assert!(info.contract_address.is_none());
        assert!(info.chain_id.is_none());
        assert!(info.amount.is_none());
    }

    #[test]
    fn try_parse_bare_solana_address() {
        let info = try_parse(SOLANA_ADDR).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Solana);
        assert!(info.contract_address.is_none());
    }

    #[test]
    fn try_parse_bare_tron_address() {
        let info = try_parse(TRON_ADDR).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Tron);
        assert!(info.contract_address.is_none());
    }

    #[test]
    fn try_parse_rejects_non_address() {
        assert!(try_parse("not-an-address").is_none());
    }

    #[test]
    fn try_parse_evm_erc20_uri() {
        let uri = format!("ethereum:{USDC_CONTRACT}/transfer?address={EVM_ADDR}&uint256=1000000");
        let info = try_parse(&uri).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Evm);
        assert_eq!(info.address, EVM_ADDR);
        assert_eq!(info.contract_address.as_deref(), Some(USDC_CONTRACT));
        assert_eq!(info.amount, Some(base_units(1_000_000)));
    }

    #[test]
    fn try_parse_evm_with_chain_id() {
        let uri = format!("ethereum:{EVM_ADDR}@8453?value=5000");
        let info = try_parse(&uri).unwrap();
        assert_eq!(info.chain_id, Some(8453));
        assert_eq!(info.amount, Some(base_units(5000)));
    }

    #[test]
    fn try_parse_solana_spl_token_uri() {
        let mint = SOLANA_ADDR;
        let recipient = "mvines9iiHiQTysrwkJjGf2gb9Ex9jXJX8ns3qwf2kN";
        let uri = format!("solana:{recipient}?spl-token={mint}&amount=100");
        let info = try_parse(&uri).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Solana);
        assert_eq!(info.address, recipient);
        assert_eq!(info.contract_address.as_deref(), Some(mint));
        assert_eq!(info.amount, Some(decimal("100")));
    }

    #[test]
    fn try_parse_tron_trc20_uri() {
        let contract = TRON_ADDR;
        let recipient = "TN3W4H6rK2ce4vX9YnFQHwKENnHjoxb3m9";
        let uri = format!("tron:{recipient}?token={contract}&amount=200");
        let info = try_parse(&uri).unwrap();
        assert_eq!(info.address_family, CrossChainAddressFamily::Tron);
        assert_eq!(info.address, recipient);
        assert_eq!(info.contract_address.as_deref(), Some(contract));
        assert_eq!(info.amount, Some(decimal("200")));
    }

    #[test]
    fn try_parse_uri_mismatched_scheme_and_address_returns_none() {
        assert!(try_parse("solana:0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913").is_none());
    }

    // -- format_cross_chain_uri -----------------------------------------------

    /// EVM ERC-20 transfer URI round-trips through `parse_cross_chain_uri`
    /// to the same address / contract / `chain_id` / amount.
    #[test]
    fn format_evm_erc20_roundtrips_through_parser() {
        let uri = format_cross_chain_uri(
            CrossChainAddressFamily::Evm,
            "0xC0Ffee0000000000000000000000000000000000",
            Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
            Some("8453"),
            1_000_000,
        );
        assert_eq!(
            uri,
            "ethereum:0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913@8453/transfer\
             ?address=0xC0Ffee0000000000000000000000000000000000&uint256=1000000"
        );
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.scheme, "ethereum");
        assert_eq!(parsed.address, "0xC0Ffee0000000000000000000000000000000000");
        assert_eq!(
            parsed.contract_address.as_deref(),
            Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913")
        );
        assert_eq!(parsed.chain_id, Some(8453));
        assert_eq!(parsed.amount, Some(base_units(1_000_000)));
    }

    /// EVM native send (no contract) uses `value=` per EIP-681.
    #[test]
    fn format_evm_native_uses_value_param() {
        let uri = format_cross_chain_uri(
            CrossChainAddressFamily::Evm,
            "0xC0Ffee0000000000000000000000000000000000",
            None,
            Some("1"),
            42,
        );
        assert_eq!(
            uri,
            "ethereum:0xC0Ffee0000000000000000000000000000000000@1?value=42"
        );
        let parsed = parse_uri(&uri).unwrap();
        assert_eq!(parsed.address, "0xC0Ffee0000000000000000000000000000000000");
        assert!(parsed.contract_address.is_none());
        assert_eq!(parsed.chain_id, Some(1));
        assert_eq!(parsed.amount, Some(base_units(42)));
    }

    #[test]
    fn format_evm_without_chain_id_drops_the_suffix() {
        let uri = format_cross_chain_uri(
            CrossChainAddressFamily::Evm,
            "0xC0Ffee0000000000000000000000000000000000",
            None,
            None,
            1,
        );
        assert_eq!(
            uri,
            "ethereum:0xC0Ffee0000000000000000000000000000000000?value=1"
        );
    }

    /// Solana wallets don't reliably honor Solana Pay URI parameters in
    /// practice (Phantom partial, Solflare none), so we return the bare
    /// address and let the integrator drive amount/token rendering.
    #[test]
    fn format_solana_returns_bare_address() {
        let addr = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        for contract in [None, Some("Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB")] {
            let out = format_cross_chain_uri(
                CrossChainAddressFamily::Solana,
                addr,
                contract,
                None,
                1_500_000,
            );
            assert_eq!(out, addr);
        }
    }

    /// Tron has no published URI standard, so return the bare address.
    #[test]
    fn format_tron_returns_bare_address() {
        let addr = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
        for contract in [None, Some("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")] {
            let out =
                format_cross_chain_uri(CrossChainAddressFamily::Tron, addr, contract, None, 500);
            assert_eq!(out, addr);
        }
    }

    // -- XRP and Zcash --------------------------------------------------------

    /// The XRP Ledger genesis account.
    const XRP_ADDR: &str = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";
    const ZCASH_T1_ADDR: &str = "t1KRqwQhktLV4BjbNLiuH6pb3AMoszZKcQB";
    const ZCASH_T3_ADDR: &str = "t3Mg6o2UpMFVtrzqGs7f2VTS6DaiPnFT5rL";

    fn with_last_char(address: &str, last: char) -> String {
        let mut changed = address.to_string();
        changed.pop();
        changed.push(last);
        changed
    }

    #[test]
    fn detects_xrp_classic_addresses() {
        for address in [
            XRP_ADDR,
            "rpZNAnHcvr6TbaY7QJa9yrVfu6coDz9pPH",
            "raLnyR4PTuc5SgXGHqYA894a4eoKqoFwu",
        ] {
            assert_eq!(
                detect_address_family(address),
                Some(CrossChainAddressFamily::Xrp),
                "{address}"
            );
        }
    }

    #[test]
    fn rejects_xrp_with_bad_checksum_and_x_addresses() {
        assert_eq!(detect_address_family(&with_last_char(XRP_ADDR, 'j')), None);
        // An X-address carries a destination tag that a bridge can't pass on.
        assert_eq!(
            detect_address_family("X7AcgcsBL6XDcUb289X4mJ8djcdyKaB5hJDWMArnXr61cqZ"),
            None
        );
    }

    #[test]
    fn detects_zcash_transparent_addresses() {
        for address in [
            ZCASH_T1_ADDR,
            ZCASH_T3_ADDR,
            "t1Hxw6JqWMnhDK5jRCieg5bFHM2qt7UtQvu",
        ] {
            assert_eq!(
                detect_address_family(address),
                Some(CrossChainAddressFamily::Zcash),
                "{address}"
            );
        }
    }

    #[test]
    fn rejects_other_zcash_addresses() {
        for address in [
            // Bad checksum.
            with_last_char(ZCASH_T1_ADDR, 'C').as_str(),
            // Testnet transparent.
            "tm9ogR9KukTCiTKvrsSxQwFv2x1vhZTydav",
            // Sapling and unified addresses are shielded.
            "zs1z7rejlpsa98s2rrrfkwmaxu53e4ue0ulcrw0h4x5g8jl04tak0d3mm47vdtahatqrlkngh9sly",
            "u1l8xunezsvhq8fgzfl7404m450nwnd76zshscn6nfys7vyz2ywyh4cc5daaq0c7q2su5lqfh23sp7fkf3kt27ve5948mzpfdvckzaect2jtte308mkwlycj2u0eac077wu70vqcetkxf",
            // TEX (ZIP-320).
            "tex1s2rt77ggv6q989lr49rkgzmh5slsksa9khdgte",
        ] {
            assert_eq!(detect_address_family(address), None, "{address}");
        }
    }

    #[test]
    fn xrp_and_zcash_match_chains_by_name() {
        let xrp = CrossChainAddressFamily::Xrp;
        assert!(xrp.matches_chain("xrp", None));
        assert!(xrp.matches_chain("XRP", None));
        assert!(!xrp.matches_chain("ethereum", None));

        let zcash = CrossChainAddressFamily::Zcash;
        assert!(zcash.matches_chain("zcash", None));
        assert!(!zcash.matches_chain("bitcoin", None));
    }

    #[test]
    fn xrp_and_zcash_compare_exactly() {
        assert!(CrossChainAddressFamily::Xrp.addresses_equal(XRP_ADDR, XRP_ADDR));
        assert!(
            !CrossChainAddressFamily::Xrp.addresses_equal(XRP_ADDR, &XRP_ADDR.to_ascii_lowercase())
        );
        assert!(
            !CrossChainAddressFamily::Zcash
                .addresses_equal(ZCASH_T1_ADDR, &ZCASH_T1_ADDR.to_ascii_uppercase())
        );
    }

    #[test]
    fn try_parse_bare_xrp_and_zcash_addresses() {
        let xrp = try_parse(XRP_ADDR).unwrap();
        assert_eq!(xrp.address_family, CrossChainAddressFamily::Xrp);
        assert!(xrp.contract_address.is_none());

        let zcash = try_parse(ZCASH_T3_ADDR).unwrap();
        assert_eq!(zcash.address_family, CrossChainAddressFamily::Zcash);
    }

    /// Only bare addresses parse: an `xrpl:` URI can carry a destination tag,
    /// and ZIP-321 amounts are decimal ZEC.
    #[test]
    fn try_parse_rejects_xrp_and_zcash_uris() {
        assert!(try_parse(&format!("xrpl:{XRP_ADDR}?dt=12345")).is_none());
        assert!(try_parse(&format!("zcash:{ZCASH_T1_ADDR}?amount=1.5")).is_none());
    }

    #[test]
    fn format_xrp_and_zcash_return_bare_addresses() {
        for (family, address) in [
            (CrossChainAddressFamily::Xrp, XRP_ADDR),
            (CrossChainAddressFamily::Zcash, ZCASH_T1_ADDR),
        ] {
            assert_eq!(
                format_cross_chain_uri(family, address, None, Some("1"), 1_000),
                address
            );
        }
    }
}
