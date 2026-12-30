use crate::models::PrepareSendPaymentRequest;
use crate::{BitcoinNetwork, Bolt11InvoiceDetails, FeePolicy, SparkInvoiceDetails};

pub(crate) fn create_test_request() -> PrepareSendPaymentRequest {
    PrepareSendPaymentRequest {
        payment_request: crate::models::PaymentRequest::Input {
            input: "test_request".to_string(),
        },
        amount: None,
        token_identifier: None,
        conversion_options: None,
        fee_policy: None,
    }
}

pub(crate) fn create_bitcoin_amount_request(amount_sats: u64) -> PrepareSendPaymentRequest {
    PrepareSendPaymentRequest {
        payment_request: crate::models::PaymentRequest::Input {
            input: "test_request".to_string(),
        },
        amount: Some(u128::from(amount_sats)),
        token_identifier: None,
        conversion_options: None,
        fee_policy: None,
    }
}

pub(crate) fn create_token_amount_request(
    amount: u128,
    token_identifier: &str,
) -> PrepareSendPaymentRequest {
    PrepareSendPaymentRequest {
        payment_request: crate::models::PaymentRequest::Input {
            input: "test_request".to_string(),
        },
        amount: Some(amount),
        token_identifier: Some(token_identifier.to_string()),
        conversion_options: None,
        fee_policy: None,
    }
}

pub(crate) fn create_fees_included_request(amount: u128) -> PrepareSendPaymentRequest {
    PrepareSendPaymentRequest {
        payment_request: crate::models::PaymentRequest::Input {
            input: "test_request".to_string(),
        },
        amount: Some(amount),
        token_identifier: None,
        conversion_options: None,
        fee_policy: Some(FeePolicy::FeesIncluded),
    }
}

pub(crate) fn create_test_invoice() -> SparkInvoiceDetails {
    SparkInvoiceDetails {
        invoice: "test_invoice".to_string(),
        identity_public_key: "test_identity_key".to_string(),
        network: BitcoinNetwork::Regtest,
        amount: None,
        token_identifier: None,
        expiry_time: None,
        description: None,
        sender_public_key: None,
    }
}

pub(crate) fn create_test_bolt11_invoice() -> Bolt11InvoiceDetails {
    use crate::{Bolt11Invoice, PaymentRequestSource};
    Bolt11InvoiceDetails {
        amount_msat: None,
        description: None,
        description_hash: None,
        expiry: 3600,
        invoice: Bolt11Invoice {
            bolt11: "lnbc1...".to_string(),
            source: PaymentRequestSource::default(),
        },
        min_final_cltv_expiry_delta: 144,
        network: BitcoinNetwork::Regtest,
        payee_pubkey: "test_pubkey".to_string(),
        payment_hash: "test_hash".to_string(),
        payment_secret: "test_secret".to_string(),
        routing_hints: vec![],
        timestamp: crate::utils::time::now_secs(),
    }
}
