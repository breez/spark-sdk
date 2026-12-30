use super::*;
use crate::models::{PaymentMethod, PaymentStatus, PaymentType};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn payment(vout: u32, status: PaymentStatus) -> Payment {
    Payment {
        id: format!("hash:{vout}"),
        payment_type: PaymentType::Send,
        status,
        amount: 100,
        fees: 0,
        timestamp: 1,
        method: PaymentMethod::Token,
        details: None,
        conversion_details: None,
    }
}

fn ids(payments: &[Payment]) -> Vec<&str> {
    payments.iter().map(|p| p.id.as_str()).collect()
}

#[macros::test_all]
fn replay_returns_a_payment_whose_row_is_missing() {
    let fetched = (0..3)
        .map(|vout| payment(vout, PaymentStatus::Completed))
        .collect();
    // Listed newest first, with the vout 1 row never stored.
    let stored = vec![
        payment(2, PaymentStatus::Pending),
        payment(0, PaymentStatus::Pending),
    ];

    let replayed = replayed_batch_payments("hash", Ok(fetched), &stored).unwrap();

    assert_eq!(ids(&replayed), ["hash:0", "hash:1", "hash:2"]);
    let statuses: Vec<_> = replayed.iter().map(|p| p.status).collect();
    assert_eq!(
        statuses,
        [
            PaymentStatus::Pending,
            PaymentStatus::Completed,
            PaymentStatus::Pending
        ]
    );
}

#[macros::test_all]
fn replay_errors_when_the_operator_cannot_be_reached() {
    let stored = vec![
        payment(2, PaymentStatus::Completed),
        payment(0, PaymentStatus::Completed),
    ];

    let replayed = replayed_batch_payments(
        "hash",
        Err(SdkError::Generic("unreachable".to_string())),
        &stored,
    );

    assert!(replayed.is_err());
}

#[macros::test_all]
fn replay_errors_when_the_operator_has_no_transaction() {
    let stored = vec![payment(0, PaymentStatus::Completed)];

    let replayed = replayed_batch_payments("hash", Ok(Vec::new()), &stored);

    assert!(replayed.is_err());
}
