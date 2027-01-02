//! Rolling firmware upgrades (features/lifecycle.md, Firmware; D-015, D-124, D-125): several
//! nodes upgraded one at a time, leaves first and the gateway last, each by its own upgrade
//! job; an optional canary soaked before the rest; an optional maintenance window outside
//! which no node starts. A rollout is kept as a record, not a job, so that it outlives a
//! controller restart (jobs don't resume, D-042).

use serde::{Deserialize, Serialize};
use uniwrt_core::{JobId, NodeId, RolloutId, Timestamp, UserId};

use crate::site::tz;

/// The canary's soak when none is given, in minutes (D-125).
pub const CANARY_SOAK_MIN: u32 = 60;
/// The shortest and longest canary soak, in minutes.
pub const CANARY_SOAK_RANGE: (u32, u32) = (30, 24 * 60);
/// The window when none is given: 03:30–05:30 site time, after the controller's own install
/// and the RF optimizer (D-125).
pub const WINDOW: UpgradeWindow = UpgradeWindow {
    start_min: 3 * 60 + 30,
    end_min: 5 * 60 + 30,
};
/// The shortest window, in minutes: one node's upgrade takes up to about 20.
pub const WINDOW_MIN_LEN: u16 = 30;

const DAY_S: i64 = 86_400;

/// A rolling upgrade and how far it got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Rollout {
    pub id: RolloutId,
    pub state: RolloutState,
    /// Every node in the order they upgrade: the canary first, the gateway last.
    pub nodes: Vec<RolloutNode>,
    /// The first node's soak before the rest, if any.
    pub canary: Option<Canary>,
    /// When nodes may start, if not at any time.
    pub window: Option<UpgradeWindow>,
    /// What it waits for between two nodes while it runs.
    pub waiting: Option<RolloutWait>,
    /// Why it halted (a node's failure), or how it was cancelled.
    pub error: Option<String>,
    /// Who started it.
    pub created_by: Option<UserId>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

/// A rollout about to start, its nodes in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRollout {
    pub nodes: Vec<RolloutNode>,
    pub canary: Option<Canary>,
    pub window: Option<UpgradeWindow>,
    pub created_by: Option<UserId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum RolloutState {
    /// Upgrading a node, or waiting for the next one's turn ([`Rollout::waiting`]).
    Running,
    /// An admin paused it: the node upgrading finishes, the next doesn't start.
    Paused,
    /// A node failed: nothing more starts until an admin retries it (resume) or skips it.
    Halted,
    /// Every node upgraded or skipped.
    Done,
    /// An admin ended it; the nodes not upgraded yet keep their firmware.
    Cancelled,
}

impl RolloutState {
    /// Whether it may still upgrade a node.
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Halted)
    }
}

/// One node of a rollout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RolloutNode {
    pub node: NodeId,
    pub name: String,
    /// The image it gets, as the admin chose it from its offers.
    pub choice: UpgradeChoice,
    /// The release it ran when the rollout started.
    pub from: String,
    pub state: RolloutNodeState,
    /// Its upgrade job, once started (the last one, after a retry).
    pub job: Option<JobId>,
    /// What happened to it last, for people.
    pub detail: Option<String>,
}

/// The image to upgrade a node with, as the upgrade dialog plans it (D-122).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum UpgradeChoice {
    /// Built by ASU, one of the node's offers: asked for when the rollout starts, waited for at
    /// the node's turn.
    Asu { release: String },
    /// OpenWrt's image of `release`, one of the node's offers.
    Official { release: String },
    /// The uploaded image `sha256`.
    Upload { sha256: String },
    /// The release tagged `release` of the node's GitHub repo.
    Github { release: String },
}

impl UpgradeChoice {
    /// The release it installs, when it names one (not an upload's).
    pub fn release(&self) -> Option<&str> {
        match self {
            Self::Asu { release } | Self::Official { release } | Self::Github { release } => {
                Some(release)
            }
            Self::Upload { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum RolloutNodeState {
    Pending,
    /// Its image is being readied (ASU building it, its plan read again).
    Preparing,
    /// Its upgrade job runs.
    Upgrading,
    Upgraded,
    /// Its upgrade failed (or couldn't start): the rollout halted on it.
    Failed,
    /// Left out by an admin, or by a cancel: its firmware is as it was.
    Skipped,
}

/// The canary: the rollout's first node, watched for a while before the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Canary {
    /// How long it soaks once upgraded, in minutes.
    pub soak_min: u32,
}

/// A daily maintenance window in the site's time: nodes start only inside it (one that started
/// finishes after it closes). `end_min` before `start_min` crosses midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UpgradeWindow {
    /// Minutes after local midnight it opens (0–1439).
    pub start_min: u16,
    /// Minutes after local midnight it closes (0–1439).
    pub end_min: u16,
}

impl UpgradeWindow {
    /// How long it stays open, in minutes.
    pub fn len_min(self) -> u16 {
        (self.end_min + 24 * 60 - self.start_min) % (24 * 60)
    }

    /// Why it can't be used, for people.
    pub fn check(self) -> Result<(), String> {
        if self.start_min >= 24 * 60 || self.end_min >= 24 * 60 {
            return Err("A window's times are within a day (00:00–23:59)".to_owned());
        }
        if self.len_min() < WINDOW_MIN_LEN {
            return Err(format!(
                "A window must stay open at least {WINDOW_MIN_LEN} minutes"
            ));
        }
        Ok(())
    }

    /// Whether it is open at `now`, at a site `offset_s` east of UTC.
    pub fn is_open(self, now: Timestamp, offset_s: i32) -> bool {
        self.opens(now, offset_s) == now
    }

    /// When it opens next after `now` (`now` itself when open), for a site at a fixed offset
    /// `offset_s` east of UTC all year (UTC or a zone without daylight saving time). For a zone
    /// with daylight saving time, use [`Self::opens_in`].
    pub fn opens(self, now: Timestamp, offset_s: i32) -> Timestamp {
        self.next_opening(now, &|_| i64::from(offset_s))
    }

    /// When it opens next after `now` (`now` itself when open), in the zone of a POSIX TZ string
    /// such as `CET-1CEST,M3.5.0,M10.5.0/3` ([`tz::posix`]): each candidate local opening is
    /// mapped through the zone's transition-aware wall clock, so a time in a spring-forward gap
    /// maps to the transition instant rather than vanishing, and the window lasts its configured
    /// real minutes. An unreadable zone is taken as UTC.
    pub fn opens_in(self, now: Timestamp, posix: &str) -> Timestamp {
        self.next_opening(now, &|utc_s| Self::offset_at(posix, utc_s))
    }

    /// Whether it is open at `now`, in the zone of a POSIX TZ string.
    pub fn is_open_in(self, now: Timestamp, posix: &str) -> bool {
        self.opens_in(now, posix) == now
    }

    /// The zone's offset from UTC at `utc_s`, or UTC's when `posix` doesn't parse.
    fn offset_at(posix: &str, utc_s: i64) -> i64 {
        i64::from(tz::offset_s(posix, Timestamp::from_unix_secs(utc_s)).unwrap_or(0))
    }

    /// The UTC second whose local wall clock first reaches `local_s` in a zone with offsets
    /// supplied by `offset_at(utc_s)`: an exact candidate when the wall time occurs (the earlier
    /// one when repeated), or the transition instant when it falls in a spring-forward gap.
    fn wall_to_utc_s(local_s: i64, offset_at: &impl Fn(i64) -> i64) -> i64 {
        let mut offsets: Vec<i64> = Vec::new();
        for delta in [-2 * DAY_S, -DAY_S, 0, DAY_S, 2 * DAY_S] {
            let off = offset_at(local_s.saturating_add(delta));
            if !offsets.contains(&off) {
                offsets.push(off);
            }
        }
        for &off in &offsets.clone() {
            let utc = local_s.saturating_sub(off);
            let off_at = offset_at(utc);
            if !offsets.contains(&off_at) {
                offsets.push(off_at);
            }
        }
        let first = offsets
            .iter()
            .filter_map(|&off| {
                let utc = local_s.saturating_sub(off);
                (offset_at(utc) == off).then_some(utc)
            })
            .min();
        if let Some(first) = first {
            return first;
        }
        // Spring forward: the local time never occurs. Find the offset transition bracketing it.
        let max_off = offsets.iter().copied().max().unwrap_or(0);
        let min_off = offsets.iter().copied().min().unwrap_or(0);
        let lo = local_s.saturating_sub(max_off);
        let hi = local_s.saturating_sub(min_off);
        let off_lo = offset_at(lo);
        let off_hi = offset_at(hi);
        if off_lo == off_hi {
            return local_s.saturating_sub(off_hi);
        }
        if lo >= hi {
            return hi;
        }
        let (mut a, mut b) = (lo, hi);
        while b - a > 1 {
            let mid = a + (b - a) / 2;
            if offset_at(mid) == off_lo {
                a = mid;
            } else {
                b = mid;
            }
        }
        b
    }

    /// The UTC instant the window of local day `day` opens, in the zone of `offset_at`.
    fn window_start(self, day: i64, offset_at: &impl Fn(i64) -> i64) -> i64 {
        let local_s = day.saturating_mul(DAY_S) + i64::from(self.start_min) * 60;
        Self::wall_to_utc_s(local_s, offset_at)
    }

    /// The next opening at or after `now`, with the zone's offset at a UTC second supplied by
    /// `offset_at`.
    fn next_opening(self, now: Timestamp, offset_at: &impl Fn(i64) -> i64) -> Timestamp {
        let now_s = now.as_unix_ms().div_euclid(1000);
        let local_day = (now_s + offset_at(now_s)).div_euclid(DAY_S);
        let len_s = i64::from(self.len_min()) * 60;
        let mut next: Option<i64> = None;
        // Yesterday's window may still be open across midnight; today's and tomorrow's openings
        // are the next candidates otherwise.
        for day in [local_day - 1, local_day, local_day + 1, local_day + 2] {
            let open = self.window_start(day, offset_at);
            let close = open.saturating_add(len_s);
            if now_s >= open && now_s < close {
                return now;
            }
            if open > now_s {
                next = Some(next.map_or(open, |earlier| earlier.min(open)));
            }
        }
        Timestamp::from_unix_secs(
            next.unwrap_or_else(|| self.window_start(local_day + 1, offset_at)),
        )
    }
}

/// What a running rollout waits for before its next node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RolloutWait {
    /// The canary's soak, until then.
    Canary { until: Timestamp },
    /// The maintenance window, opening then.
    Window { opens: Timestamp },
    /// Another job holds the next node (an apply, say): it tries again shortly.
    Busy { why: String },
}

#[cfg(test)]
mod tests {
    use uniwrt_core::Timestamp;

    use super::{UpgradeChoice, UpgradeWindow, WINDOW};

    /// 2026-11-17 `h:m` UTC.
    fn at(h: i64, m: i64) -> Timestamp {
        Timestamp::from_unix_ms((1_763_337_600 + h * 3600 + m * 60) * 1000)
    }

    #[test]
    fn the_default_window_opens_at_half_past_three_site_time() {
        assert!(!WINDOW.is_open(at(3, 29), 0));
        assert!(WINDOW.is_open(at(3, 30), 0));
        assert!(WINDOW.is_open(at(5, 29), 0));
        assert!(!WINDOW.is_open(at(5, 30), 0));
        assert_eq!(WINDOW.opens(at(4, 0), 0), at(4, 0));
        assert_eq!(WINDOW.opens(at(1, 15), 0), at(3, 30));
        assert_eq!(WINDOW.opens(at(6, 0), 0), at(27, 30));
        // An hour east of UTC, 03:30 there is 02:30 here.
        assert_eq!(WINDOW.opens(at(1, 0), 3600), at(2, 30));
        assert!(WINDOW.is_open(at(2, 45), 3600));
    }

    #[test]
    fn the_next_opening_follows_daylight_saving_time() {
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        let at = |text: &str| Timestamp::parse_utc(text).unwrap();
        // The day before spring forward (29 March 2026): 03:30 CEST is 01:30 UTC.
        let now = at("2026-03-28T12:00:00Z");
        assert_eq!(WINDOW.opens_in(now, berlin), at("2026-03-29T01:30:00Z"));
        // A fixed offset taken at `now` is an hour late.
        assert_eq!(WINDOW.opens(now, 3600), at("2026-03-29T02:30:00Z"));
        // Early on the change day itself, before the opening.
        assert_eq!(
            WINDOW.opens_in(at("2026-03-29T00:00:00Z"), berlin),
            at("2026-03-29T01:30:00Z")
        );
        // The day before fall back (25 October 2026): 03:30 CET is 02:30 UTC.
        let now = at("2026-10-24T12:00:00Z");
        assert_eq!(WINDOW.opens_in(now, berlin), at("2026-10-25T02:30:00Z"));
        assert_eq!(WINDOW.opens(now, 7200), at("2026-10-25T01:30:00Z"));
        assert!(WINDOW.is_open_in(at("2026-03-29T01:30:00Z"), berlin));
        assert!(!WINDOW.is_open_in(at("2026-03-29T01:29:00Z"), berlin));
    }

    #[test]
    fn a_short_window_opens_at_the_spring_forward_transition_and_not_again() {
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        let at = |text: &str| Timestamp::parse_utc(text).unwrap();
        // 02:30–03:00 on 2026-03-29: 02:30 never occurs; the window opens at 01:00 UTC (the
        // transition) and lasts its 30 real minutes.
        let window = UpgradeWindow {
            start_min: 2 * 60 + 30,
            end_min: 3 * 60,
        };
        assert_eq!(
            window.opens_in(at("2026-03-29T00:50:00Z"), berlin),
            at("2026-03-29T01:00:00Z")
        );
        assert!(!window.is_open_in(at("2026-03-29T00:59:00Z"), berlin));
        assert!(window.is_open_in(at("2026-03-29T01:00:00Z"), berlin));
        assert!(window.is_open_in(at("2026-03-29T01:15:00Z"), berlin));
        assert!(window.is_open_in(at("2026-03-29T01:29:00Z"), berlin));
        assert!(!window.is_open_in(at("2026-03-29T01:30:00Z"), berlin));
        // After it closed, the next opening is the next local day at 00:30 UTC (CEST).
        assert_eq!(
            window.opens_in(at("2026-03-29T01:30:00Z"), berlin),
            at("2026-03-30T00:30:00Z")
        );
    }

    #[test]
    fn a_repeated_wall_time_opens_at_its_first_occurrence_only() {
        let berlin = "CET-1CEST,M3.5.0,M10.5.0/3";
        let at = |text: &str| Timestamp::parse_utc(text).unwrap();
        let window = UpgradeWindow {
            start_min: 2 * 60 + 30,
            end_min: 3 * 60,
        };
        // 2026-10-25: 02:30 occurs in CEST (00:30 UTC) and again in CET (01:30 UTC); the window
        // is open at the first and not re-offered at the second.
        assert_eq!(
            window.opens_in(at("2026-10-25T00:00:00Z"), berlin),
            at("2026-10-25T00:30:00Z")
        );
        assert!(window.is_open_in(at("2026-10-25T00:45:00Z"), berlin));
        assert!(!window.is_open_in(at("2026-10-25T01:30:00Z"), berlin));
        assert_eq!(
            window.opens_in(at("2026-10-25T01:30:00Z"), berlin),
            at("2026-10-26T01:30:00Z")
        );
    }

    #[test]
    fn a_window_may_cross_midnight_and_must_last_half_an_hour() {
        let night = UpgradeWindow {
            start_min: 23 * 60,
            end_min: 60,
        };
        assert_eq!(night.len_min(), 120);
        assert!(night.check().is_ok());
        assert!(night.is_open(at(0, 30), 0));
        assert!(!night.is_open(at(1, 0), 0));
        let short = UpgradeWindow {
            start_min: 600,
            end_min: 620,
        };
        assert!(short.check().is_err());
        let late = UpgradeWindow {
            start_min: 1440,
            end_min: 60,
        };
        assert!(late.check().is_err());
    }

    #[test]
    fn choices_are_tagged_by_source() {
        let choice: UpgradeChoice =
            serde_json::from_value(serde_json::json!({"source": "asu", "release": "25.12.1"}))
                .unwrap();
        assert_eq!(choice.release(), Some("25.12.1"));
        let upload: UpgradeChoice =
            serde_json::from_value(serde_json::json!({"source": "upload", "sha256": "ab"}))
                .unwrap();
        assert_eq!(upload.release(), None);
    }
}
