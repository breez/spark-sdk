#![allow(clippy::similar_names)]

use bech32::{
    Bech32m, Fe32, Hrp,
    primitives::iter::{ByteIterExt, Fe32IterExt},
};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use macros::async_test_all;
use rstest::rstest;
use serde_json::json;
use spark_wallet::{Network, SilentPaymentAddress};

use crate::input::error::Bip21Error;
use crate::input::parser::InputParser;
use crate::input::{
    Bip21Details, Bip21Extra, BitcoinAddressDetails, ExternalInputParser, InputType,
    MAX_INPUT_LENGTH, MAX_PAYMENT_METHODS, ParseError, validate_lightning_address_format,
};
use crate::network::BitcoinNetwork;
use crate::test_utils::mock_dns_resolver::MockDnsResolver;
use crate::test_utils::mock_rest_client::{MockResponse, MockRestClient};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Three bytes per character, so byte offsets 8 and 10, the lengths of the
/// `bitcoin:` and `lightning:` prefixes, fall inside a character.
const MULTIBYTE_INPUT: &str = "こんにちは世界";

/// BIP21 amounts which can lead to rounding errors.
/// The format is: (sat amount, BIP21 BTC amount)
fn get_bip21_rounding_test_vectors() -> Vec<(u64, f64)> {
    vec![
        (999, 0.0000_0999),
        (1_000, 0.0000_1000),
        (59_810, 0.0005_9810),
    ]
}

fn mock_lnurl_pay_endpoint(mock_rest_client: &MockRestClient, error: Option<String>) {
    let response_body = match error {
            None => json!({
                "callback":"https://localhost/lnurl-pay/callback/db945b624265fc7f5a8d77f269f7589d789a771bdfd20e91a3cf6f50382a98d7",
                "tag": "payRequest",
                "maxSendable": 16000,
                "minSendable": 4000,
                "metadata": "[
                    [\"text/plain\",\"WRhtV\"],
                    [\"text/long-desc\",\"MBTrTiLCFS\"],
                    [\"image/png;base64\",\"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\"]
                ]",
                "commentAllowed": 0,
                "payerData":{
                    "name": { "mandatory":false },
                    "pubkey": { "mandatory":false },
                    "identifier": { "mandatory":false },
                    "email":{ "mandatory":false },
                    "auth": { "mandatory":false, "k1":"18ec6d5b96db6f219baed2f188aee7359fcf5bea11bb7d5b47157519474c2222" }
                }
            }).to_string(),
            Some(err_reason) => json!({
                "status": "ERROR",
                "reason": err_reason
            })
            .to_string(),
        };

    mock_rest_client.add_response(MockResponse::new(200, response_body));
}

fn mock_lnurl_withdraw_endpoint(mock_rest_client: &MockRestClient, error: Option<String>) {
    let (response_body, status_code) = match error {
            None => (json!({
                "tag": "withdrawRequest",
                "callback": "https://localhost/lnurl-withdraw/callback/e464f841c44dbdd86cee4f09f4ccd3ced58d2e24f148730ec192748317b74538",
                "k1": "37b4c919f871c090830cc47b92a544a30097f03430bc39670b8ec0da89f01a81",
                "minWithdrawable": 3000,
                "maxWithdrawable": 12000,
                "defaultDescription": "sample withdraw",
            }).to_string(), 200),
            Some(err_reason) => (json!({
                "status": "ERROR",
                "reason": err_reason
            })
            .to_string(), 400),
        };

    mock_rest_client.add_response(MockResponse::new(status_code, response_body));
}

#[async_test_all]
async fn test_bip21_multiple_params() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // Duplicate label parameter
    let bip21_with_duplicate_label = format!("bitcoin:{addr}?label=first&label=second");
    let result = input_parser.parse(&bip21_with_duplicate_label).await;
    assert!(matches!(result, Err(ParseError::Bip21Error(_))));

    // Duplicate message parameter
    let bip21_with_duplicate_message = format!("bitcoin:{addr}?message=first&message=second");
    let result = input_parser.parse(&bip21_with_duplicate_message).await;
    assert!(matches!(result, Err(ParseError::Bip21Error(_))));

    // Duplicate amount parameter
    let bip21_with_duplicate_amount = format!("bitcoin:{addr}?amount=0.001&amount=0.002");
    let result = input_parser.parse(&bip21_with_duplicate_amount).await;
    assert!(matches!(result, Err(ParseError::Bip21Error(_))));
}

#[async_test_all]
async fn test_bip21_required_parameter() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with unknown required parameter
    let bip21_with_req = format!("bitcoin:{addr}?req-unknown=value");
    let result = input_parser.parse(&bip21_with_req).await;

    assert!(matches!(result, Err(ParseError::Bip21Error(_))));

    // BIP21 with known required parameter
    let bip21_with_known_req = format!("bitcoin:{addr}?req-amount=0.001");
    let result = input_parser.parse(&bip21_with_known_req).await;

    assert!(matches!(
        result,
        Ok(InputType::Bip21(bip21))
        if bip21.amount_sat == Some(100_000)
    ));
}

#[async_test_all]
async fn test_bip21_url_encoded_values() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with URL-encoded values
    let encoded_message = "Hello%20World%21%20%26%20Special%20chars%3A%20%24%25";
    let bip21_with_encoded = format!("bitcoin:{addr}?message={encoded_message}");
    let result = input_parser.parse(&bip21_with_encoded).await;

    assert!(matches!(
        result,
        Ok(InputType::Bip21(bip21))
        if bip21.message.as_deref() == Some("Hello World! & Special chars: $%")
    ));
}

#[async_test_all]
async fn test_bip21_with_extra_parameters() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with custom parameters
    let bip21_with_extra = format!("bitcoin:{addr}?amount=0.001&custom=value&another=param");
    let result = input_parser.parse(&bip21_with_extra).await;

    assert!(matches!(
        result,
        Ok(InputType::Bip21(bip21))
        if bip21.extras.len() == 2 &&
           bip21.extras.contains(&Bip21Extra{ key: "custom".to_string(), value: "value".to_string()}) &&
           bip21.extras.contains(&Bip21Extra{ key: "another".to_string(), value: "param".to_string()})
    ));
}

#[async_test_all]
async fn test_bip21_with_invalid_amount() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with invalid amount format
    let bip21_with_invalid_amount = format!("bitcoin:{addr}?amount=invalid");
    let result = input_parser.parse(&bip21_with_invalid_amount).await;

    assert!(matches!(result, Err(ParseError::Bip21Error(_))));
}

#[async_test_all]
async fn test_bip21_with_invalid_lightning() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with invalid lightning parameter
    let bip21_with_invalid_ln = format!("bitcoin:{addr}?lightning=invalidlndata");
    let result = input_parser.parse(&bip21_with_invalid_ln).await;

    assert!(matches!(result, Err(ParseError::Bip21Error(_))));
}

#[async_test_all]
async fn test_bip21_with_invalid_message_encoding() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    // Invalid UTF-8 sequence in message
    let bip21_with_invalid_message = format!("bitcoin:{addr}?message=%FF%FE%FD");
    let result = input_parser.parse(&bip21_with_invalid_message).await;

    assert!(matches!(result, Err(ParseError::Bip21Error(_))));
}

#[async_test_all]
async fn test_bip21_with_invalid_silent_payment() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with invalid silent payment parameter
    let bip21_with_invalid_sp = format!("bitcoin:{addr}?sp=invalidspaddress");
    let result = input_parser.parse(&bip21_with_invalid_sp).await;

    assert!(matches!(
        result,
        Err(ParseError::Bip21Error(Bip21Error::InvalidParameter(_)))
    ));
}

/// From the BIP-352 test vectors.
const SILENT_PAYMENT_ADDRESS: &str = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";

fn silent_payment_keys() -> (PublicKey, PublicKey) {
    let secp = Secp256k1::new();
    let key =
        |seed: u8| PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[seed; 32]).unwrap());
    (key(1), key(2))
}

async fn parse(input: &str) -> Result<InputType, ParseError> {
    InputParser::new(MockDnsResolver::new(), MockRestClient::new(), None)
        .parse(input)
        .await
}

#[async_test_all]
async fn test_silent_payment_address() {
    let result = parse(SILENT_PAYMENT_ADDRESS).await;
    assert!(matches!(
        result,
        Ok(InputType::SilentPaymentAddress(BitcoinAddressDetails {
            address,
            network: BitcoinNetwork::Bitcoin,
            source: _,
        })) if address == SILENT_PAYMENT_ADDRESS
    ));
}

#[async_test_all]
async fn test_silent_payment_address_uppercase() {
    let result = parse(&SILENT_PAYMENT_ADDRESS.to_uppercase()).await;
    assert!(matches!(
        result,
        Ok(InputType::SilentPaymentAddress(BitcoinAddressDetails { address, .. }))
            if address == SILENT_PAYMENT_ADDRESS
    ));
}

#[async_test_all]
async fn test_silent_payment_address_networks() {
    let (scan_key, spend_key) = silent_payment_keys();
    for (network, expected) in [
        (Network::Signet, BitcoinNetwork::Signet),
        (Network::Regtest, BitcoinNetwork::Regtest),
    ] {
        let address = SilentPaymentAddress::new(scan_key, spend_key, network).to_string();
        let result = parse(&address).await;
        assert!(
            matches!(
                &result,
                Ok(InputType::SilentPaymentAddress(BitcoinAddressDetails { network, .. }))
                    if *network == expected
            ),
            "{address}: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_silent_payment_address_version_1() {
    let (scan_key, spend_key) = silent_payment_keys();
    let payload = [scan_key.serialize(), spend_key.serialize()].concat();
    let address: String = payload
        .into_iter()
        .bytes_to_fes()
        .with_checksum::<Bech32m>(&Hrp::parse("sp").unwrap())
        .with_witness_version(Fe32::P)
        .chars()
        .collect();
    assert!(matches!(
        parse(&address).await,
        Err(ParseError::InvalidInput)
    ));
}

#[async_test_all]
async fn test_bip21_with_silent_payment() {
    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    let result = parse(&format!("bitcoin:{addr}?sp={SILENT_PAYMENT_ADDRESS}")).await;

    let Ok(InputType::Bip21(Bip21Details {
        payment_methods, ..
    })) = result
    else {
        panic!("expected a BIP21 URI, got {result:?}");
    };
    assert!(matches!(
        &payment_methods[..],
        [
            InputType::BitcoinAddress(_),
            InputType::SilentPaymentAddress(BitcoinAddressDetails { address, .. }),
        ] if address == SILENT_PAYMENT_ADDRESS
    ));
}

#[async_test_all]
async fn test_bip21_with_only_silent_payment() {
    let result = parse(&format!("bitcoin:?sp={SILENT_PAYMENT_ADDRESS}")).await;

    let Ok(InputType::Bip21(Bip21Details {
        payment_methods, ..
    })) = result
    else {
        panic!("expected a BIP21 URI, got {result:?}");
    };
    assert!(matches!(
        &payment_methods[..],
        [InputType::SilentPaymentAddress(BitcoinAddressDetails { address, .. })]
            if address == SILENT_PAYMENT_ADDRESS
    ));
}

#[async_test_all]
async fn test_bip21_with_missing_equals() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // BIP21 with an unknown parameter missing the equals sign
    let bip21_with_missing_equals = format!("bitcoin:{addr}?labelvalue");
    let result = input_parser.parse(&bip21_with_missing_equals).await;

    assert!(matches!(
        result,
        Ok(InputType::Bip21(Bip21Details { extras, label: None, payment_methods, .. }))
        if extras.is_empty() && payment_methods.len() == 1
    ));

    // BIP21 with an unknown required parameter missing the equals sign
    let bip21_with_missing_equals = format!("bitcoin:{addr}?req-labelvalue");
    let result = input_parser.parse(&bip21_with_missing_equals).await;

    assert!(matches!(
        result,
        Err(ParseError::Bip21Error(Bip21Error::UnknownRequiredParameter(key)))
        if key == "labelvalue"
    ));
}

#[async_test_all]
async fn test_bip21_with_known_parameter_missing_equals() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    for key in [
        "amount",
        "assetid",
        "label",
        "lightning",
        "lno",
        "message",
        "sp",
        "spark",
    ] {
        let result = input_parser.parse(&format!("bitcoin:{addr}?{key}")).await;
        assert!(
            matches!(
                &result,
                Err(ParseError::Bip21Error(Bip21Error::InvalidParameter(name))) if name == key
            ),
            "{key}: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_bip21_with_empty_parameters() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    for (params, expected_amount_sat, expected_label) in [
        ("", None, None),
        ("amount=0.001&", Some(100_000), None),
        ("&amount=0.001", Some(100_000), None),
        ("amount=0.001&&label=x", Some(100_000), Some("x")),
    ] {
        let bip21 = format!("bitcoin:{addr}?{params}");
        let result = input_parser.parse(&bip21).await;
        assert!(
            matches!(
                &result,
                Ok(InputType::Bip21(Bip21Details { amount_sat, extras, label, payment_methods, .. }))
                if *amount_sat == expected_amount_sat
                    && label.as_deref() == expected_label
                    && extras.is_empty()
                    && payment_methods.len() == 1
            ),
            "{bip21}: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_bip21_with_segwit_parameters() {
    use crate::network::BitcoinNetwork::{Bitcoin, Regtest, Signet};

    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // The addresses in the BIP-321 examples of these URIs have invalid
    // checksums. These are BIP-173 and BIP-350 test vectors.
    let mainnet_v0 = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
    let mainnet_v1 = "bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0";
    let testnet_v0 = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";
    // The witness program of mainnet_v0, encoded for regtest.
    let regtest_v0 = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
    let mainnet_v0_upper = mainnet_v0.to_uppercase();
    let mainnet_v1_upper = mainnet_v1.to_uppercase();

    for (bip21, expected_addresses) in [
        (
            format!("bitcoin:?bc={mainnet_v0}&bc={mainnet_v1}"),
            vec![(mainnet_v0, Bitcoin), (mainnet_v1, Bitcoin)],
        ),
        (
            format!("BITCOIN:{mainnet_v0_upper}?BC={mainnet_v1_upper}"),
            vec![(mainnet_v0, Bitcoin), (mainnet_v1, Bitcoin)],
        ),
        (
            format!("BITCOIN:?BC={mainnet_v0_upper}&BC={mainnet_v1_upper}"),
            vec![(mainnet_v0, Bitcoin), (mainnet_v1, Bitcoin)],
        ),
        // The parser reports signet for a tb address in the URI body too.
        (
            format!("bitcoin:?tb={testnet_v0}"),
            vec![(testnet_v0, Signet)],
        ),
        (
            format!("bitcoin:?bcrt={regtest_v0}"),
            vec![(regtest_v0, Regtest)],
        ),
        (
            format!("bitcoin:?req-bc={mainnet_v0}"),
            vec![(mainnet_v0, Bitcoin)],
        ),
    ] {
        let result = input_parser.parse(&bip21).await;
        let Ok(InputType::Bip21(Bip21Details {
            payment_methods, ..
        })) = &result
        else {
            panic!("{bip21}: {result:?}");
        };
        let addresses: Vec<_> = payment_methods
            .iter()
            .map(|payment_method| match payment_method {
                InputType::BitcoinAddress(details) => (details.address.as_str(), details.network),
                other => panic!("{bip21}: {other:?}"),
            })
            .collect();
        assert_eq!(addresses, expected_addresses, "{bip21}");
    }
}

#[async_test_all]
async fn test_bip21_with_invalid_segwit_parameters() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    let mainnet = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
    let testnet = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";
    let regtest = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
    // rust-bitcoin accepts this base58 testnet address for regtest.
    let testnet_base58 = "2N83imGV3gPwBzKJQvWJ7cRUY2SpUyU6A5e";
    // An address from the BIP-321 examples. Its checksum is invalid.
    let invalid_checksum = "bc1qufgy354j3kmvuch987xe4s40836x3h0lg8f5nq";

    for (bip21, key) in [
        (format!("bitcoin:?bc={testnet}"), "bc"),
        (format!("bitcoin:?bc={regtest}"), "bc"),
        (format!("bitcoin:?bc={addr}"), "bc"),
        (format!("bitcoin:?bc={invalid_checksum}"), "bc"),
        (format!("bitcoin:?tb={mainnet}"), "tb"),
        (format!("bitcoin:?bcrt={mainnet}"), "bcrt"),
        (format!("bitcoin:?bcrt={testnet_base58}"), "bcrt"),
        (format!("bitcoin:{addr}?bc"), "bc"),
        (format!("bitcoin:{addr}?bcrt"), "bcrt"),
        (format!("bitcoin:{addr}?tb"), "tb"),
    ] {
        let result = input_parser.parse(&bip21).await;
        assert!(
            matches!(
                &result,
                Err(ParseError::Bip21Error(Bip21Error::InvalidParameter(name))) if name == key
            ),
            "{bip21}: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_bip21_without_payment_methods() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // BIP21 without address or payment methods
    let bip21_no_methods = "bitcoin:?amount=0.001";
    let result = input_parser.parse(bip21_no_methods).await;

    assert!(matches!(result, Err(ParseError::Bip21Error(_))));
}

#[async_test_all]
async fn test_input_length_limit() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let uri = "bitcoin:1andreas3batLhQa2FawWjeyjCqyBzypd?foo=";
    let longest = format!(
        "{uri}{}",
        "a".repeat(MAX_INPUT_LENGTH.saturating_sub(uri.len()))
    );
    let result = input_parser.parse(&longest).await;
    assert!(matches!(result, Ok(InputType::Bip21(_))), "{result:?}");

    let result = input_parser.parse(&format!("{longest}a")).await;
    assert!(
        matches!(result, Err(ParseError::InputTooLong)),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_bip21_payment_method_limit() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let bc = "bc=bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj";
    let params = vec![bc; MAX_PAYMENT_METHODS.saturating_sub(1)].join("&");
    let most = format!("bitcoin:1andreas3batLhQa2FawWjeyjCqyBzypd?{params}");
    let result = input_parser.parse(&most).await;
    assert!(
        matches!(
            &result,
            Ok(InputType::Bip21(bip21)) if bip21.payment_methods.len() == MAX_PAYMENT_METHODS
        ),
        "{result:?}"
    );

    let result = input_parser.parse(&format!("{most}&{bc}")).await;
    assert!(
        matches!(
            result,
            Err(ParseError::Bip21Error(Bip21Error::TooManyPaymentMethods))
        ),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_bip353_record_length_limit() {
    let record = "bitcoin:1andreas3batLhQa2FawWjeyjCqyBzypd?foo=";
    let longest = format!(
        "{record}{}",
        "a".repeat(MAX_INPUT_LENGTH.saturating_sub(record.len()))
    );
    let mock_dns_resolver = MockDnsResolver::new();
    mock_dns_resolver.add_response(vec![longest.clone()]);
    mock_dns_resolver.add_response(vec![format!("{longest}a")]);
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse("user@example.com").await;
    assert!(matches!(result, Ok(InputType::Bip21(_))), "{result:?}");

    let result = input_parser.parse("user@example.com").await;
    assert!(
        matches!(result, Err(ParseError::InvalidInput)),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_bip353_with_invalid_dns_record() {
    let mock_dns_resolver = MockDnsResolver::new();
    // Simulate a TXT record that's not a valid BIP21 URI
    mock_dns_resolver.add_response(vec![String::from("not-a-valid-bip21-uri")]);

    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let bip353_address = "test@example.com";
    let result = input_parser.parse(bip353_address).await;

    // Should fail to parse the BIP353 record and fall back to checking if it's a lightning address
    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_bip353_with_multibyte_dns_record() {
    let mock_dns_resolver = MockDnsResolver::new();
    mock_dns_resolver.add_response(vec![String::from(MULTIBYTE_INPUT)]);

    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse("test@example.com").await;

    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_bip353_address() {
    let silent_payment_address = "sp1qqweplq6ylpfrzuq6hfznzmv28djsraupudz0s0dclyt8erh70pgwxqkz2ydatksrdzf770umsntsmcjp4kcz7jqu03jeszh0gdmpjzmrf5u4zh0c";
    let mock_dns_resolver = MockDnsResolver::new();
    mock_dns_resolver.add_response(vec![format!("bitcoin:?sp={silent_payment_address}&lno=lno1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese")]);
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse("user@bitcoin-domain.com").await;
    let Ok(InputType::Bip21(Bip21Details {
        payment_methods, ..
    })) = result
    else {
        panic!("expected a BIP21 URI, got {result:?}");
    };
    assert!(matches!(
        &payment_methods[..],
        [
            InputType::SilentPaymentAddress(BitcoinAddressDetails { address, source, .. }),
            InputType::Bolt12Offer(_),
        ] if address == silent_payment_address
            && source.bip_353_address.as_deref() == Some("user@bitcoin-domain.com")
    ));
}

#[async_test_all]
async fn test_bip353_spark_address() {
    let mock_dns_resolver = MockDnsResolver::new();
    mock_dns_resolver.add_response(vec![String::from(
        "bitcoin:?spark=sparkrt1pgssyuuuhnrrdjswal5c3s3rafw9w3y5dd4cjy3duxlf7hjzkp0rqx6dc0nltx",
    )]);
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // Test with a BIP-353 address
    let bip353_address = "user@bitcoin-domain.com";

    // This should be handled by parse_bip_353
    let result = input_parser.parse(bip353_address).await.unwrap();
    let InputType::Bip21(bip21_details) = result else {
        panic!("Expected Bip21 result");
    };
    let spark_payment_method = bip21_details
        .payment_methods
        .into_iter()
        .find(|pm| matches!(pm, InputType::SparkAddress(_)));
    assert!(
        spark_payment_method.is_some(),
        "Expected SparkAddress payment method"
    );
}

#[async_test_all]
async fn test_bip353_address_too_long() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // Local part longer than 63 chars
    let too_long_local = "a".repeat(64) + "@example.com";
    let result = input_parser.parse(&too_long_local).await;

    // Should not be recognized as a BIP353 address
    assert!(!matches!(result, Ok(InputType::Bip21(_))));

    // Domain part longer than 63 chars
    let too_long_domain = format!("user@{}.com", "a".repeat(60));
    let result = input_parser.parse(&too_long_domain).await;

    // Should not be recognized as a BIP353 address
    assert!(!matches!(result, Ok(InputType::Bip21(_))));
}

#[async_test_all]
async fn test_bip21_with_at_sign_skips_bip_353() {
    let dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(dns_resolver.clone(), mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    for bip21 in [
        format!("bitcoin:{addr}?label=alice@example.com"),
        format!("BITCOIN:{addr}?LABEL=alice@example.com"),
    ] {
        let result = input_parser.parse(&bip21).await;
        assert!(
            matches!(
                &result,
                Ok(InputType::Bip21(Bip21Details { label, payment_methods, .. }))
                if label.as_deref() == Some("alice@example.com") && payment_methods.len() == 1
            ),
            "{bip21}: {result:?}"
        );
    }

    let names = dns_resolver.queried_names();
    assert!(names.is_empty(), "{names:?}");
}

#[async_test_all]
async fn test_invalid_bip353_address_skips_lookup() {
    let dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(dns_resolver.clone(), mock_rest_client, None);

    for input in [
        "lightning:user@example.com",
        "https://user:pass@example.com/",
        "üser@example.com",
    ] {
        let result = input_parser.parse(input).await;
        assert!(
            matches!(result, Err(ParseError::InvalidInput)),
            "{input}: {result:?}"
        );
    }

    let names = dns_resolver.queried_names();
    assert!(names.is_empty(), "{names:?}");
}

#[async_test_all]
async fn test_bip353_address_lookup_name() {
    for (input, dns_name) in [
        ("user@example.com", "user.user._bitcoin-payment.example.com"),
        (
            "₿a.x_domain_cname_wild@dnssec_proof_tests.bitcoin.ninja",
            "a.x_domain_cname_wild.user._bitcoin-payment.dnssec_proof_tests.bitcoin.ninja",
        ),
    ] {
        let dns_resolver = MockDnsResolver::new();
        let mock_rest_client = MockRestClient::new();
        let input_parser = InputParser::new(dns_resolver.clone(), mock_rest_client, None);

        let result = input_parser.parse(input).await;
        assert!(
            matches!(result, Err(ParseError::InvalidInput)),
            "{input}: {result:?}"
        );
        assert_eq!(dns_resolver.queried_names(), [dns_name]);
    }
}

/// Integration test for BIP353 address resolution using real DNS.   
#[async_test_all]
#[ignore = "resolves a live DNS name: run with --ignored"]
async fn test_bip353_real_dns() {
    use crate::dns::Resolver;
    use platform_utils::DefaultHttpClient;

    let dns_resolver = Resolver::new();
    let rest_client = DefaultHttpClient::new(None).expect("http client");
    let input_parser = InputParser::new(dns_resolver, rest_client, None);

    // Test BIP353 address with ₿ prefix
    let bip353_address = "₿rosecow@breez.fun";

    let result = input_parser
        .parse(bip353_address)
        .await
        .expect("Failed to parse BIP353 address");

    let InputType::Bip21(bip21_details) = result else {
        panic!("Expected Bip21 result, got: {result:?}");
    };

    // Verify the expected BOLT12 offer is present
    let expected_lno = "lno1pqpsrp4qpgf9qcteyp6x7gzdd9ehg7fqgfex2et6zzfq9ktw4h4r67qpq3zf4jjujdrpeenuz4jw9cwhxgjl5e7a8wvh5cqcq2wgtqentcyrar59dpp5jee59ehvvj0tfpyl4w2qzjzqjkus2j805qgrp4wqtw4s3sqd95c9y2peznmaa837wcdv37pny8z0ed2qhcx6wgesqtz6u90fy4c9gkgp7a0cwxjlylpsekr7qmvupwtzvu2h0gqcqa9cas7h7heedhkxwhtn7nr3c93pqgj5vfxndnyw9gcr50zwtc3z4wz3e0xx6x6vklkjcksqg3ft6eq9k";

    let bolt12_offer_details = bip21_details
        .payment_methods
        .iter()
        .find_map(|pm| match pm {
            InputType::Bolt12Offer(offer_details) => Some(offer_details),
            _ => None,
        })
        .expect("Expected BOLT12 offer in payment methods");

    // Verify the offer string matches
    assert_eq!(bolt12_offer_details.offer.offer, expected_lno);

    // Verify the source contains the BIP353 address
    assert_eq!(
        bolt12_offer_details.offer.source.bip_353_address,
        Some(bip353_address.to_string())
    );
}

#[async_test_all]
async fn test_xrp_and_zcash_addresses() {
    let input_parser = InputParser::new(MockDnsResolver::new(), MockRestClient::new(), None);
    for (address, family) in [
        (
            "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh",
            crate::input::CrossChainAddressFamily::Xrp,
        ),
        (
            "t1KRqwQhktLV4BjbNLiuH6pb3AMoszZKcQB",
            crate::input::CrossChainAddressFamily::Zcash,
        ),
    ] {
        let result = input_parser.parse(address).await;
        assert!(
            matches!(
                &result,
                Ok(crate::input::InputType::CrossChainAddress(details))
                    if details.address_family == family && details.address == address
            ),
            "{address}: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_unpayable_cross_chain_uri_names_the_reason() {
    use crate::input::CrossChainUriError;

    let input_parser = InputParser::new(MockDnsResolver::new(), MockRestClient::new(), None);
    let address = "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM";

    let result = input_parser
        .parse(&format!("solana:{address}?amount=1&reference={address}"))
        .await;
    assert!(
        matches!(
            &result,
            Err(ParseError::CrossChainUriError(CrossChainUriError::UnsupportedParameter(p)))
                if p == "reference"
        ),
        "{result:?}"
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "Cross-chain URI error: parameter 'reference' can't be carried by a cross-chain payment"
    );

    let result = input_parser
        .parse("tron:TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t?amount=1.2.3")
        .await;
    assert!(
        matches!(
            &result,
            Err(ParseError::CrossChainUriError(CrossChainUriError::InvalidAmount(v)))
                if v == "1.2.3"
        ),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_unrecognized_cross_chain_uri_reaches_external_parsers() {
    let mock_rest_client = MockRestClient::new();
    let bitcoin_address = "1andreas3batLhQa2FawWjeyjCqyBzypd".to_string();
    mock_external_parser(&mock_rest_client, bitcoin_address.clone(), 200);
    let parsers = vec![ExternalInputParser {
        provider_id: "solana-pay".to_string(),
        input_regex: "^solana:https://".to_string(),
        parser_url: "http://127.0.0.1:8080/<input>".to_string(),
    }];

    // A Solana Pay transaction request whose link isn't URL-encoded.
    let input_type = InputParser::new(MockDnsResolver::new(), mock_rest_client, Some(parsers))
        .parse("solana:https://shop.example/pay?reference=abc&amount=abc")
        .await
        .expect("Failed to parse input");
    assert!(
        matches!(&input_type, InputType::BitcoinAddress(details) if details.address == bitcoin_address),
        "{input_type:?}"
    );
}

#[async_test_all]
async fn test_bitcoin_address() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    for address in [
        "1andreas3batLhQa2FawWjeyjCqyBzypd",
        "12c6DSiU4Rq3P4ZxziKxzrL5LmMBrzjrJX",
        "bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj",
        "3CJ7cNxChpcUykQztFSqKFrMVQDN4zTTsp",
    ] {
        let result = input_parser.parse(address).await;
        println!("Debug - bitcoin address result for '{address}': {result:?}");
        assert!(matches!(
            result,
            Ok(crate::input::InputType::BitcoinAddress(_))
        ));
    }
}

#[async_test_all]
async fn test_bitcoin_address_bip21() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    // Addresses from https://github.com/Kixunil/bip21/blob/master/src/lib.rs

    // Invalid address with the `bitcoin:` prefix
    let result = input_parser.parse("bitcoin:testinvalidaddress").await;
    println!("Debug - invalid bip21 address result: {result:?}");
    assert!(matches!(
        result,
        Err(ParseError::Bip21Error(Bip21Error::InvalidAddress))
    ));

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

    // Valid address with the `bitcoin:` prefix
    let bip21_addr = format!("bitcoin:{addr}");
    let result = input_parser.parse(&bip21_addr).await;
    println!("Debug - valid bip21 address result for '{bip21_addr}': {result:?}");
    assert!(matches!(
        result,
        Ok(InputType::Bip21(Bip21Details { amount_sat: _, asset_id: _, uri: _, extras: _, label: _, message: _, payment_methods }))
        if payment_methods.len() == 1 && matches!(&payment_methods[0], InputType::BitcoinAddress(BitcoinAddressDetails { address, network: _, source: _ }) if address == addr)
    ));

    // Address with amount
    let bip21_addr_amount = format!("bitcoin:{addr}?amount=0.00002000");
    let result = input_parser.parse(&bip21_addr_amount).await;
    println!("Debug - bip21 with amount result for '{bip21_addr_amount}': {result:?}");
    assert!(matches!(
        result,
        Ok(InputType::Bip21(Bip21Details { amount_sat, asset_id: _, uri: _, extras: _, label: _, message: _, payment_methods }))
        if payment_methods.len() == 1
            && amount_sat == Some(2000)
            && matches!(&payment_methods[0], InputType::BitcoinAddress(BitcoinAddressDetails { address, network: _, source: _ }) if address == addr)
    ));

    // Address with amount and label
    let lbl = "test-label";
    let bip21_addr_amount_label = format!("bitcoin:{addr}?amount=0.00002000&label={lbl}");
    let result = input_parser.parse(&bip21_addr_amount_label).await;
    println!(
        "Debug - bip21 with amount and label result for '{bip21_addr_amount_label}': {result:?}"
    );
    assert!(matches!(
        result,
        Ok(InputType::Bip21(Bip21Details { amount_sat, asset_id: _, uri: _, extras: _, label, message: _, payment_methods }))
        if payment_methods.len() == 1
            && amount_sat == Some(2000)
            && label.as_deref() == Some(lbl)
            && matches!(&payment_methods[0], InputType::BitcoinAddress(BitcoinAddressDetails { address, network: _, source: _ }) if address == addr)
    ));

    // Address with amount, label and message
    let msg = "test-message";
    let bip21_addr_amount_label_msg =
        format!("bitcoin:{addr}?amount=0.00002000&label={lbl}&message={msg}");
    let result = input_parser.parse(&bip21_addr_amount_label_msg).await;
    println!(
        "Debug - bip21 with amount, label and message result for '{bip21_addr_amount_label_msg}': {result:?}"
    );
    assert!(matches!(
        result,
        Ok(InputType::Bip21(Bip21Details { amount_sat, asset_id: _, uri: _, extras: _, label, message, payment_methods }))
        if payment_methods.len() == 1
            && amount_sat == Some(2000)
            && label.as_deref() == Some(lbl)
            && message.as_deref() == Some(msg)
            && matches!(&payment_methods[0], InputType::BitcoinAddress(BitcoinAddressDetails { address, network: _, source: _ }) if address == addr)
    ));
}

#[async_test_all]
async fn test_bitcoin_address_bip21_rounding() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    for (amt, amount_btc) in get_bip21_rounding_test_vectors() {
        let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";

        let result = input_parser
            .parse(&format!("bitcoin:{addr}?amount={amount_btc}"))
            .await;
        println!("Debug - bip21 rounding result for amount {amount_btc}: {result:?}");

        assert!(matches!(
            result,
            Ok(InputType::Bip21(Bip21Details { amount_sat, asset_id: _, uri: _, extras: _, label: _, message: _, payment_methods }))
            if payment_methods.len() == 1
                && amount_sat == Some(amt)
                && matches!(&payment_methods[0], InputType::BitcoinAddress(BitcoinAddressDetails { address, network: _, source: _ }) if address == addr)
        ));
    }
}
#[async_test_all]
async fn test_bolt11() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let bolt11 = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";

    // Invoice without prefix
    let result = input_parser.parse(bolt11).await;
    println!("Debug - bolt11 without prefix result: {result:?}");
    assert!(matches!(result, Ok(InputType::Bolt11Invoice(_))));

    // Invoice with prefix
    let invoice_with_prefix = format!("lightning:{bolt11}");
    let result = input_parser.parse(&invoice_with_prefix).await;
    println!("Debug - bolt11 with prefix result: {result:?}");
    assert!(matches!(result, Ok(InputType::Bolt11Invoice(_))));
}

#[async_test_all]
async fn test_bolt11_capitalized() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let bolt11 = "LNBC110N1P38Q3GTPP5YPZ09JRD8P993SNJWNM68CPH4FTWP22LE34XD4R8FTSPWSHXHMNSDQQXQYJW5QCQPXSP5HTLG8YDPYWVSA7H3U4HDN77EHS4Z4E844EM0APJYVMQFKZQHHD2Q9QGSQQQYSSQSZPXZXT9UUQZYMR7ZXCDCCJ5G69S8Q7ZZJS7SGXN9EJHNVDH6GQJCY22MSS2YEXUNAGM5R2GQCZH8K24CWRQML3NJSKM548ARUHPWSSQ9NVRVZ";

    // Invoice without prefix
    let result = input_parser.parse(bolt11).await;
    println!("Debug - capitalized bolt11 without prefix result: {result:?}");
    assert!(matches!(result, Ok(InputType::Bolt11Invoice(_))));

    // Invoice with prefix
    let invoice_with_prefix = format!("LIGHTNING:{bolt11}");
    let result = input_parser.parse(&invoice_with_prefix).await;
    println!("Debug - capitalized bolt11 with prefix result: {result:?}");
    assert!(matches!(result, Ok(InputType::Bolt11Invoice(_))));
}

#[async_test_all]
async fn test_bolt11_with_fallback_bitcoin_address() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    let bolt11 = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";

    // Address and invoice
    // BOLT11 is the first URI arg (preceded by '?')
    // In the new format, this should be handled by the parse_bip_21 method and return a PaymentRequest
    // that includes the bolt11 data in the payment_methods
    let result = input_parser
        .parse(&format!("bitcoin:{addr}?lightning={bolt11}"))
        .await;
    println!("Debug - bolt11 with fallback bitcoin address (case 1): {result:?}");
    assert!(matches!(result, Ok(InputType::Bip21(_))));

    // Address with amount and invoice
    // BOLT11 is not the first URI arg (preceded by '&')
    let result = input_parser
        .parse(&format!(
            "bitcoin:{addr}?amount=0.00002000&lightning={bolt11}"
        ))
        .await;
    println!("Debug - bolt11 with fallback bitcoin address (case 2): {result:?}");
    assert!(matches!(result, Ok(InputType::Bip21(_))));
}

#[async_test_all]
async fn test_bolt12_invoice() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // Note: This is a placeholder - you'd need a real Bolt12 invoice string
    let bolt12_invoice = "lni1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese";

    // Currently this should return an error as parse_bolt12_invoice returns None
    let result = input_parser.parse(bolt12_invoice).await;
    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_bolt12_offer() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // A valid Bolt12 offer string
    let bolt12_offer = "lno1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese";

    let result = input_parser.parse(bolt12_offer).await;
    println!("Debug - bolt12 offer result: {result:?}");

    assert!(matches!(result, Ok(InputType::Bolt12Offer(_))));

    // Test with lightning: prefix
    let prefixed_bolt12 = format!("lightning:{bolt12_offer}");
    let result = input_parser.parse(&prefixed_bolt12).await;
    println!("Debug - bolt12 offer with lightning prefix result: {result:?}");

    assert!(matches!(result, Ok(InputType::Bolt12Offer(_))));
}

#[async_test_all]
async fn test_bolt12_offer_in_bip21() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let addr = "1andreas3batLhQa2FawWjeyjCqyBzypd";
    let bolt12_offer = "lno1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese";

    // Address with Bolt12 offer parameter
    let bip21_with_bolt12 = format!("bitcoin:{addr}?lno={bolt12_offer}");
    let result = input_parser.parse(&bip21_with_bolt12).await;
    println!("Debug - bip21 with bolt12 offer result: {result:?}");

    assert!(matches!(
        result,
        Ok(InputType::Bip21(bip21))
        if bip21.payment_methods.iter().any(|pm| matches!(pm, InputType::Bolt12Offer(_)))
    ));

    // Address with amount and Bolt12 offer parameter
    let bip21_with_amount_bolt12 = format!("bitcoin:{addr}?amount=0.00002000&lno={bolt12_offer}");
    let result = input_parser.parse(&bip21_with_amount_bolt12).await;
    println!("Debug - bip21 with amount and bolt12 offer result: {result:?}");

    assert!(matches!(
        result,
        Ok(InputType::Bip21(bip21))
        if bip21.payment_methods.iter().any(|pm| matches!(pm, InputType::Bolt12Offer(_)))
        && bip21.amount_sat == Some(2000)
    ));
}

#[async_test_all]
async fn test_empty_input() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse("").await;
    assert!(matches!(result, Err(ParseError::EmptyInput)));

    // Test with only whitespace
    let result = input_parser.parse("   ").await;
    assert!(matches!(result, Err(ParseError::EmptyInput)));
}

#[async_test_all]
async fn test_generic_invalid_input() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse("invalid_input").await;
    println!("Debug - invalid input result: {result:?}");

    assert!(matches!(
        result,
        Err(crate::input::ParseError::InvalidInput)
    ));
}

#[async_test_all]
async fn test_multibyte_invalid_input() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser.parse(MULTIBYTE_INPUT).await;

    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_lightning_address() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let ln_address = "user@domain.net";

    // This should trigger parse_lightning_address method
    let result = input_parser.parse(ln_address).await;
    println!("Debug - lightning address result: {result:?}");

    // Since this depends on the actual implementation of lightning address resolution,
    // we'll just check that it doesn't error out
    assert!(result.is_ok());
}

#[async_test_all]
async fn test_lightning_address_with_prefix() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let ln_address = "₿user@domain.net";

    // This should also be handled by parse_lightning_address after stripping the prefix
    let result = input_parser.parse(ln_address).await;
    println!("Debug - lightning address with prefix result: {result:?}");

    // Verify that it handles the bitcoin symbol prefix correctly
    assert!(result.is_ok());
}

#[rstest]
#[case::empty_user("@example.com")]
#[case::dot_user(".@example.com")]
#[case::dot_dot_user("..@example.com")]
#[case::only_dots_user("...@example.com")]
#[case::path("user@example.com/path")]
#[case::query("user@example.com?x=1")]
#[case::fragment("user@example.com#frag")]
#[case::double_at("user@@example.com")]
#[case::user_name_in_domain("user@a:b@example.com")]
#[case::second_host("alice@trusted.com@attacker.com")]
#[case::backslash("user@example.com\\path")]
#[case::tab("user@exa\tmple.com")]
#[case::trailing_space("user@example.com ")]
#[case::space_in_user("user @example.com")]
#[case::port_too_large("user@example.com:99999")]
#[case::signed_port("user@example.com:+80")]
#[case::empty_host("user@")]
#[case::empty_host_with_port("user@:8080")]
#[test_attr(macros::test_all)]
fn test_lightning_address_format_rejects(#[case] input: &str) {
    assert!(!validate_lightning_address_format(input));
}

#[rstest]
#[case::plain("user@example.com")]
#[case::upper_case("User@Example.COM")]
#[case::tag("user+tag@example.com")]
#[case::non_ascii_user("üser@example.com")]
#[case::punctuation("user.name_1-2@example.com")]
#[case::port("user@example.com:8080")]
#[case::localhost_port("user@localhost:8080")]
#[case::loopback_port("user@127.0.0.1:8080")]
#[case::onion("user@abc.onion")]
#[case::non_ascii_domain("user@bücher.de")]
#[case::ipv4("user@1.2.3.4")]
#[case::ipv6("user@[::1]")]
#[case::ipv6_port("user@[::1]:8080")]
#[test_attr(macros::test_all)]
fn test_lightning_address_format_accepts(#[case] input: &str) {
    assert!(validate_lightning_address_format(input));
}

#[async_test_all]
async fn test_lightning_address_format_tag_lookup() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let result = input_parser.parse("user+tag@domain.net").await;

    let Ok(InputType::LightningAddress(details)) = result else {
        panic!("expected a lightning address, got {result:?}");
    };
    assert_eq!(details.address, "user+tag@domain.net");
    assert_eq!(
        details.pay_request.address.as_deref(),
        Some("user+tag@domain.net")
    );
}

#[async_test_all]
async fn test_cash_app_cashtag() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let result = input_parser.parse("$Alice").await;

    let Ok(InputType::LightningAddress(details)) = result else {
        panic!("Expected a Lightning address, got {result:?}");
    };
    assert_eq!(details.address, "alice@cash.app");
}

#[async_test_all]
async fn test_cash_app_cashtag_unknown_account() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(
        &mock_rest_client,
        Some("Error generating LUD06".to_string()),
    );

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let result = input_parser.parse("$alice").await;
    assert!(
        matches!(result, Err(ParseError::InvalidInput)),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_cash_app_cashtag_with_domain_skips_bip_353() {
    // A BIP-353 lookup would find this record and parse as BIP-21 instead.
    let mock_dns_resolver = MockDnsResolver::new();
    mock_dns_resolver.add_response(vec![String::from(
        "bitcoin:bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq",
    )]);
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let result = input_parser.parse("$alice@cash.app").await;

    let Ok(InputType::LightningAddress(details)) = result else {
        panic!("Expected a Lightning address, got {result:?}");
    };
    assert_eq!(details.address, "alice@cash.app");
}

#[async_test_all]
async fn test_bare_username_is_not_a_cashtag() {
    let input_parser = InputParser::new(MockDnsResolver::new(), MockRestClient::new(), None);
    let result = input_parser.parse("alice").await;
    assert!(
        matches!(result, Err(ParseError::InvalidInput)),
        "{result:?}"
    );
}

#[async_test_all]
async fn test_lnurl() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let lnurl_pay_encoded = "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4excttsv9un7um9wdekjmmw84jxywf5x43rvv35xgmr2enrxanr2cfcvsmnwe3jxcukvde48qukgdec89snwde3vfjxvepjxpjnjvtpxd3kvdnxx5crxwpjvyunsephsz36jf";

    // Should be handled by parse_lnurl method
    let result = input_parser.parse(lnurl_pay_encoded).await;
    println!("Debug - lnurl result: {result:?}");

    // Verify LNURL parsing works
    assert!(result.is_ok());

    // Test with lightning: prefix
    let prefixed_lnurl = format!("lightning:{lnurl_pay_encoded}");
    let result = input_parser.parse(&prefixed_lnurl).await;
    println!("Debug - lnurl with lightning prefix result: {result:?}");
    assert!(result.is_ok());
}

#[async_test_all]
async fn test_lnurl_auth() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let lnurl_auth_encoded = "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4excttvdankjm3lw3skw0tvdankjm3xdvcn6vtp8q6n2dfsx5mrjwtrxdjnqvtzv56rzcnyv3jrxv3sxqmkyenrvv6kve3exv6nqdtyv43nqcmzvdsnvdrzx33rsenxx5unqc3cxgeqgntfgu";

    // Should be handled by parse_lnurl method, recognizing it as an auth request
    let result = input_parser.parse(lnurl_auth_encoded).await;
    println!("Debug - lnurl auth result: {result:?}");

    // Verify LNURL-auth parsing works
    assert!(result.is_ok());
}

#[async_test_all]
async fn test_lnurl_prefixed_schemes() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    mock_lnurl_withdraw_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // Test with lnurlp:// prefix
    let lnurlp_scheme = "lnurlp://domain.com/lnurl-pay?session=test";
    let result = input_parser.parse(lnurlp_scheme).await;
    println!("Debug - lnurlp scheme result: {result:?}");
    assert!(result.is_ok());

    // Test with lnurlw:// prefix
    let lnurlw_scheme = "lnurlw://domain.com/lnurl-withdraw?session=test";
    let result = input_parser.parse(lnurlw_scheme).await;
    println!("Debug - lnurlw scheme result: {result:?}");
    assert!(result.is_ok());

    // Test with keyauth:// prefix
    let keyauth_scheme = "keyauth://domain.com/lnurl-login?tag=login&k1=37b4c919f871c090830cc47b92a544a30097f03430bc39670b8ec0da89f01a81";
    let result = input_parser.parse(keyauth_scheme).await;
    println!("Debug - keyauth scheme result: {result:?}");
    assert!(result.is_ok());
}

#[async_test_all]
async fn test_lnurl_withdraw() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_withdraw_endpoint(&mock_rest_client, None);

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    let lnurl_withdraw_encoded = "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4exctthd96xserjv9mn7um9wdekjmmw843xxwpexdnxzen9vgunsvfexq6rvdecx93rgdmyxcuxverrvcursenpxvukzv3c8qunsdecx33nzwpnvg6ryc3hv93nzvecxgcxgwp3h33lxk";

    // Should be handled by parse_lnurl method, recognizing it as a withdraw request
    let result = input_parser.parse(lnurl_withdraw_encoded).await;
    println!("Debug - lnurl withdraw result: {result:?}");

    // Verify LNURL-withdraw parsing works
    assert!(result.is_ok());
}

#[async_test_all]
async fn test_invalid_bitcoin_address() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    // Modify valid address to make it invalid
    let invalid_addr = "1andreas3batLhQa2FawWjeyjCqyBzyp";
    let result = input_parser.parse(invalid_addr).await;
    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_trim_input() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);
    for address in [
        r"1andreas3batLhQa2FawWjeyjCqyBzypd",
        r"1andreas3batLhQa2FawWjeyjCqyBzypd ",
        r"1andreas3batLhQa2FawWjeyjCqyBzypd
            ",
        r"
            1andreas3batLhQa2FawWjeyjCqyBzypd
            ",
        r" 1andreas3batLhQa2FawWjeyjCqyBzypd
            ",
    ] {
        let result = input_parser.parse(address).await;
        println!("Debug - trim input result for '{address}': {result:?}");
        assert!(matches!(
            result,
            Ok(crate::input::InputType::BitcoinAddress(_))
        ));
    }
}

fn mock_external_parser(
    mock_rest_client: &MockRestClient,
    response_body: String,
    status_code: u16,
) {
    mock_rest_client.add_response(MockResponse::new(status_code, response_body));
}

#[async_test_all]
async fn test_external_parsing_lnurlp_first_response() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input = "123provider.domain32/1";
    let response = json!(
    {
        "callback": "callback_url",
        "minSendable": 57000,
        "maxSendable": 57000,
        "metadata": "[[\"text/plain\", \"External payment\"]]",
        "tag": "payRequest"
    })
    .to_string();
    mock_external_parser(&mock_rest_client, response, 200);

    let parsers = vec![ExternalInputParser {
        provider_id: "id".to_string(),
        input_regex: "(.*)(provider.domain)(.*)".to_string(),
        parser_url: "http://127.0.0.1:8080/<input>".to_string(),
    }];

    let input_type = InputParser::new(mock_dns_resolver, mock_rest_client, Some(parsers))
        .parse(input)
        .await
        .expect("Failed to parse input");
    if let InputType::LnurlPay(data) = input_type {
        assert_eq!(data.callback, "callback_url");
        assert_eq!(data.max_sendable, 57000);
        assert_eq!(data.min_sendable, 57000);
        assert_eq!(data.comment_allowed, 0);

        assert_eq!(
            data.metadata_str,
            "[[\"text/plain\", \"External payment\"]]"
        );
    } else {
        panic!("Expected LnUrlPay, got {input_type:?}");
    }
}

#[async_test_all]
async fn test_external_parsing_lightning_address_with_newline() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_external_parser(&mock_rest_client, "user@domain.net\n".to_string(), 200);
    mock_lnurl_pay_endpoint(&mock_rest_client, None);

    let parsers = vec![ExternalInputParser {
        provider_id: "id".to_string(),
        input_regex: "(.*)(provider.domain)(.*)".to_string(),
        parser_url: "http://127.0.0.1:8080/<input>".to_string(),
    }];

    let result = InputParser::new(mock_dns_resolver, mock_rest_client, Some(parsers))
        .parse("123provider.domain32/1")
        .await;

    let Ok(InputType::LightningAddress(details)) = result else {
        panic!("expected a lightning address, got {result:?}");
    };
    assert_eq!(details.address, "user@domain.net");
}

#[async_test_all]
async fn test_external_parsing_bitcoin_address_and_bolt11() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    // Bitcoin parsing endpoint
    let bitcoin_input = "123bitcoin.address.provider32/1";
    let bitcoin_address = "1andreas3batLhQa2FawWjeyjCqyBzypd".to_string();
    mock_external_parser(&mock_rest_client, bitcoin_address.clone(), 200);

    // Bolt11 parsing endpoint
    let bolt11_input = "123bolt11.provider32/1";
    let bolt11 = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz".to_string();
    mock_external_parser(&mock_rest_client, bolt11.clone(), 200);

    // Set parsers
    let parsers = vec![
        ExternalInputParser {
            provider_id: "bitcoin".to_string(),
            input_regex: "(.*)(bitcoin.address.provider)(.*)".to_string(),
            parser_url: "http://127.0.0.1:8080/<input>".to_string(),
        },
        ExternalInputParser {
            provider_id: "bolt11".to_string(),
            input_regex: "(.*)(bolt11.provider)(.*)".to_string(),
            parser_url: "http://127.0.0.1:8080/<input>".to_string(),
        },
    ];

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, Some(parsers));

    // Parse and check results
    let input_type = input_parser
        .parse(bitcoin_input)
        .await
        .expect("Failed to parse input");
    if let InputType::BitcoinAddress(details) = input_type {
        assert_eq!(details.address, bitcoin_address);
    } else {
        panic!("Expected BitcoinAddress, got {input_type:?}");
    }

    let input_type = input_parser
        .parse(bolt11_input)
        .await
        .expect("Failed to parse input");
    if let InputType::Bolt11Invoice(details) = input_type {
        assert_eq!(details.invoice.bolt11, bolt11);
    } else {
        panic!("Expected Bolt11Invoice, got {input_type:?}");
    }
}

#[async_test_all]
async fn test_external_parsing_error() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input = "123provider.domain.error32/1";
    let response = "Unrecognized input".to_string();
    mock_external_parser(&mock_rest_client, response, 400);

    let parsers = vec![ExternalInputParser {
        provider_id: "id".to_string(),
        input_regex: "(.*)(provider.domain)(.*)".to_string(),
        parser_url: "http://127.0.0.1:8080/<input>".to_string(),
    }];

    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, Some(parsers));
    let result = input_parser.parse(input).await;

    assert!(matches!(result, Err(ParseError::InvalidInput)));
}

#[async_test_all]
async fn test_lnurlp_onion_with_explicit_port_uses_http_scheme() {
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser
        .parse("lnurlp://example.onion:8080/lnurl-pay")
        .await;

    assert!(
        result.is_ok(),
        "lnurlp:// with .onion domain and explicit port should succeed, got: {result:?}"
    );
}

#[async_test_all]
async fn test_lnurl_http_url_lightning_querystring() {
    // LUD-01: an LNURL embedded as a `lightning=` query parameter on a plain
    // http(s) URL should be extracted and resolved as an LNURL.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let lnurl = "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4excttsv9un7um9wdekjmmw84jxywf5x43rvv35xgmr2enrxanr2cfcvsmnwe3jxcukvde48qukgdec89snwde3vfjxvepjxpjnjvtpxd3kvdnxx5crxwpjvyunsephsz36jf";
    let wrapper = format!("https://service.example/giftcard/redeem?id=123&lightning={lnurl}");

    let result = input_parser.parse(&wrapper).await;
    assert!(
        matches!(result, Ok(InputType::LnurlPay(_))),
        "expected LnurlPay from LUD-01 lightning= fallback, got: {result:?}"
    );
}

#[async_test_all]
async fn test_lnurl_http_url_lightning_querystring_uppercase() {
    // bech32 LNURL values are case-insensitive; many wallets emit them uppercase
    // (the LUD-01 reference and most QR-rendering libs both do).
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let lnurl_upper = "LNURL1DP68GURN8GHJ7MR0VDSKC6R0WD6Z7MRWW4EXCTTSV9UN7UM9WDEKJMMW84JXYWF5X43RVV35XGMR2ENRXANR2CFCVSMNWE3JXCUKVDE48QUKGDEC89SNWDE3VFJXVEPJXPJNJVTPXD3KVDNXX5CRXWPJVYUNSEPHSZ36JF";
    let wrapper = format!("https://service.example:3025/?lightning={lnurl_upper}");

    let result = input_parser.parse(&wrapper).await;
    assert!(
        matches!(result, Ok(InputType::LnurlPay(_))),
        "expected LnurlPay from uppercase LUD-01 lightning= fallback, got: {result:?}"
    );
}

#[async_test_all]
async fn test_http_url_without_lightning_querystring_does_not_match() {
    // A plain https URL with no `lightning=` parameter must not be treated as
    // an LNURL endpoint. parse_lnurl should bail out before issuing a request,
    // so the parser surfaces InvalidInput rather than the no-response panic
    // that an actual HTTP call against the mock client would trigger.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser
        .parse("https://service.example/giftcard/redeem?id=123")
        .await;

    assert!(
        matches!(result, Err(ParseError::InvalidInput)),
        "expected InvalidInput, got: {result:?}"
    );
}

#[async_test_all]
async fn test_http_url_with_garbage_lightning_querystring_does_not_match() {
    // `lightning=` values that are not a bech32 LNURL must not resolve. None
    // of these should reach the network — if any did, MockRestClient would
    // panic on the missing response queue.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let bolt11 = "lnbc110n1p38q3gtpp5ypz09jrd8p993snjwnm68cph4ftwp22le34xd4r8ftspwshxhmnsdqqxqyjw5qcqpxsp5htlg8ydpywvsa7h3u4hdn77ehs4z4e844em0apjyvmqfkzqhhd2q9qgsqqqyssqszpxzxt9uuqzymr7zxcdccj5g69s8q7zzjs7sgxn9ejhnvdh6gqjcy22mss2yexunagm5r2gqczh8k24cwrqml3njskm548aruhpwssq9nvrvz";
    let bitcoin_bech32 = "bc1qxhmdufsvnuaaaer4ynz88fspdsxq2h9e9cetdj";

    let cases = [
        // Non-bech32 random string
        "https://service.example/?lightning=not-an-lnurl".to_string(),
        // bech32 with a non-`lnurl` HRP (BOLT11 invoice)
        format!("https://service.example/?lightning={bolt11}"),
        // bech32 with a non-`lnurl` HRP (bitcoin segwit address)
        format!("https://service.example/?lightning={bitcoin_bech32}"),
        // `lnurl1` prefix but invalid bech32 payload
        "https://service.example/?lightning=lnurl1invalidpayload".to_string(),
        // Empty `lightning=` value
        "https://service.example/?id=123&lightning=".to_string(),
    ];

    for input in cases {
        let result = input_parser.parse(&input).await;
        assert!(
            matches!(result, Err(ParseError::InvalidInput)),
            "expected InvalidInput for {input:?}, got: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_lightning_querystring_outside_url_does_not_match() {
    // Inputs that contain `lightning=` but are not themselves http(s) URLs must
    // not trigger the LUD-01 fallback — the spec only applies to URIs that
    // wrap the LNURL.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let lnurl = "lnurl1dp68gurn8ghj7mr0vdskc6r0wd6z7mrww4excttsv9un7um9wdekjmmw84jxywf5x43rvv35xgmr2enrxanr2cfcvsmnwe3jxcukvde48qukgdec89snwde3vfjxvepjxpjnjvtpxd3kvdnxx5crxwpjvyunsephsz36jf";

    let cases = [
        // Bare `lightning=` pair with no scheme/host
        format!("lightning={lnurl}"),
        // Query-string fragment only
        format!("?lightning={lnurl}"),
        // Arbitrary text containing the pair
        format!("hello world lightning={lnurl}"),
        // Non-http(s) scheme that happens to carry the pair
        format!("ftp://example.com/?lightning={lnurl}"),
    ];

    for input in cases {
        let result = input_parser.parse(&input).await;
        assert!(
            matches!(result, Err(ParseError::InvalidInput)),
            "expected InvalidInput for {input:?}, got: {result:?}"
        );
    }
}

#[async_test_all]
async fn test_lightning_prefix_with_plain_https_url_does_not_match() {
    // `lightning:` strips its prefix and recurses through parse_lnurl. A bare
    // https URL underneath should not be resolved as an LNURL endpoint.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser
        .parse("lightning:https://example.com/foo")
        .await;

    assert!(
        matches!(result, Err(ParseError::InvalidInput)),
        "expected InvalidInput, got: {result:?}"
    );
}

#[async_test_all]
async fn test_lnurl_domain_is_lowercased() {
    // An lnurlp:// URL with an uppercase domain should resolve to a LnurlPay whose
    // `domain` field is normalized to lowercase, matching url::Url's prior behavior.
    let mock_dns_resolver = MockDnsResolver::new();
    let mock_rest_client = MockRestClient::new();
    mock_lnurl_pay_endpoint(&mock_rest_client, None);
    let input_parser = InputParser::new(mock_dns_resolver, mock_rest_client, None);

    let result = input_parser
        .parse("lnurlp://UPPERCASE.EXAMPLE/lnurl-pay")
        .await;

    match result {
        Ok(InputType::LnurlPay(pay_req)) => {
            assert_eq!(
                pay_req.domain, "uppercase.example",
                "domain should be lowercased"
            );
        }
        other => panic!("Expected LnurlPay, got: {other:?}"),
    }
}

#[macros::test_all]
fn test_is_local_domain_requires_exact_match() {
    use super::is_local_domain;
    for host in ["localhost", "localhost:8080", "127.0.0.1", "127.0.0.1:8080"] {
        assert!(is_local_domain(host), "{host}");
    }
    for host in [
        "localhost.evil.com",
        "127.0.0.1.evil.com",
        "127.0.0.12",
        "mylocalhost",
        "localhost.com",
    ] {
        assert!(!is_local_domain(host), "{host}");
    }
}
