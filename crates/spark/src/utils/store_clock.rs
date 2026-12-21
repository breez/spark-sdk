use platform_utils::time::{Duration, SystemTime};

/// A time on a store's own clock, which for a database store is the server's.
///
/// A store compares it with the times it stamps on rows, so a time from the
/// local clock would be off by the skew between the two machines. Only a
/// store's `now()` makes one, through `read_clock()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StoreInstant(SystemTime);

impl StoreInstant {
    /// For the `now()` of the store traits, the only callers.
    pub(crate) fn from_store_clock(time: SystemTime) -> Self {
        Self(time)
    }

    #[must_use]
    pub fn to_system_time(self) -> SystemTime {
        self.0
    }

    /// The same clock, `duration` later. `None` past what `SystemTime` holds.
    #[must_use]
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    /// The same clock, `duration` earlier. `None` before what `SystemTime` holds.
    #[must_use]
    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }
}
