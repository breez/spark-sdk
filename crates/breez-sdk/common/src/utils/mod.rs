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

#[cfg(test)]
mod tests {
    use super::basis_points;

    #[test]
    fn basis_points_of_a_half() {
        assert_eq!(basis_points(1, 2), Some(5_000));
    }
}
