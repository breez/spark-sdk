use super::round_up_to_precision;

#[test]
fn test_round_up_to_precision() {
    assert_eq!(round_up_to_precision(12_340_000, 6, 2), 12_340_000);
    assert_eq!(round_up_to_precision(12_340_001, 6, 2), 12_350_000);
    assert_eq!(round_up_to_precision(12_349_999, 6, 2), 12_350_000);
    assert_eq!(round_up_to_precision(0, 6, 2), 0);
    assert_eq!(round_up_to_precision(1_234, 2, 2), 1_234);
    assert_eq!(round_up_to_precision(5, 1, 2), 5);
}
