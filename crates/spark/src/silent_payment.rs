use std::{
    fmt::{self, Write},
    str::FromStr,
};

use bitcoin::{
    bech32::{
        Bech32m, Fe32, Hrp,
        primitives::{
            decode::CheckedHrpstring,
            iter::{ByteIterExt, Fe32IterExt},
        },
    },
    secp256k1::{PublicKey, constants::PUBLIC_KEY_SIZE},
};

use crate::Network;

const HRP_MAINNET: Hrp = Hrp::parse_unchecked("sp");
const HRP_TESTNET: Hrp = Hrp::parse_unchecked("tsp");
const HRP_REGTEST: Hrp = Hrp::parse_unchecked("sprt");

/// A version 0 BIP-352 silent payment address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SilentPaymentAddress {
    pub scan_key: PublicKey,
    /// The receiver's spend key, including any label tweak.
    pub spend_key: PublicKey,
    prefix: Prefix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Prefix {
    Mainnet,
    Testnet,
    Regtest,
}

impl Prefix {
    fn hrp(self) -> Hrp {
        match self {
            Prefix::Mainnet => HRP_MAINNET,
            Prefix::Testnet => HRP_TESTNET,
            Prefix::Regtest => HRP_REGTEST,
        }
    }

    fn from_hrp(hrp: Hrp) -> Option<Self> {
        [Prefix::Mainnet, Prefix::Testnet, Prefix::Regtest]
            .into_iter()
            .find(|prefix| prefix.hrp() == hrp)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SilentPaymentAddressError {
    #[error("not a valid bech32m string: {0}")]
    Encoding(String),
    #[error("unknown silent payment address prefix: {0}")]
    UnknownPrefix(String),
    #[error("only version 0 silent payment addresses are supported")]
    UnsupportedVersion,
    #[error("a silent payment address has 66 bytes of keys, this one has {0}")]
    InvalidLength(usize),
    #[error("the address contains a value that is not a public key")]
    InvalidKey,
    #[error("the address is not in its canonical encoding")]
    NonCanonical,
}

impl SilentPaymentAddress {
    pub fn new(scan_key: PublicKey, spend_key: PublicKey, network: Network) -> Self {
        let prefix = match network {
            Network::Mainnet => Prefix::Mainnet,
            Network::Testnet | Network::Signet => Prefix::Testnet,
            Network::Regtest => Prefix::Regtest,
        };
        Self {
            scan_key,
            spend_key,
            prefix,
        }
    }

    /// Testnet and signet addresses share one prefix, so an address can be
    /// valid on more than one network.
    pub fn is_valid_for_network(&self, network: Network) -> bool {
        match network {
            Network::Mainnet => self.prefix == Prefix::Mainnet,
            Network::Testnet | Network::Signet => self.prefix == Prefix::Testnet,
            Network::Regtest => self.prefix == Prefix::Regtest,
        }
    }
}

impl FromStr for SilentPaymentAddress {
    type Err = SilentPaymentAddressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut checked = CheckedHrpstring::new::<Bech32m>(s)
            .map_err(|e| SilentPaymentAddressError::Encoding(e.to_string()))?;
        let prefix = Prefix::from_hrp(checked.hrp())
            .ok_or_else(|| SilentPaymentAddressError::UnknownPrefix(checked.hrp().to_string()))?;
        if checked.data_part_ascii_no_checksum().is_empty() {
            return Err(SilentPaymentAddressError::InvalidLength(0));
        }
        if checked.remove_witness_version() != Some(Fe32::Q) {
            return Err(SilentPaymentAddressError::UnsupportedVersion);
        }

        let payload: Vec<u8> = checked.byte_iter().collect();
        if payload.len() != 2 * PUBLIC_KEY_SIZE {
            return Err(SilentPaymentAddressError::InvalidLength(payload.len()));
        }
        let (scan_key, spend_key) = payload.split_at(PUBLIC_KEY_SIZE);
        let address = Self {
            scan_key: PublicKey::from_slice(scan_key)
                .map_err(|_| SilentPaymentAddressError::InvalidKey)?,
            spend_key: PublicKey::from_slice(spend_key)
                .map_err(|_| SilentPaymentAddressError::InvalidKey)?,
            prefix,
        };

        // Decoding drops the padding bits below the last byte, so an address
        // with non-zero padding would decode to the same keys.
        if address.to_string() != s.to_ascii_lowercase() {
            return Err(SilentPaymentAddressError::NonCanonical);
        }
        Ok(address)
    }
}

impl fmt::Display for SilentPaymentAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut payload = [0u8; 2 * PUBLIC_KEY_SIZE];
        payload[..PUBLIC_KEY_SIZE].copy_from_slice(&self.scan_key.serialize());
        payload[PUBLIC_KEY_SIZE..].copy_from_slice(&self.spend_key.serialize());
        let hrp = self.prefix.hrp();
        let encoded = payload
            .iter()
            .copied()
            .bytes_to_fes()
            .with_checksum::<Bech32m>(&hrp)
            .with_witness_version(Fe32::Q)
            .chars();
        for c in encoded {
            f.write_char(c)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
