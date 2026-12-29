use std::str::FromStr;

use bitcoin::secp256k1::{PublicKey, Secp256k1};
use macros::{async_test_all, test_all};
use platform_utils::time::{SystemTime, UNIX_EPOCH};

use crate::{
    Network,
    address::{SparkAddress, SparkAddressPaymentType, SparkInvoiceFields, TokensPayment},
    signer::{SparkSigner, SparkSignerAdapter, create_test_signer},
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn create_test_public_key() -> PublicKey {
    let secp = Secp256k1::new();
    let (secret_key, _) = secp.generate_keypair(&mut bitcoin::secp256k1::rand::thread_rng());
    PublicKey::from_slice(&secret_key.public_key(&secp).serialize()).unwrap()
}

fn ms_aligned_now() -> SystemTime {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    UNIX_EPOCH
        + platform_utils::time::Duration::from_millis(
            u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX),
        )
}

#[test_all]
fn test_parse_specific_token_invoice() {
    let invoice_str = "sparkrt1pgss8cf4gru7ece2ryn8ym3vm3yz8leeend2589m7svq2mgv0xncfyx8zfeqsqgjzqqe5pmtue38y3avl89vac53nkzj5prdv4kk7v3pqdur4y4c5nlcyr7lksm4mhrhdzakas9yt8gz4levtnfe49sgkqknywstprharhk8qcgvpz8vtudzvz3q5xy2yxnpacs2yl00fnajxylsljq9y0uesr6qylyxq2lxnum8r63pyqsraqdyp57uf363avdlv59eqjfdszpwc2y3zfpww2cevcx92zw40qxf5fedvrlmnrmsg7pa3egggtw03kd0rz73lvgl5u3c02krhhcwc3haec4q2e582x";
    let invoice = SparkAddress::from_str(invoice_str).unwrap();

    assert_eq!(invoice.network, Network::Regtest);
    let invoice_fields = invoice.spark_invoice_fields.unwrap();
    assert_eq!(
        invoice_fields.payment_type,
        Some(SparkAddressPaymentType::TokensPayment(TokensPayment {
            token_identifier: Some(
                "btknrt15xy2yxnpacs2yl00fnajxylsljq9y0uesr6qylyxq2lxnum8r63qfues7q".to_string(),
            ),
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
        1_761_061_103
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

#[async_test_all]
async fn test_invoice_roundtrip() {
    let signer = std::sync::Arc::new(create_test_signer());
    let spark_signer = SparkSignerAdapter::new(signer.clone());
    let public_key = spark_signer.get_identity_public_key().await.unwrap();
    let sender_public_key = create_test_public_key();
    let invoice_fields = SparkInvoiceFields {
        id: uuid::Uuid::now_v7(),
        version: 1,
        sender_public_key: Some(sender_public_key),
        expiry_time: Some(ms_aligned_now()),
        payment_type: Some(SparkAddressPaymentType::TokensPayment(TokensPayment {
            token_identifier: Some(
                "btknrt15xy2yxnpacs2yl00fnajxylsljq9y0uesr6qylyxq2lxnum8r63qfues7q".to_string(),
            ),
            amount: Some(100),
        })),
        memo: Some("Test payment".to_string()),
    };

    let original_address =
        SparkAddress::new(public_key, Network::Regtest, Some(invoice_fields.clone()));

    let invoice_string = original_address
        .to_invoice_string(&spark_signer)
        .await
        .unwrap();
    let parsed_address = SparkAddress::from_str(&invoice_string).unwrap();

    assert_eq!(
        parsed_address.identity_public_key,
        original_address.identity_public_key
    );
    assert_eq!(parsed_address.network, original_address.network);

    // Check payment intent fields
    assert!(parsed_address.spark_invoice_fields.is_some());
    let parsed_invoice_fields = parsed_address.spark_invoice_fields.unwrap();
    let original_invoice_fields = original_address.spark_invoice_fields.unwrap();

    assert_eq!(parsed_invoice_fields.id, original_invoice_fields.id);
    assert_eq!(
        parsed_invoice_fields.expiry_time,
        original_invoice_fields.expiry_time
    );
    assert_eq!(parsed_invoice_fields.id, original_invoice_fields.id);
    assert_eq!(parsed_invoice_fields.memo, original_invoice_fields.memo);

    let Some(SparkAddressPaymentType::TokensPayment(tokens_payment1)) =
        parsed_invoice_fields.payment_type
    else {
        panic!("Expected TokensPayment");
    };
    let Some(SparkAddressPaymentType::TokensPayment(tokens_payment2)) =
        original_invoice_fields.payment_type
    else {
        panic!("Expected TokensPayment");
    };
    assert_eq!(
        tokens_payment1.token_identifier,
        tokens_payment2.token_identifier
    );
    assert_eq!(tokens_payment1.amount, tokens_payment2.amount);
}

#[async_test_all]
async fn test_compare_addresses_with_and_without_invoice_fields() {
    let signer = std::sync::Arc::new(create_test_signer());
    let spark_signer = SparkSignerAdapter::new(signer.clone());
    let public_key = spark_signer.get_identity_public_key().await.unwrap();
    let sender_public_key = create_test_public_key();

    // Create address without invoice fields
    let address_without_intent = SparkAddress::new(public_key, Network::Mainnet, None);
    let string_without_intent = address_without_intent.to_address_string().unwrap();

    let invoice_fields = SparkInvoiceFields {
        id: uuid::Uuid::now_v7(),
        version: 1,
        sender_public_key: Some(sender_public_key),
        expiry_time: Some(ms_aligned_now()),
        payment_type: Some(SparkAddressPaymentType::TokensPayment(TokensPayment {
            token_identifier: Some(
                "btknrt15xy2yxnpacs2yl00fnajxylsljq9y0uesr6qylyxq2lxnum8r63qfues7q".to_string(),
            ),
            amount: Some(100),
        })),
        memo: Some("Test memo".to_string()),
    };
    let address_with_intent = SparkAddress::new(public_key, Network::Mainnet, Some(invoice_fields));
    let string_with_intent = address_with_intent
        .to_invoice_string(&spark_signer)
        .await
        .unwrap();

    // The strings should be different due to the payment intent data
    assert_ne!(string_without_intent, string_with_intent);

    // Parse both addresses and verify the core data matches
    let parsed_without_intent = SparkAddress::from_str(&string_without_intent).unwrap();
    let parsed_with_intent = SparkAddress::from_str(&string_with_intent).unwrap();

    assert_eq!(
        parsed_without_intent.identity_public_key,
        parsed_with_intent.identity_public_key
    );
    assert_eq!(parsed_without_intent.network, parsed_with_intent.network);
    assert!(parsed_without_intent.spark_invoice_fields.is_none());
    assert!(parsed_with_intent.spark_invoice_fields.is_some());
}
