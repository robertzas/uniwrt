//! Retention overrides for the controller's observability stores (logs, events, metrics and
//! clients), from `UNIWRT_*` flags. Defaults are unchanged; smaller gateways can keep less
//! history without a new UI.

use std::time::Duration;

use uniwrt_engine::{EventsConfig, LogsConfig, MetricsConfig, RecorderConfig};

use crate::cli::ServeArgs;

/// The retention settings of the engine's recorders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetentionConfig {
    pub(crate) log_retention: Duration,
    pub(crate) log_max_bytes: u64,
    pub(crate) event_retention: Duration,
    pub(crate) event_max_events: u64,
    pub(crate) metrics_raw: Duration,
    pub(crate) metrics_minute: Duration,
    pub(crate) metrics_hour: Duration,
    pub(crate) client_retention: Duration,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        let logs = LogsConfig::default();
        let events = EventsConfig::default();
        let metrics = MetricsConfig::default();
        let clients = RecorderConfig::default();
        Self {
            log_retention: logs.retention,
            log_max_bytes: logs.max_bytes,
            event_retention: events.retention,
            event_max_events: events.max_events,
            metrics_raw: metrics.retention.raw,
            metrics_minute: metrics.retention.minute,
            metrics_hour: metrics.retention.hour,
            client_retention: clients.keep,
        }
    }
}

impl RetentionConfig {
    pub(crate) fn from_args(args: &ServeArgs) -> Self {
        Self {
            log_retention: Duration::from_hours(u64::from(args.log_retention_days) * 24),
            log_max_bytes: args.log_max_bytes,
            event_retention: Duration::from_hours(u64::from(args.event_retention_days) * 24),
            event_max_events: args.event_max_events,
            metrics_raw: Duration::from_hours(u64::from(args.metrics_raw_hours)),
            metrics_minute: Duration::from_hours(u64::from(args.metrics_minute_days) * 24),
            metrics_hour: Duration::from_hours(u64::from(args.metrics_hour_days) * 24),
            client_retention: Duration::from_hours(u64::from(args.client_retention_days) * 24),
        }
    }

    pub(crate) fn logs(&self) -> LogsConfig {
        LogsConfig {
            retention: self.log_retention,
            max_bytes: self.log_max_bytes,
            ..LogsConfig::default()
        }
    }

    pub(crate) fn events(&self) -> EventsConfig {
        EventsConfig {
            retention: self.event_retention,
            max_events: self.event_max_events,
            ..EventsConfig::default()
        }
    }

    pub(crate) fn metrics(&self) -> MetricsConfig {
        let mut config = MetricsConfig::default();
        config.retention.raw = self.metrics_raw;
        config.retention.minute = self.metrics_minute;
        config.retention.hour = self.metrics_hour;
        config
    }

    pub(crate) fn clients(&self) -> RecorderConfig {
        RecorderConfig {
            keep: self.client_retention,
            ..RecorderConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use clap::Parser as _;

    use super::RetentionConfig;
    use crate::cli::Cli;

    #[test]
    fn defaults_match_the_engine_defaults() {
        let config = RetentionConfig::default();
        assert_eq!(config.log_retention, Duration::from_hours(14 * 24));
        assert_eq!(config.log_max_bytes, 1 << 30);
        assert_eq!(config.event_retention, Duration::from_hours(60 * 24));
        assert_eq!(config.event_max_events, 200_000);
        assert_eq!(config.metrics_raw, Duration::from_hours(48));
        assert_eq!(config.metrics_minute, Duration::from_hours(14 * 24));
        assert_eq!(config.metrics_hour, Duration::from_hours(400 * 24));
        assert_eq!(config.client_retention, Duration::from_hours(30 * 24));
    }

    #[test]
    fn flags_apply_to_each_recorder_config() {
        let cli = Cli::try_parse_from([
            "uniwrt",
            "--log-retention-days",
            "3",
            "--log-max-bytes",
            "256MiB",
            "--event-retention-days",
            "10",
            "--event-max-events",
            "5000",
            "--metrics-raw-hours",
            "12",
            "--metrics-minute-days",
            "7",
            "--metrics-hour-days",
            "90",
            "--client-retention-days",
            "14",
        ])
        .unwrap();
        let config = RetentionConfig::from_args(&cli.serve);
        let logs = config.logs();
        assert_eq!(logs.retention, Duration::from_hours(72));
        assert_eq!(logs.max_bytes, 256 << 20);
        let events = config.events();
        assert_eq!(events.retention, Duration::from_hours(240));
        assert_eq!(events.max_events, 5_000);
        let metrics = config.metrics();
        assert_eq!(metrics.retention.raw, Duration::from_hours(12));
        assert_eq!(metrics.retention.minute, Duration::from_hours(7 * 24));
        assert_eq!(metrics.retention.hour, Duration::from_hours(90 * 24));
        assert_eq!(config.clients().keep, Duration::from_hours(14 * 24));
    }
}
