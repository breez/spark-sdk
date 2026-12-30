//! Token identifier derivation, ported from `ComputeTokenIdentifier` in
//! `spark/common/token_metadata.go` (github.com/buildonspark/spark).
//!
//! The identifier is a hash over the create fields, issuer key included, so a
//! metadata record whose identifier recomputes from its own fields cannot pair
//! one token's identifier with another token's issuer.

use bitcoin::hashes::{Hash, HashEngine, sha256};
use bitcoin::secp256k1::PublicKey;

use super::{TokenMetadata, bech32m_decode_token_id};
use crate::Network;

/// Version field of the identifier format that covers extra metadata.
const EXTENSIONS_VERSION: u64 = 2;

impl TokenMetadata {
    /// Whether this is the token `issuer` created: it names `issuer` and its identifier derives
    /// from that key.
    pub fn is_issued_by(&self, issuer: &PublicKey, network: Network) -> bool {
        self.issuer_public_key == *issuer && self.has_valid_identifier(network)
    }

    /// Whether [`TokenMetadata::identifier`] is the one the operators derive from the other fields.
    /// Tokens in an identifier format newer than this SDK fail too.
    fn has_valid_identifier(&self, network: Network) -> bool {
        let Ok(identifier) = bech32m_decode_token_id(&self.identifier, Some(network)) else {
            return false;
        };
        match self.extra_metadata.as_deref() {
            Some(extra) if !extra.is_empty() => {
                self.identifier_with_extensions(network) == Some(identifier)
            }
            // The operator picks the format by whether extra metadata is absent or empty, which
            // a stored or relayed record may not preserve. Both formats hash the issuer key.
            _ => {
                self.identifier_v1(network).as_ref() == Some(&identifier)
                    || self.identifier_with_extensions(network).as_ref() == Some(&identifier)
            }
        }
    }

    fn identifier_v1(&self, network: Network) -> Option<Vec<u8>> {
        let decimals = u8::try_from(self.decimals).ok()?;
        let mut engine = sha256::Hash::engine();
        for part in [
            &[1][..],
            &self.issuer_public_key.serialize(),
            self.name.as_bytes(),
            self.ticker.as_bytes(),
            &[decimals],
            &self.max_supply.to_be_bytes(),
            &[u8::from(self.is_freezable)],
            &network_magic(network).to_be_bytes(),
        ] {
            engine.input(sha256::Hash::hash(part).as_byte_array());
        }
        // Creation layer 1 is L1, layer 2 is Spark followed by the creation entity key.
        let layer = match self.creation_entity_public_key {
            None => sha256::Hash::hash(&[1]),
            Some(key) => sha256::Hash::hash(&[&[2][..], &key.serialize()].concat()),
        };
        engine.input(layer.as_byte_array());
        Some(sha256::Hash::from_engine(engine).to_byte_array().to_vec())
    }

    /// Object hash of the operator's `UnencodedTokenIdentifier` message, field numbers as in
    /// `spark_token_internal.proto`. Scalars at their default value are left out, as the
    /// protobuf hasher does.
    fn identifier_with_extensions(&self, network: Network) -> Option<Vec<u8>> {
        if self.decimals > 255 {
            return None;
        }
        let creation_entity_public_key = self
            .creation_entity_public_key
            .map_or([0; 33], |key| key.serialize());
        let mut fields = vec![
            (1, hash_int(EXTENSIONS_VERSION)),
            (2, hash_bytes(&self.issuer_public_key.serialize())),
        ];
        if !self.name.is_empty() {
            fields.push((3, hash_tagged(b"u", self.name.as_bytes())));
        }
        if !self.ticker.is_empty() {
            fields.push((4, hash_tagged(b"u", self.ticker.as_bytes())));
        }
        if self.decimals != 0 {
            fields.push((5, hash_int(u64::from(self.decimals))));
        }
        fields.push((6, hash_bytes(&self.max_supply.to_be_bytes())));
        if self.is_freezable {
            fields.push((7, hash_tagged(b"b", b"1")));
        }
        let proto_network = u64::try_from(network.to_proto_network() as i32).ok()?;
        fields.push((8, hash_int(proto_network)));
        fields.push((9, hash_bytes(&creation_entity_public_key)));
        if let Some(extra) = self.extra_metadata.as_deref().filter(|m| !m.is_empty()) {
            fields.push((10, hash_bytes(extra)));
        }

        let mut engine = sha256::Hash::engine();
        engine.input(b"d");
        for (number, value) in fields {
            engine.input(&hash_int(number));
            engine.input(&value);
        }
        Some(sha256::Hash::from_engine(engine).to_byte_array().to_vec())
    }
}

/// Network magic as btcd's `wire.BitcoinNet`, which the identifier hashes big-endian.
fn network_magic(network: Network) -> u32 {
    match network {
        Network::Mainnet => 0xd9b4_bef9,
        Network::Testnet => 0x0709_110b,
        Network::Regtest => 0xdab5_bffa,
        Network::Signet => 0x40cf_030a,
    }
}

fn hash_tagged(tag: &[u8], value: &[u8]) -> [u8; 32] {
    sha256::Hash::hash(&[tag, value].concat()).to_byte_array()
}

fn hash_int(value: u64) -> [u8; 32] {
    hash_tagged(b"i", &value.to_be_bytes())
}

fn hash_bytes(value: &[u8]) -> [u8; 32] {
    hash_tagged(b"r", value)
}

#[cfg(test)]
mod tests;
