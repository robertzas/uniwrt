//! How long each resolution is kept, and which one answers a query.

use std::time::Duration;

use uniwrt_core::Timestamp;
use uniwrt_model::metric::{Entity, Resolution};

/// How long each resolution is kept (features/observability.md, Metrics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub raw: Duration,
    pub minute: Duration,
    pub hour: Duration,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            raw: Duration::from_hours(48),
            minute: Duration::from_hours(14 * 24),
            hour: Duration::from_hours(400 * 24),
        }
    }
}

/// The longest span read from raw windows (1,440 of them), and from minutes (11,520).
const RAW_SPAN: Duration = Duration::from_hours(6);
const MINUTE_SPAN: Duration = Duration::from_hours(8 * 24);

impl Retention {
    /// The shorter tier of the high-volume client series: raw windows are only needed for the
    /// six-hour charts (plus pruning margin), minutes for the 24-hour chart, and hours for the
    /// 30-day chart the client page offers. Everything else keeps the full default windows.
    pub const CLIENT: Self = Self {
        raw: Duration::from_hours(12),
        minute: Duration::from_hours(48),
        hour: Duration::from_hours(90 * 24),
    };

    pub const fn of(&self, resolution: Resolution) -> Duration {
        match resolution {
            Resolution::Raw => self.raw,
            Resolution::Minute => self.minute,
            Resolution::Hour => self.hour,
        }
    }

    /// The retention that applies to `entity`: client series take [`Self::CLIENT`] (never more
    /// than this retention); nodes, radios, devices, links, probes and the site keep this one.
    #[must_use]
    pub fn for_entity(&self, entity: &Entity) -> Self {
        if matches!(entity, Entity::Client(_)) {
            self.client()
        } else {
            *self
        }
    }

    /// The retention applied to client series, capped by this retention.
    #[must_use]
    pub fn client(&self) -> Self {
        Self {
            raw: self.raw.min(Self::CLIENT.raw),
            minute: self.minute.min(Self::CLIENT.minute),
            hour: self.hour.min(Self::CLIENT.hour),
        }
    }

    /// The resolution that answers a query for `from..to` at `now`: the finest one that still
    /// holds `from` and gives a manageable number of points over the span. Missing tails are the
    /// store's to fill from finer ones (rollups lag behind).
    pub fn resolution(&self, from: Timestamp, to: Timestamp, now: Timestamp) -> Resolution {
        let span = to.saturating_duration_since(from);
        let holds = |kept: Duration| from >= now.saturating_sub(kept);
        if span <= RAW_SPAN && holds(self.raw) {
            Resolution::Raw
        } else if span <= MINUTE_SPAN && holds(self.minute) {
            Resolution::Minute
        } else {
            Resolution::Hour
        }
    }

    /// [`Self::resolution`] for `entity`'s own retention tier: a client's week-long chart reads
    /// hourly points (its minutes are kept two days), keeping the same UI.
    pub fn resolution_for(
        &self,
        entity: &Entity,
        from: Timestamp,
        to: Timestamp,
        now: Timestamp,
    ) -> Resolution {
        self.for_entity(entity).resolution(from, to, now)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use uniwrt_core::Timestamp;
    use uniwrt_model::metric::{Entity, Resolution};

    use super::Retention;

    #[test]
    fn the_finest_resolution_that_holds_the_span_answers() {
        let now = Timestamp::from_unix_secs(1_800_000_000);
        let ago = |hours| now.saturating_sub(Duration::from_hours(hours));
        let retention = Retention::default();
        assert_eq!(retention.resolution(ago(1), now, now), Resolution::Raw);
        assert_eq!(retention.resolution(ago(6), now, now), Resolution::Raw);
        assert_eq!(retention.resolution(ago(24), now, now), Resolution::Minute);
        assert_eq!(
            retention.resolution(ago(7 * 24), now, now),
            Resolution::Minute
        );
        // An hour three days back: raw windows are gone, minutes are kept.
        assert_eq!(
            retention.resolution(ago(72), ago(71), now),
            Resolution::Minute
        );
        assert_eq!(
            retention.resolution(ago(30 * 24), now, now),
            Resolution::Hour
        );
        // A day a month back: only hours are kept.
        assert_eq!(
            retention.resolution(ago(30 * 24), ago(29 * 24), now),
            Resolution::Hour
        );
    }

    #[test]
    fn client_series_use_the_shorter_tier_but_keep_the_ui_ranges() {
        let now = Timestamp::from_unix_secs(1_800_000_000);
        let ago = |hours| now.saturating_sub(Duration::from_hours(hours));
        let retention = Retention::default();
        let client = Entity::Client("f0:18:98:00:00:01".parse().unwrap());
        let node = Entity::Node(uniwrt_core::NodeId::new(1));
        assert_eq!(retention.for_entity(&client), Retention::CLIENT);
        assert_eq!(retention.for_entity(&node), retention);
        // Raw answers the 1h and 6h ranges; minutes the 24h range; hours the 7d and 30d ranges.
        assert_eq!(
            retention.resolution_for(&client, ago(1), now, now),
            Resolution::Raw
        );
        assert_eq!(
            retention.resolution_for(&client, ago(6), now, now),
            Resolution::Raw
        );
        assert_eq!(
            retention.resolution_for(&client, ago(24), now, now),
            Resolution::Minute
        );
        assert_eq!(
            retention.resolution_for(&client, ago(7 * 24), now, now),
            Resolution::Hour
        );
        assert_eq!(
            retention.resolution_for(&client, ago(30 * 24), now, now),
            Resolution::Hour
        );
        // Nodes keep the finer week-long view.
        assert_eq!(
            retention.resolution_for(&node, ago(7 * 24), now, now),
            Resolution::Minute
        );
        // An explicitly shorter configured retention still caps the client tier.
        let short = Retention {
            raw: Duration::from_hours(1),
            minute: Duration::from_hours(2),
            hour: Duration::from_hours(30),
        };
        assert_eq!(short.for_entity(&client), short);
    }
}
