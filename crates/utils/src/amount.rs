//! Conversions between sats and millisats. Rounding is the caller's choice, so each
//! direction that can lose precision has a function per rounding.

const MSATS_PER_SAT: u64 = 1000;

/// The whole sats in `msat`, rounded down: the most a payer of `msat` is sure to cover.
pub fn msat_to_sat_floor(msat: u64) -> u64 {
    msat / MSATS_PER_SAT
}

/// The sats it takes to pay `msat`, rounded up so the payment is never short.
pub fn msat_to_sat_ceil(msat: u64) -> u64 {
    msat.div_ceil(MSATS_PER_SAT)
}

/// `sat` in millisats. Saturates at `u64::MAX`, which is above any amount of bitcoin
/// that can exist.
pub fn sat_to_msat(sat: u64) -> u64 {
    sat.saturating_mul(MSATS_PER_SAT)
}

#[cfg(test)]
mod tests {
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
}
