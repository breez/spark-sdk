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

/// The share of `part` in `whole`, in basis points (hundredths of a percent).
#[must_use]
pub fn basis_points(part: u64, whole: u64) -> u64 {
    part * 10_000 / whole
}

#[cfg(test)]
mod tests {
    use super::basis_points;

    #[test]
    fn basis_points_of_a_half() {
        assert_eq!(basis_points(1, 2), 5_000);
    }
}
