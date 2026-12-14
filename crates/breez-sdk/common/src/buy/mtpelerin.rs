use std::ops::RangeInclusive;

use url::form_urlencoded;

const WIDGET_URL: &str = "https://widget.mtpelerin.com/";
const INTEGRATION_KEY: &str = "9008b03c-632f-495c-a922-50af0e2a8768";
const REFERRAL_CODE: &str = "j9msVUQe";
const LIGHTNING_NETWORK: &str = "lightning_mainnet";
const CURRENCY_SAT: &str = "sat";

/// The fiat currencies Mt Pelerin's docs list for buying. Given any other
/// code, the widget shows no price, or switches to CHF without telling the
/// user.
const FIAT_CURRENCIES: [&str; 18] = [
    "AUD", "CAD", "CHF", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "JPY", "MXN", "NOK", "NZD",
    "PLN", "SEK", "SGD", "USD", "ZAR",
];

/// The amount a link prefills, on one side of the trade. Mt Pelerin works
/// out the other side.
#[derive(Clone, Copy)]
pub enum WidgetAmount {
    /// Sats Mt Pelerin sends.
    Destination { amount_sats: u64 },
    /// Fiat the user pays, in whole units of `currency`.
    Source { amount: u64, currency: &'static str },
}

pub struct MtPelerinProvider;

impl MtPelerinProvider {
    /// Mt Pelerin rejects a code outside this range, and rejects the
    /// validation when an integrator uses the same code for every address.
    pub const VALIDATION_CODES: RangeInclusive<u16> = 1000..=9999;

    pub fn validation_message(code: u16) -> String {
        format!("MtPelerin-{code}")
    }

    /// Mt Pelerin's code for the fiat currency `code`, given in any letter
    /// case, or `None` if Mt Pelerin does not sell bitcoin for it.
    pub fn fiat_currency(code: &str) -> Option<&'static str> {
        FIAT_CURRENCIES
            .into_iter()
            .find(|currency| currency.eq_ignore_ascii_case(code))
    }

    /// A link to Mt Pelerin's widget, where the user buys sats delivered over
    /// Lightning to `address`, with `amount` prefilled. `signature` is the
    /// address owner's signature of the validation message for `code`.
    pub fn build_url(address: &str, code: u16, signature: &str, amount: WidgetAmount) -> String {
        let code = code.to_string();
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.extend_pairs([
            ("_ctkn", INTEGRATION_KEY),
            ("rfr", REFERRAL_CODE),
            ("type", "direct-link"),
            ("net", LIGHTNING_NETWORK),
            ("bdc", CURRENCY_SAT),
            ("addr", address),
            ("code", code.as_str()),
            ("hash", signature),
            ("chain", LIGHTNING_NETWORK),
        ]);
        match amount {
            WidgetAmount::Destination { amount_sats } => {
                query.append_pair("bda", &amount_sats.to_string());
            }
            WidgetAmount::Source { amount, currency } => {
                query.append_pair("bsc", currency);
                query.append_pair("bsa", &amount.to_string());
            }
        }
        format!("{WIDGET_URL}?{}", query.finish())
    }
}

#[cfg(test)]
mod tests {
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
}
