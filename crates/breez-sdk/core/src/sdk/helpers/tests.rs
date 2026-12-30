use macros::test_all;

use super::{partner_id, partner_id_from_serial};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Self-signed, serial 17749916839830091 (`0x3f0f749007e24b`).
const TEST_CERT: &str = "MIIBdDCCARmgAwIBAgIHPw90kAfiSzAKBggqhkjOPQQDAjAXMRUwEwYDVQQDDAxUZXN0IFBhcnRuZXIwHhcNMjYwOTI5MTExMTIxWhcNMzYwOTI2MTExMTIxWjAXMRUwEwYDVQQDDAxUZXN0IFBhcnRuZXIwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAR3fCMa/dUTWirY4lWDghTBHNpTGwBIGb5mADnkaW6rkFOoSL5a/b9Ezo5QX2n8E8At37Bj/g5btO399N7f3I91o1AwTjAdBgNVHQ4EFgQUSERuHJQdsI/QHAY8EKEBaSeotZYwHwYDVR0jBBgwFoAUSERuHJQdsI/QHAY8EKEBaSeotZYwDAYDVR0TAQH/BAIwADAKBggqhkjOPQQDAgNJADBGAiEAhkEIcH7ZkK9RL/dX+ux9yKQk+YintD8fsQ2lmqhg+JUCIQCHajjJoy+771zOTtJSVjs15z+mA4l5E1p5PeOgYBXl8g==";

/// Vectors shared with the partner portal's derivation tests, which
/// prefix them with `breez_` for the Orchestra affiliate id.
#[test_all]
fn partner_id_matches_the_portal_vectors() {
    let max_serial = [[0x7f].as_slice(), &[0xff; 19]].concat();
    let cases: [(&[u8], &str); 4] = [
        (&[0x01], "1"),
        (&[0x00, 0xff], "ff"),
        (
            &[0x3f, 0x0f, 0x74, 0x90, 0x07, 0xe2, 0x4b],
            "3f0f749007e24b",
        ),
        (&max_serial, "7fffffffffffffffffffffffffffffffffffffff"),
    ];
    for (serial, expected) in cases {
        assert_eq!(partner_id_from_serial(serial).as_deref(), Some(expected));
    }
}

#[test_all]
fn partner_id_is_none_for_a_serial_of_zero_or_below() {
    for serial in [&[][..], &[0x00], &[0x00, 0x00], &[0x80], &[0xff, 0x01]] {
        assert_eq!(partner_id_from_serial(serial), None, "{serial:?}");
    }
}

#[test_all]
fn partner_id_is_derived_from_the_api_key_certificate() {
    assert_eq!(partner_id(TEST_CERT).as_deref(), Some("3f0f749007e24b"));
}

#[test_all]
fn partner_id_is_none_for_an_undecodable_key() {
    assert_eq!(partner_id("not base64!"), None);
    assert_eq!(partner_id("aGVsbG8="), None);
}
