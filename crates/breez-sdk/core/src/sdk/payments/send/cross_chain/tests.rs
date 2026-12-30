use super::*;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn expand_min_amount_out_adds_source_transfer_fee_for_boltz() {
    let expanded = expand_min_amount_out(ConversionAmount::MinAmountOut(1_000), 25);
    match expanded {
        ConversionAmount::MinAmountOut(v) => assert_eq!(v, 1_025),
        other => {
            panic!("expected MinAmountOut, got {other:?}")
        }
    }
}

#[test_all]
fn expand_min_amount_out_is_identity_when_source_transfer_fee_zero() {
    let expanded = expand_min_amount_out(ConversionAmount::MinAmountOut(1_000), 0);
    match expanded {
        ConversionAmount::MinAmountOut(v) => assert_eq!(v, 1_000),
        other => {
            panic!("expected MinAmountOut, got {other:?}")
        }
    }
}

#[test_all]
fn expand_min_amount_out_passes_amount_in_through() {
    let expanded = expand_min_amount_out(ConversionAmount::AmountIn(5_000_000), 25);
    match expanded {
        ConversionAmount::AmountIn(v) => assert_eq!(v, 5_000_000),
        other => {
            panic!("expected AmountIn, got {other:?}")
        }
    }
}
