//! A plausibility check for timestamps that drive destructive retention pruning.
//!
//! A controller that boots with a wrong RTC (an unset clock in 1970, or a futuristic one) would
//! otherwise compute `now - retention` far before or after its stored history and delete all of
//! it on the first prune tick. Retention jobs ask [`ClockGuard::prune_before`] instead of
//! subtracting directly; an implausible clock skips the prune and warns until it looks sane.

use std::time::Duration;

use uniwrt_core::Timestamp;

/// The default lower bound: 2020-01-01T00:00:00Z.
const EARLIEST: Timestamp = Timestamp::from_unix_secs(1_577_836_800);
/// The default upper bound: 2100-01-01T00:00:00Z.
const LATEST: Timestamp = Timestamp::from_unix_secs(4_102_444_800);

/// The window in which the controller's clock is trusted to prune old data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockGuard {
    pub earliest: Timestamp,
    pub latest: Timestamp,
}

impl Default for ClockGuard {
    fn default() -> Self {
        Self {
            earliest: EARLIEST,
            latest: LATEST,
        }
    }
}

impl ClockGuard {
    /// Whether `now` is inside the trusted window.
    pub fn plausible(&self, now: Timestamp) -> bool {
        now >= self.earliest && now <= self.latest
    }

    /// The cutoff for keeping the last `retention` before `now`, or `None` when the clock is
    /// implausible (the caller must skip the prune).
    pub(crate) fn prune_before(&self, now: Timestamp, retention: Duration) -> Option<Timestamp> {
        self.plausible(now).then(|| now.saturating_sub(retention))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uniwrt_core::Timestamp;

    use super::ClockGuard;

    #[test]
    fn implausible_clocks_never_give_a_prune_cutoff() {
        let guard = ClockGuard::default();
        let ago = |secs| Timestamp::from_unix_secs(secs);
        // 1970, 2000 and 2200 are refused; 2026 is accepted.
        for bad in [0, 946_684_800, 7_258_118_400] {
            let now = ago(bad);
            assert!(!guard.plausible(now), "{bad}");
            assert_eq!(guard.prune_before(now, Duration::from_hours(1)), None);
        }
        let now = ago(1_800_000_000);
        assert!(guard.plausible(now));
        assert_eq!(
            guard.prune_before(now, Duration::from_hours(1)),
            Some(Timestamp::from_unix_secs(1_800_000_000 - 3600))
        );
    }

    #[test]
    fn a_configured_window_can_be_tightened() {
        let guard = ClockGuard {
            earliest: Timestamp::from_unix_secs(1_800_000_000),
            latest: Timestamp::from_unix_secs(1_900_000_000),
        };
        assert!(!guard.plausible(Timestamp::from_unix_secs(1_700_000_000)));
        assert!(guard.plausible(Timestamp::from_unix_secs(1_850_000_000)));
        assert!(!guard.plausible(Timestamp::from_unix_secs(1_950_000_000)));
    }
}
