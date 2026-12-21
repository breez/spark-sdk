pub mod byte_padding;
pub mod fee_ladder;
pub mod frost;
pub mod htlc_transactions;
pub mod leaf_key_tweak;
pub mod paging;
pub(crate) mod preimage_swap;
pub(crate) mod refund;
pub(crate) mod secret_sharing;
pub(crate) mod signing_job;
pub mod store_clock;
pub(crate) mod tagged_hasher;
pub(crate) mod time;
pub mod transactions;
#[cfg(test)]
pub(crate) mod tx_test_fixtures;
pub mod verify_signature;

/// A position among a transaction's inputs or outputs, as the wire encodes it.
/// No transaction holds 2^32 of either.
pub(crate) fn index_u32(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// An exponential backoff: `base_ms` doubled for each attempt after the first,
/// capped at `max_ms`. Attempts count from 1.
#[must_use]
pub fn backoff_delay_ms(base_ms: u64, attempt: u32, max_ms: u64) -> u64 {
    base_ms
        .saturating_mul(2u64.saturating_pow(attempt.saturating_sub(1)))
        .min(max_ms)
}
