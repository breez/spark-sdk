use super::*;

#[test]
fn rounding_follows_the_name() {
    assert_eq!(msat_to_sat_floor(0), 0);
    assert_eq!(msat_to_sat_floor(999), 0);
    assert_eq!(msat_to_sat_floor(1000), 1);
    assert_eq!(msat_to_sat_floor(1999), 1);
    assert_eq!(msat_to_sat_ceil(0), 0);
    assert_eq!(msat_to_sat_ceil(1), 1);
    assert_eq!(msat_to_sat_ceil(1000), 1);
    assert_eq!(msat_to_sat_ceil(1001), 2);
    assert_eq!(msat_to_sat_ceil(u64::MAX), u64::MAX / 1000 + 1);
}

#[test]
fn sat_to_msat_round_trips_and_saturates() {
    for sat in [0, 1, 546, 2_100_000_000_000_000] {
        assert_eq!(msat_to_sat_floor(sat_to_msat(sat)), sat);
        assert_eq!(msat_to_sat_ceil(sat_to_msat(sat)), sat);
    }
    assert_eq!(sat_to_msat(u64::MAX), u64::MAX);
}
