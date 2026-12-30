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
mod tests;
