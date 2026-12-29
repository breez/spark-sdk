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
mod tests;
