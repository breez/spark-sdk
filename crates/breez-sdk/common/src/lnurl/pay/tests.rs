use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use anyhow::Result;
use bitcoin::hashes::{Hash, sha256};

use crate::lnurl::tests::rand_string;

use super::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn get_test_pay_req_data(
    min_sendable: u64,
    max_sendable: u64,
    comment_len: u16,
) -> LnurlPayRequestDetails {
    LnurlPayRequestDetails {
        min_sendable,
        max_sendable,
        comment_allowed: comment_len,
        metadata_str: String::new(),
        callback: "http://localhost:8080/callback".into(),
        domain: "localhost".into(),
        allows_nostr: Some(false),
        nostr_pubkey: None,
        url: "http://localhost:8080/pay".into(),
        address: None,
    }
}

/// A public endpoint's server-chosen callback must be https to a public
/// host; the request must be rejected before any HTTP call is made (the
/// mock client has no queued response, so a call would error differently).
#[macros::async_test_all]
async fn test_lnurl_pay_public_endpoint_rejects_unsafe_callbacks() {
    use crate::test_utils::mock_rest_client::MockRestClient;

    let mock = MockRestClient::new();
    for callback in [
        "http://service.com/cb",
        "https://127.0.0.1:8332/cb",
        "https://192.168.1.1/cb",
        "https://169.254.169.254/latest/meta-data/",
        "https://user:pass@service.com/cb",
        "https://localhost/cb",
    ] {
        let mut pay_req = get_test_pay_req_data(0, 100_000, 0);
        pay_req.url = "https://service.com/lnurlp/user".into();
        pay_req.callback = callback.into();
        let result = validate_lnurl_pay(
            &mock,
            1000,
            &None,
            &pay_req,
            crate::network::BitcoinNetwork::Bitcoin,
            None,
            false,
        )
        .await;
        let err = result.err();
        assert!(
            matches!(err, Some(LnurlError::InvalidUri(_))),
            "{callback}: {err:?}"
        );
    }
}

#[macros::test_all]
fn test_lnurl_pay_validate_input() {
    assert!(validate_user_input(100_000, &None, &get_test_pay_req_data(0, 100_000, 0)).is_ok());
    assert!(
        validate_user_input(
            100_000,
            &Some("test".into()),
            &get_test_pay_req_data(0, 100_000, 5)
        )
        .is_ok()
    );

    assert!(validate_user_input(5000, &None, &get_test_pay_req_data(10_000, 100_000, 5)).is_err());
    assert!(
        validate_user_input(200_000, &None, &get_test_pay_req_data(10_000, 100_000, 5)).is_err()
    );
    assert!(
        validate_user_input(
            100_000,
            &Some("test".into()),
            &get_test_pay_req_data(10_000, 100_000, 0)
        )
        .is_err()
    );
}

#[macros::test_all]
fn test_lnurl_pay_success_action_deserialize() -> Result<()> {
    let aes_json_str = r#"{"tag":"aes","description":"short msg","ciphertext":"kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK","iv":"1234567890abcdef"}"#;
    let aes_deserialized_sa: SuccessAction = serde_json::from_str(aes_json_str)?;
    let aes_serialized_sa = serde_json::to_string(&aes_deserialized_sa)?;
    assert_eq!(aes_json_str, aes_serialized_sa);

    let message_json_str = r#"{"tag":"message","message":"Test message"}"#;
    let message_deserialized_sa: SuccessAction = serde_json::from_str(message_json_str)?;
    let message_serialized_sa = serde_json::to_string(&message_deserialized_sa)?;
    assert_eq!(message_json_str, message_serialized_sa);

    let url_json_str = r#"{"tag":"url","description":"short msg","url":"https://new-domain.com/test-url","matches_callback_domain":true}"#;
    let url_deserialized_sa: SuccessAction = serde_json::from_str(url_json_str)?;
    let url_serialized_sa = serde_json::to_string(&url_deserialized_sa)?;
    assert_eq!(url_json_str, url_serialized_sa);

    Ok(())
}

#[macros::test_all]
fn test_lnurl_pay_validate_success_action_encrypt_decrypt() -> Result<()> {
    // Simulate a preimage, which will be the AES key
    let key = sha256::Hash::hash(&[0x42; 16]);
    let key_bytes = key.as_byte_array();

    let iv_bytes = [0x24; 16]; // 16 bytes = 24 chars
    let iv_base64 = BASE64_STANDARD.encode(iv_bytes); // JCQkJCQkJCQkJCQkJCQkJA==

    let plaintext = "hello world! this is my plaintext.";
    let plaintext_bytes = plaintext.as_bytes();

    // hex = 91239ab5d94369a18474ee58372c7d0fcee5e227903f671bfe19ef32f1cada804d10f0f006265289d936317343dbc0ca
    // base64 = kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK
    let ciphertext_bytes = &hex::decode(
        "91239ab5d94369a18474ee58372c7d0fcee5e227903f671bfe19ef32f1cada804d10f0f006265289d936317343dbc0ca",
    )?;
    let ciphertext_base64 = BASE64_STANDARD.encode(ciphertext_bytes);

    // Encrypt raw (which returns raw bytes)
    let res = Aes256CbcEnc::new_from_slices(key_bytes, &iv_bytes)?
        .encrypt_padded_vec_mut::<Pkcs7>(plaintext_bytes);
    assert_eq!(res[..], ciphertext_bytes[..]);

    // Decrypt raw (which returns raw bytes)
    let res = Aes256CbcDec::new_from_slices(key_bytes, &iv_bytes)?
        .decrypt_padded_vec_mut::<Pkcs7>(&res)?;
    assert_eq!(res[..], plaintext_bytes[..]);

    // Encrypt via AesSuccessActionData helper method (which returns a base64 representation of the bytes)
    let res = AesSuccessActionData::encrypt(key_bytes, &iv_bytes, plaintext)?;
    assert_eq!(res, BASE64_STANDARD.encode(ciphertext_bytes));

    // Decrypt via AesSuccessActionData instance method (which returns an UTF-8 string of the plaintext bytes)
    let res = AesSuccessActionData {
        description: "Test AES successData description".into(),
        ciphertext: ciphertext_base64,
        iv: iv_base64,
    }
    .decrypt(key_bytes)?;
    assert_eq!(res.as_bytes(), plaintext_bytes);

    Ok(())
}

#[macros::test_all]
fn test_lnurl_pay_validate_success_action_aes() {
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: "kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK".into(),
            iv: BASE64_STANDARD.encode([0xa; 16])
        }
        .validate()
        .is_ok()
    );

    // Description longer than 144 chars
    assert!(
        AesSuccessActionData {
            description: rand_string(150),
            ciphertext: "kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK".into(),
            iv: BASE64_STANDARD.encode([0xa; 16])
        }
        .validate()
        .is_err()
    );

    // IV size below 16 bytes (24 chars)
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: "kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK".into(),
            iv: BASE64_STANDARD.encode([0xa; 10])
        }
        .validate()
        .is_err()
    );

    // IV size above 16 bytes (24 chars)
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: "kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK".into(),
            iv: BASE64_STANDARD.encode([0xa; 20])
        }
        .validate()
        .is_err()
    );

    // IV is not base64 encoded (but fits length of 24 chars)
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: "kSOatdlDaaGEdO5YNyx9D87l4ieQP2cb/hnvMvHK2oBNEPDwBiZSidk2MXND28DK".into(),
            iv: ",".repeat(24)
        }
        .validate()
        .is_err()
    );

    // Ciphertext is not base64 encoded
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: ",".repeat(96),
            iv: BASE64_STANDARD.encode([0xa; 16])
        }
        .validate()
        .is_err()
    );

    // Ciphertext longer than 4KB
    assert!(
        AesSuccessActionData {
            description: "Test AES successData description".into(),
            ciphertext: BASE64_STANDARD.encode(rand_string(5000)),
            iv: BASE64_STANDARD.encode([0xa; 16])
        }
        .validate()
        .is_err()
    );
}

#[macros::test_all]
fn test_lnurl_pay_validate_success_action_msg() {
    assert!(
        MessageSuccessActionData {
            message: "short msg".into()
        }
        .validate()
        .is_ok()
    );

    // Too long message
    assert!(
        MessageSuccessActionData {
            message: rand_string(150)
        }
        .validate()
        .is_err()
    );
}

#[macros::test_all]
fn test_url_success_action_validate_case_insensitive_domain() {
    // Callback has uppercase domain; success URL has lowercase domain.
    // After lowercasing both, they should match.
    let pay_req_data = LnurlPayRequestDetails {
        callback: "https://LOCALHOST:8080/callback".into(),
        ..get_test_pay_req_data(0, 100_000, 100)
    };

    let result = UrlSuccessActionData {
        description: "short msg".into(),
        url: "https://localhost:8080/success".into(),
        matches_callback_domain: true,
    }
    .validate(&pay_req_data, true);
    assert!(result.is_ok());
    assert!(result.unwrap().matches_callback_domain);
}

#[macros::test_all]
fn test_lnurl_pay_validate_success_url() {
    let pay_req_data = get_test_pay_req_data(0, 100_000, 100);

    let validated_data1 = UrlSuccessActionData {
        description: "short msg".into(),
        url: pay_req_data.callback.clone(),
        matches_callback_domain: true,
    }
    .validate(&pay_req_data, true);
    assert!(validated_data1.is_ok());
    assert!(validated_data1.unwrap().matches_callback_domain);

    // Different Success Action domain than in the callback URL with validation
    assert!(
        UrlSuccessActionData {
            description: "short msg".into(),
            url: "https://new-domain.com/test-url".into(),
            matches_callback_domain: true,
        }
        .validate(&pay_req_data, true)
        .is_err()
    );

    // Different Success Action domain than in the callback URL without validation
    let validated_data2 = UrlSuccessActionData {
        description: "short msg".into(),
        url: "https://new-domain.com/test-url".into(),
        matches_callback_domain: true,
    }
    .validate(&pay_req_data, false);
    assert!(validated_data2.is_ok());
    assert!(!validated_data2.unwrap().matches_callback_domain);

    // Too long description
    assert!(
        UrlSuccessActionData {
            description: rand_string(150),
            url: pay_req_data.callback.clone(),
            matches_callback_domain: true,
        }
        .validate(&pay_req_data, true)
        .is_err()
    );
}
