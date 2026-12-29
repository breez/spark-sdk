use super::*;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_dust_limit_p2tr() {
    let result =
        get_dust_limit_sats("bc1p5d7rjq7g6rdk2yhzks9smlaqtedr4dekq08ge8ztwac72sfr9rusxg3297");
    assert_eq!(result.unwrap(), 330);
}

#[test_all]
fn test_dust_limit_silent_payment_address() {
    let result = get_dust_limit_sats(
        "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv",
    );
    assert_eq!(result.unwrap(), 330);
}

#[test_all]
fn test_dust_limit_p2wpkh() {
    let result = get_dust_limit_sats("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
    assert_eq!(result.unwrap(), 294);
}

#[test_all]
fn test_dust_limit_p2pkh() {
    let result = get_dust_limit_sats("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa");
    assert_eq!(result.unwrap(), 546);
}

#[test_all]
fn test_dust_limit_invalid_address() {
    let result = get_dust_limit_sats("not_an_address");
    assert!(result.is_err());
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(msg.contains("Invalid address"));
    } else {
        panic!("Expected InvalidInput error");
    }
}
