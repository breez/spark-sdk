use super::*;

#[test]
fn fee_rounds_up_and_respects_the_floor() {
    assert_eq!(fee_sats(MIN_FEE_RATE, Weight::from_wu(1000)), 253);
    assert_eq!(fee_sats(FeeRate::ZERO, Weight::from_wu(1000)), 253);
    // 444 x 253 / 1000 = 112.332, rounded up.
    assert_eq!(
        fee_sats(FeeRate::from_sat_per_kwu(253), Weight::from_wu(444)),
        113
    );
}
