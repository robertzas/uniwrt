//! Jittered exponential backoff for simulated reconnects, matching the real link's
//! (`uniwrt_node`'s `RetryConfig` defaults: 1 s doubling up to 60 s, "equal jitter" in the upper
//! half of each step). The seed comes from the fleet's seed and the node's index, so a run is
//! deterministic and nodes still spread out.

use std::time::Duration;

use uniwrt_node::RetryConfig;

/// The real link's default retry bounds (`uniwrt_node::RetryConfig::default`).
pub(crate) fn retry() -> RetryConfig {
    RetryConfig::default()
}

/// The default stability window after which the backoff starts over.
pub(crate) fn stable_after() -> Duration {
    retry().stable_after
}

/// A deterministic per-node seed for the reconnect backoff.
pub(crate) fn seed(fleet: u64, node: usize) -> u64 {
    let mut x = fleet
        ^ u64::try_from(node)
            .unwrap_or(u64::MAX)
            .wrapping_add(1)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[derive(Debug, Clone)]
pub(crate) struct Backoff {
    min: Duration,
    max: Duration,
    step: u32,
    rng: SplitMix64,
}

impl Backoff {
    /// A backoff using the real link's default bounds, seeded from the fleet's seed.
    pub(crate) fn for_retry(seed: u64) -> Self {
        let retry = retry();
        Self::new(retry.min, retry.max, seed)
    }

    pub(crate) fn new(min: Duration, max: Duration, seed: u64) -> Self {
        Self {
            min,
            max: max.max(min),
            step: 0,
            rng: SplitMix64(seed),
        }
    }

    /// Within [step / 2, step], where the step doubles from `min` up to `max`.
    pub(crate) fn next_delay(&mut self) -> Duration {
        let step = self
            .min
            .saturating_mul(1_u32.checked_shl(self.step).unwrap_or(u32::MAX))
            .min(self.max);
        self.step = self.step.saturating_add(1);
        let ms = u64::try_from(step.as_millis()).unwrap_or(u64::MAX);
        let half = ms / 2;
        Duration::from_millis(ms - half + self.rng.next() % (half + 1))
    }

    /// Starts over from `min` after a connection that stayed up.
    pub(crate) fn reset(&mut self) {
        self.step = 0;
    }
}

#[derive(Debug, Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uniwrt_node::RetryConfig;

    use super::{Backoff, retry, seed, stable_after};

    #[test]
    fn defaults_derive_from_the_real_link_retry_config() {
        let defaults = RetryConfig::default();
        assert_eq!(retry().min, defaults.min);
        assert_eq!(retry().max, defaults.max);
        assert_eq!(stable_after(), defaults.stable_after);
    }

    #[test]
    fn delays_double_to_the_cap_with_jitter_in_the_upper_half() {
        let retry = retry();
        let mut backoff = Backoff::for_retry(42);
        for step in [1, 2, 4, 8, 16, 32, 60, 60, 60] {
            let step = Duration::from_secs(step);
            let delay = backoff.next_delay();
            assert!(delay >= step / 2 && delay <= step, "{delay:?} for {step:?}");
            assert!(delay <= retry.max);
        }
    }

    #[test]
    fn the_seed_makes_it_deterministic_and_spreads_a_fleet() {
        let delays = |seed| {
            let mut backoff = Backoff::for_retry(seed);
            (0..8).map(|_| backoff.next_delay()).collect::<Vec<_>>()
        };
        assert_eq!(delays(7), delays(7));
        assert_ne!(seed(1, 0), seed(1, 1));
        let fleet: std::collections::BTreeSet<_> = (0..50)
            .map(|node| seed(1, node))
            .map(|s| delays(s)[0])
            .collect();
        assert!(fleet.len() > 25, "{fleet:?}");
    }

    #[test]
    fn reset_starts_over() {
        let retry = retry();
        let mut backoff = Backoff::for_retry(9);
        for _ in 0..20 {
            backoff.next_delay();
        }
        backoff.reset();
        assert!(backoff.next_delay() <= retry.min);
    }

    #[test]
    fn many_attempts_do_not_overflow() {
        let retry = retry();
        let mut backoff = Backoff::for_retry(1);
        for _ in 0..100 {
            assert!(backoff.next_delay() <= retry.max);
        }
    }
}
