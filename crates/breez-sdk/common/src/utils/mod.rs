use platform_utils::time::SystemTime;

pub mod zbase32;

#[macro_export]
macro_rules! ensure_sdk {
    ($cond:expr, $err:expr) => {
        if !$cond {
            return Err($err);
        }
    };
}

pub fn default_true() -> bool {
    true
}

pub fn now() -> u32 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("Time went backwards")
        .as_secs()
        .try_into()
        .expect("Time has rolled over")
}

/// The share of `part` in `whole`, in basis points (hundredths of a percent), rounded down.
///
/// Returns `None` when `whole` is zero, or when `part` is so much larger than `whole` that
/// the share does not fit in a `u64`.
#[must_use]
pub fn basis_points(part: u64, whole: u64) -> Option<u64> {
    let bps = u128::from(part)
        .saturating_mul(10_000)
        .checked_div(u128::from(whole))?;
    u64::try_from(bps).ok()
}

/// Whether a deadline has passed, both in seconds since the Unix epoch. The expiry second
/// itself counts as expired.
#[must_use]
pub fn is_expired(expires_at: u64, now: u64) -> bool {
    now >= expires_at
}

#[cfg(test)]
mod tests {
    use super::{basis_points, is_expired};

    #[test]
    fn basis_points_of_a_half() {
        assert_eq!(basis_points(1, 2), Some(5_000));
    }

    #[test]
    fn basis_points_rounds_down() {
        assert_eq!(basis_points(1, 3), Some(3_333));
    }

    #[test]
    fn basis_points_of_more_than_the_whole() {
        assert_eq!(basis_points(3, 2), Some(15_000));
    }

    #[test]
    fn basis_points_of_a_full_share_of_the_largest_amount() {
        assert_eq!(basis_points(u64::MAX, u64::MAX), Some(10_000));
    }

    #[test]
    fn basis_points_of_a_zero_whole_is_none() {
        assert_eq!(basis_points(1, 0), None);
    }

    #[test]
    fn basis_points_too_large_for_u64_is_none() {
        assert_eq!(basis_points(u64::MAX, 1), None);
    }

    #[test]
    fn is_expired_one_second_before_the_deadline_is_false() {
        assert!(!is_expired(100, 99));
    }

    #[test]
    fn is_expired_at_the_deadline_is_true() {
        assert!(is_expired(100, 100));
    }

    #[test]
    fn is_expired_one_second_after_the_deadline_is_true() {
        assert!(is_expired(100, 101));
    }

    #[test]
    fn is_expired_handles_deadlines_past_the_32_bit_range() {
        let deadline = u64::from(u32::MAX) + 1;
        assert!(!is_expired(deadline, u64::from(u32::MAX)));
    }
}
