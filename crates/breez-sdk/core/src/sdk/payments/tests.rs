use macros::test_all;
use spark_wallet::{QuoteError, ServiceError, SparkWalletError};

use super::fee_bearing_quote;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn refused(error: QuoteError) -> SparkWalletError {
    SparkWalletError::ServiceError(ServiceError::Quote(error))
}

#[test_all]
fn a_wallet_paid_the_partner_fee_sends_unquoted() {
    assert!(matches!(
        fee_bearing_quote(Err(refused(QuoteError::PaysSender))),
        Ok(None)
    ));
}

#[test_all]
fn any_other_refused_quote_fails_the_send() {
    for error in [QuoteError::Expired, QuoteError::invalid("bad split")] {
        assert!(fee_bearing_quote(Err(refused(error))).is_err());
    }
}
