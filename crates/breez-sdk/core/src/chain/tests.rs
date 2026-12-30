use std::sync::atomic::Ordering;

use super::{ChainServiceError, FeeMarket, RecommendedFees, stub::ChainStub};
use crate::{Fee, MaxFee, MaxOnchainFee};
use platform_utils::HttpError;

fn status(status: u16) -> ChainServiceError {
    HttpError::Status {
        status,
        body: "body".to_string(),
    }
    .into()
}

#[test]
fn a_404_is_an_answer_not_a_connectivity_failure() {
    assert!(matches!(status(404), ChainServiceError::NotFound(_)));
}

#[test]
fn every_other_status_stays_connectivity() {
    for code in [400, 429, 500, 503] {
        assert!(
            matches!(status(code), ChainServiceError::ServiceConnectivity(_)),
            "{code} should not read as not-found"
        );
    }
}

#[test]
fn the_body_survives_either_way() {
    // The error-string classifiers match on the response body, so both
    // variants have to keep carrying it.
    assert!(status(404).to_string().contains("body"));
    assert!(status(400).to_string().contains("body"));
}

#[macros::async_test_all]
async fn fee_market_reads_the_recommended_fees_once() {
    let chain = ChainStub {
        recommended_fees: Some(RecommendedFees {
            fastest_fee: 10,
            half_hour_fee: 5,
            hour_fee: 3,
            economy_fee: 2,
            minimum_fee: 1,
        }),
        ..Default::default()
    };
    let fee_market = FeeMarket::new(&chain);
    for (leeway_sat_per_vbyte, sat_per_vbyte) in [(1, 11), (2, 12)] {
        let max_fee = MaxFee {
            onchain: MaxOnchainFee::NetworkRecommended {
                leeway_sat_per_vbyte,
            },
            proportional_ppm: None,
            fixed_sats: None,
        };
        assert_eq!(
            max_fee.to_fee(&fee_market).await.unwrap(),
            Fee::Rate { sat_per_vbyte }
        );
    }
    assert_eq!(chain.requests.load(Ordering::SeqCst), 1);
}

#[macros::async_test_all]
async fn a_fixed_max_fee_keeps_its_proportional_part_without_reading_fees() {
    let chain = ChainStub::default();
    let fee_market = FeeMarket::new(&chain);
    let max_fee = MaxFee {
        onchain: MaxOnchainFee::Fixed { amount: 500 },
        proportional_ppm: Some(1_000),
        fixed_sats: None,
    };
    assert_eq!(
        max_fee.to_fee(&fee_market).await.unwrap(),
        Fee::Fixed { amount: 500 }
    );
    assert_eq!(max_fee.proportional_ppm(), 1_000);
    assert_eq!(chain.requests.load(Ordering::SeqCst), 0);
}

#[macros::async_test_all]
async fn fee_market_retries_a_failed_read() {
    let chain = ChainStub::default();
    let fee_market = FeeMarket::new(&chain);
    assert!(fee_market.recommended_fees().await.is_err());
    assert!(fee_market.recommended_fees().await.is_err());
    assert_eq!(chain.requests.load(Ordering::SeqCst), 2);
}
