use crate::signer::{SparkSignerAdapter, create_test_signer};

use super::*;
use bitcoin::secp256k1::Secp256k1;
use macros::{async_test_all, test_all};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn create_test_public_key() -> PublicKey {
    let secp = Secp256k1::new();
    let (secret_key, _) = secp.generate_keypair(&mut bitcoin::secp256k1::rand::thread_rng());
    PublicKey::from_slice(&secret_key.public_key(&secp).serialize()).unwrap()
}

#[test_all]
fn test_address_roundtrip() {
    let public_key = create_test_public_key();
    let original_address = SparkAddress::new(public_key, Network::Mainnet, None);

    let address_string = original_address.to_address_string().unwrap();
    let parsed_address = SparkAddress::from_str(&address_string).unwrap();

    assert_eq!(
        parsed_address.identity_public_key,
        original_address.identity_public_key
    );
    assert_eq!(parsed_address.network, original_address.network);
}

#[test_all]
fn test_address_roundtrip_testnet() {
    let public_key = create_test_public_key();
    let original_address = SparkAddress::new(public_key, Network::Testnet, None);

    let address_string = original_address.to_address_string().unwrap();
    let parsed_address = SparkAddress::from_str(&address_string).unwrap();

    assert_eq!(
        parsed_address.identity_public_key,
        original_address.identity_public_key
    );
    assert_eq!(parsed_address.network, original_address.network);
}

#[test_all]
fn test_address_roundtrip_regtest() {
    let public_key = create_test_public_key();
    let original_address = SparkAddress::new(public_key, Network::Regtest, None);

    let address_string = original_address.to_address_string().unwrap();
    let parsed_address = SparkAddress::from_str(&address_string).unwrap();

    assert_eq!(
        parsed_address.identity_public_key,
        original_address.identity_public_key
    );
    assert_eq!(parsed_address.network, original_address.network);
}

#[test_all]
fn test_address_roundtrip_signet() {
    let public_key = create_test_public_key();
    let original_address = SparkAddress::new(public_key, Network::Signet, None);

    let address_string = original_address.to_address_string().unwrap();
    let parsed_address = SparkAddress::from_str(&address_string).unwrap();

    assert_eq!(
        parsed_address.identity_public_key,
        original_address.identity_public_key
    );
    assert_eq!(parsed_address.network, original_address.network);
}

#[test_all]
fn test_parse_specific_regtest_address() {
    let address_str = "sparkrt1pgssyuuuhnrrdjswal5c3s3rafw9w3y5dd4cjy3duxlf7hjzkp0rqx6dc0nltx";
    let address = SparkAddress::from_str(address_str).unwrap();

    assert_eq!(address.network, Network::Regtest);
    assert_eq!(
        address.identity_public_key,
        PublicKey::from_str("02739cbcc636ca0eefe988c223ea5c5744946b6b89122de1be9f5e42b05e301b4d")
            .unwrap()
    );
}

#[test_all]
fn test_parse_specific_legacy_regtest_address() {
    let address_str = "sprt1pgssyuuuhnrrdjswal5c3s3rafw9w3y5dd4cjy3duxlf7hjzkp0rqx6dj6mrhu";
    let address = SparkAddress::from_str(address_str).unwrap();

    assert_eq!(address.network, Network::Regtest);
    assert_eq!(
        address.identity_public_key,
        PublicKey::from_str("02739cbcc636ca0eefe988c223ea5c5744946b6b89122de1be9f5e42b05e301b4d")
            .unwrap()
    );
}

#[test_all]
fn test_parse_specific_sats_invoice() {
    let invoice_str = "sparkrt1pgss8cf4gru7ece2ryn8ym3vm3yz8leeend2589m7svq2mgv0xncfyx8zf8ssqgjzqqe5pmwfwyh9u4u6wgrepzk7j6j5prdv4kk7v3pqdur4y4c5nlcyr7lksm4mhrhdzakas9yt8gz4levtnfe49sgkqknywstpzxd8hk8qcgvp7x22q3qxz8gqudyp7rmuglc2axjqnlzz7d047gndmxff6ud02fvdgasdsq2en2aah6g52rq4qq7peler4s4d85s7prhm6sqzqj7gvc9nlzucy4yfh206fyqpk9zez";
    let invoice = SparkAddress::from_str(invoice_str).unwrap();

    assert_eq!(invoice.network, Network::Regtest);
    let invoice_fields = invoice.spark_invoice_fields.unwrap();
    assert_eq!(
        invoice_fields.payment_type,
        Some(SparkAddressPaymentType::SatsPayment(SatsPayment {
            amount: Some(1000)
        }))
    );
    assert_eq!(
        invoice_fields
            .expiry_time
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_761_061_260
    );
    assert_eq!(invoice_fields.memo, Some("memo".to_string()));
    assert_eq!(
        invoice_fields.sender_public_key,
        Some(
            PublicKey::from_str(
                "03783a92b8a4ff820fdfb4375ddc7768bb6ec0a459d02aff2c5cd39a9608b02d32"
            )
            .unwrap()
        )
    );
}

#[test_all]
fn test_invalid_bech32_address() {
    let result = SparkAddress::from_str("invalid-address");
    assert!(result.is_err());
    match result {
        Err(AddressError::InvalidBech32mAddress(_)) => {}
        _ => panic!("Expected InvalidBech32mAddress error"),
    }
}

#[test_all]
fn test_unknown_hrp_address() {
    // Create a valid bech32m address but with an unknown HRP
    let public_key = create_test_public_key();
    let proto_address = ProtoSparkAddress {
        identity_public_key: public_key.serialize().to_vec(),
        spark_invoice_fields: None,
        signature: None,
    };
    let payload_bytes = proto_address.encode_to_vec();

    // Use an unknown HRP "sparkx" instead of valid ones
    let address = bech32::encode::<Bech32m>(Hrp::parse("sparkx").unwrap(), &payload_bytes).unwrap();

    let result = SparkAddress::from_str(&address);
    assert!(result.is_err());
    match result {
        Err(AddressError::UnknownHrp(hrp)) => {
            assert_eq!(hrp, "sparkx");
        }
        _ => panic!("Expected UnknownHrp error"),
    }
}

#[async_test_all]
async fn test_invoice_with_a_too_long_memo_names_the_description() {
    let signer = std::sync::Arc::new(create_test_signer());
    let spark_signer = SparkSignerAdapter::new(signer.clone());
    let public_key = spark_signer.get_identity_public_key().await.unwrap();
    let invoice_fields = SparkInvoiceFields {
        id: uuid::Uuid::now_v7(),
        version: 1,
        sender_public_key: None,
        expiry_time: None,
        payment_type: Some(SparkAddressPaymentType::SatsPayment(SatsPayment {
            amount: Some(500),
        })),
        memo: Some("a".repeat(1000)),
    };
    let address = SparkAddress::new(public_key, Network::Testnet, Some(invoice_fields));

    let error = address.to_invoice_string(&spark_signer).await.unwrap_err();
    assert!(
        error.to_string().contains("shorten its description"),
        "{error}"
    );
}

#[async_test_all]
async fn test_invoice_minimal_data() {
    let signer = std::sync::Arc::new(create_test_signer());
    let spark_signer = SparkSignerAdapter::new(signer.clone());
    let public_key = spark_signer.get_identity_public_key().await.unwrap();
    let invoice_fields = SparkInvoiceFields {
        id: uuid::Uuid::now_v7(),
        version: 1,
        sender_public_key: None,
        expiry_time: None,
        payment_type: Some(SparkAddressPaymentType::SatsPayment(SatsPayment {
            amount: Some(500),
        })),
        memo: None,
    };

    let original_address = SparkAddress::new(public_key, Network::Testnet, Some(invoice_fields));

    let invoice_string = original_address
        .to_invoice_string(&spark_signer)
        .await
        .unwrap();
    let parsed_address = SparkAddress::from_str(&invoice_string).unwrap();

    assert!(parsed_address.spark_invoice_fields.is_some());
    let parsed_invoice_fields = parsed_address.spark_invoice_fields.unwrap();

    let Some(SparkAddressPaymentType::SatsPayment(sp)) = parsed_invoice_fields.payment_type else {
        panic!("Invalid payment type");
    };

    assert_eq!(sp.amount.unwrap(), 500);
    assert_eq!(parsed_invoice_fields.memo, None);
}

#[test_all]
fn test_invalid_invoice_fields_data() {
    let public_key = create_test_public_key();

    // Try to create invalid asset identifier
    let proto_fields = ProtoSparkInvoiceFields {
        id: vec![1, 2, 3], // Too short to be a valid UUID
        version: 1,
        sender_public_key: None,
        expiry_time: None,
        payment_type: Some(ProtoPaymentType::TokensPayment(ProtoTokensPayment {
            token_identifier: None,
            amount: Some(u128::to_be_bytes(1000u128).to_vec()),
        })),
        // asset_identifier: None,
        // asset_amount: u128::to_be_bytes(1000u128).to_vec(),
        memo: Some("Test".to_string()),
    };

    let proto_address = ProtoSparkAddress {
        identity_public_key: public_key.serialize().to_vec(),
        spark_invoice_fields: Some(proto_fields.clone()),
        signature: None,
    };

    let payload_bytes = proto_address.encode_to_vec();
    let address = bech32::encode::<Bech32m>(Hrp::parse("sp").unwrap(), &payload_bytes).unwrap();

    // Parsing should work but then fail when converting the proto payment intent
    let result = SparkAddress::from_str(&address);
    assert!(result.is_err());
}

/// The protocol treats the invoice signature as optional, so a server can issue
/// invoices for a receiver whose signing key it doesn't hold.
#[test_all]
fn test_unsigned_invoice_parses() {
    let public_key = create_test_public_key();
    let proto_address = ProtoSparkAddress {
        identity_public_key: public_key.serialize().to_vec(),
        spark_invoice_fields: Some(ProtoSparkInvoiceFields {
            id: uuid::Uuid::now_v7().as_bytes().to_vec(),
            version: 1,
            sender_public_key: None,
            expiry_time: None,
            payment_type: Some(ProtoPaymentType::SatsPayment(ProtoSatsPayment {
                amount: Some(500),
            })),
            memo: None,
        }),
        signature: None,
    };
    let invoice =
        bech32::encode::<Bech32m>(HRP_REGTEST, &encode_spark_address_canonical(&proto_address))
            .unwrap();

    let parsed = SparkAddress::from_str(&invoice).unwrap();

    assert_eq!(parsed.identity_public_key, public_key);
    assert_eq!(
        parsed.spark_invoice_fields.unwrap().payment_type,
        Some(SparkAddressPaymentType::SatsPayment(SatsPayment {
            amount: Some(500)
        }))
    );
}
