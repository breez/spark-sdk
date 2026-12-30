use bitcoin::secp256k1::{Secp256k1, SecretKey};
use macros::test_all;

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// From the BIP-352 test vectors.
const VECTOR_ADDRESS: &str = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";

fn keys() -> (PublicKey, PublicKey) {
    let secp = Secp256k1::new();
    let key =
        |seed: u8| PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[seed; 32]).unwrap());
    (key(1), key(2))
}

fn encode(hrp: &str, version: Fe32, payload: &[u8]) -> String {
    payload
        .iter()
        .copied()
        .bytes_to_fes()
        .with_checksum::<Bech32m>(&Hrp::parse(hrp).unwrap())
        .with_witness_version(version)
        .chars()
        .collect()
}

fn key_bytes() -> Vec<u8> {
    let (scan_key, spend_key) = keys();
    [scan_key.serialize(), spend_key.serialize()].concat()
}

#[test_all]
fn test_decode_vector() {
    let address: SilentPaymentAddress = VECTOR_ADDRESS.parse().unwrap();
    assert!(address.is_valid_for_network(Network::Mainnet));
    assert_eq!(address.to_string(), VECTOR_ADDRESS);
}

#[test_all]
fn test_uppercase() {
    let address: SilentPaymentAddress = VECTOR_ADDRESS.to_uppercase().parse().unwrap();
    assert_eq!(address.to_string(), VECTOR_ADDRESS);
}

#[test_all]
fn test_mixed_case() {
    let mixed = format!("SP{}", VECTOR_ADDRESS.strip_prefix("sp").unwrap());
    assert!(matches!(
        mixed.parse::<SilentPaymentAddress>(),
        Err(SilentPaymentAddressError::Encoding(_))
    ));
}

#[test_all]
fn test_networks() {
    let (scan_key, spend_key) = keys();
    let cases = [
        ("sp", Network::Mainnet, [true, false, false, false]),
        ("tsp", Network::Testnet, [false, true, true, false]),
        ("tsp", Network::Signet, [false, true, true, false]),
        ("sprt", Network::Regtest, [false, false, false, true]),
    ];
    let networks = [
        Network::Mainnet,
        Network::Testnet,
        Network::Signet,
        Network::Regtest,
    ];
    for (hrp, network, valid) in cases {
        let encoded = encode(hrp, Fe32::Q, &key_bytes());
        let address: SilentPaymentAddress = encoded.parse().unwrap();
        assert_eq!(
            address,
            SilentPaymentAddress::new(scan_key, spend_key, network)
        );
        assert_eq!(address.to_string(), encoded);
        for (network, valid) in networks.iter().zip(valid) {
            assert_eq!(
                address.is_valid_for_network(*network),
                valid,
                "{hrp} {network}"
            );
        }
    }
}

#[test_all]
fn test_unknown_prefix() {
    assert!(matches!(
        encode("bc", Fe32::Q, &key_bytes()).parse::<SilentPaymentAddress>(),
        Err(SilentPaymentAddressError::UnknownPrefix(_))
    ));
}

#[test_all]
fn test_versions() {
    let mut longer = key_bytes();
    longer.push(0);
    for (version, payload) in [
        (Fe32::P, key_bytes()),
        (Fe32::P, longer),
        (Fe32::L, key_bytes()),
    ] {
        assert_eq!(
            encode("sp", version, &payload).parse::<SilentPaymentAddress>(),
            Err(SilentPaymentAddressError::UnsupportedVersion),
            "version {}",
            version.to_u8()
        );
    }
}

#[test_all]
fn test_lengths() {
    let keys = key_bytes();
    let mut longer = keys.clone();
    longer.push(0);
    for payload in [&keys[..65], &longer[..], &[]] {
        assert_eq!(
            encode("sp", Fe32::Q, payload).parse::<SilentPaymentAddress>(),
            Err(SilentPaymentAddressError::InvalidLength(payload.len())),
        );
    }
}

#[test_all]
fn test_invalid_key() {
    let mut payload = key_bytes();
    // No point on the curve has an x coordinate above the field size.
    payload[34..].fill(0xff);
    assert_eq!(
        encode("sp", Fe32::Q, &payload).parse::<SilentPaymentAddress>(),
        Err(SilentPaymentAddressError::InvalidKey)
    );
}

#[test_all]
fn test_non_zero_padding() {
    let mut fes: Vec<Fe32> = key_bytes().into_iter().bytes_to_fes().collect();
    let last = fes.pop().unwrap();
    fes.push(Fe32::try_from(last.to_u8() | 1).unwrap());
    let encoded: String = fes
        .into_iter()
        .with_checksum::<Bech32m>(&HRP_MAINNET)
        .with_witness_version(Fe32::Q)
        .chars()
        .collect();
    assert_eq!(
        encoded.parse::<SilentPaymentAddress>(),
        Err(SilentPaymentAddressError::NonCanonical)
    );
}
