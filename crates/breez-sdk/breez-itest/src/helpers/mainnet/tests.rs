use std::cell::Cell;

use super::*;

/// Sends that fail with `error` until the payment has been prepared `accepted`
/// times. Returns the result and how many times it was prepared.
async fn send_until(accepted: usize, error: &str) -> (Result<usize>, usize) {
    let prepares = Cell::new(1);
    let result = send_repreparing(
        1,
        || async {
            prepares.set(prepares.get() + 1);
            Ok(prepares.get())
        },
        |prepared| async move {
            if prepared < accepted {
                Err(SdkError::InvalidInput(error.to_string()))
            } else {
                Ok(prepared)
            }
        },
    )
    .await;
    (result, prepares.get())
}

#[tokio::test]
async fn a_moved_price_prepares_the_payment_again() {
    let (result, prepares) = send_until(3, "The conversion price moved: too far").await;
    assert_eq!(result.expect("the third send should go through"), 3);
    assert_eq!(prepares, 3);
}

#[tokio::test]
async fn a_price_that_keeps_moving_fails() {
    let (result, prepares) = send_until(4, "The conversion price moved: too far").await;
    assert!(result.is_err());
    assert_eq!(prepares, MAX_PREPARES);
}

#[tokio::test]
async fn another_error_is_not_retried() {
    let (result, prepares) = send_until(2, "Invalid amount").await;
    assert!(result.is_err());
    assert_eq!(prepares, 1);
}
