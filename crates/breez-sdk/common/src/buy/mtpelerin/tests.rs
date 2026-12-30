use macros::test_all;

use super::{INTEGRATION_KEY, MtPelerinProvider, REFERRAL_CODE, WidgetAmount};

fn build_url(amount: WidgetAmount) -> String {
    MtPelerinProvider::build_url("alice@breez.cash", 1234, "3044abcd", amount)
}

fn url_before_amount() -> String {
    format!(
        "https://widget.mtpelerin.com/?_ctkn={INTEGRATION_KEY}&rfr={REFERRAL_CODE}\
         &type=direct-link&net=lightning_mainnet&bdc=sat&addr=alice%40breez.cash\
         &code=1234&hash=3044abcd&chain=lightning_mainnet"
    )
}

#[test_all]
fn test_build_url_with_destination_amount() {
    let url = build_url(WidgetAmount::Destination {
        amount_sats: 100_000,
    });
    assert_eq!(url, format!("{}&bda=100000", url_before_amount()));
}

#[test_all]
fn test_build_url_with_source_amount() {
    let url = build_url(WidgetAmount::Source {
        amount: 100,
        currency: "EUR",
    });
    assert_eq!(url, format!("{}&bsc=EUR&bsa=100", url_before_amount()));
}

#[test_all]
fn test_fiat_currency() {
    assert_eq!(MtPelerinProvider::fiat_currency("EUR"), Some("EUR"));
    assert_eq!(MtPelerinProvider::fiat_currency("eur"), Some("EUR"));
    assert_eq!(MtPelerinProvider::fiat_currency("BRL"), None);
    assert_eq!(MtPelerinProvider::fiat_currency("EURO"), None);
    assert_eq!(MtPelerinProvider::fiat_currency(""), None);
}
