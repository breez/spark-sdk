use super::*;

#[test]
fn test_cashapp_url_construction() {
    let invoice = "lnbc100n1p0abcde";
    let url = CashAppProvider::build_url(invoice);
    assert_eq!(url, format!("https://cash.app/launch/lightning/{invoice}"));
}

#[test]
fn test_cash_app_lightning_address() {
    let address = |input| cash_app_lightning_address(input);
    assert_eq!(address("alice").as_deref(), Some("alice@cash.app"));
    assert_eq!(address("$alice").as_deref(), Some("alice@cash.app"));
    assert_eq!(address("$Alice42").as_deref(), Some("Alice42@cash.app"));
    assert_eq!(address("a").as_deref(), Some("a@cash.app"));
    assert_eq!(address("alice@cash.app").as_deref(), Some("alice@cash.app"));
    assert_eq!(address("alice@Cash.App").as_deref(), Some("alice@cash.app"));
    assert_eq!(
        address("abcdefghijklmnopqrst").as_deref(),
        Some("abcdefghijklmnopqrst@cash.app")
    );

    for invalid in [
        "",
        "$",
        "$$alice",
        "12345",
        "$12345",
        "abcdefghijklmnopqrstu",
        "al ice",
        "al-ice",
        "al_ice",
        "alice@example.com",
        "@cash.app",
        "ålice",
    ] {
        assert_eq!(address(invalid), None, "{invalid}");
    }
}
