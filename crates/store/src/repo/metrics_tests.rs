//! Metrics over a real database: recording, rollups with their envelopes and weights, reading
//! with tails from finer resolutions, the series catalogue, and retention.

use std::time::Duration;

use uniwrt_core::{NodeId, Timestamp};
use uniwrt_model::metric::{Entity, Metric, Point, Resolution, Sample};

use crate::{
    MetricsPrune, MetricsRepo as _,
    testing::{START, open},
};

const NODE: NodeId = NodeId::new(1);

fn at(secs: u64) -> Timestamp {
    START.saturating_add(Duration::from_secs(secs))
}

fn sample(entity: &Entity, metric: Metric, secs: u64, value: f64) -> Sample {
    Sample {
        entity: entity.clone(),
        metric,
        at: at(secs),
        value,
    }
}

fn avgs(points: &[Point]) -> Vec<f64> {
    points.iter().map(|point| point.avg).collect()
}

#[tokio::test]
async fn samples_roll_up_into_minutes_and_hours() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    // Two hours of windows: 10 in the first four of every minute, then 40 at its last.
    let mut samples = Vec::new();
    for minute in 0..120 {
        for (window, value) in [(0, 10.0), (15, 10.0), (30, 10.0), (45, 40.0)] {
            samples.push(sample(&node, Metric::Cpu, minute * 60 + window, value));
        }
    }
    store.record_metrics(samples).await.unwrap();
    // A sample again replaces its window's value.
    store
        .record_metrics(vec![sample(&node, Metric::Cpu, 0, 70.0)])
        .await
        .unwrap();

    // The first call rolls up an hour of minutes, then the hour they complete.
    assert!(store.roll_up_metrics(at(7_230), START).await.unwrap());
    assert!(!store.roll_up_metrics(at(7_230), START).await.unwrap());
    let minutes = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, START, at(7_200))
        .await
        .unwrap();
    assert_eq!(minutes.len(), 120);
    assert_eq!(
        minutes[0],
        Point {
            at: START,
            min: 10.0,
            avg: 32.5,
            max: 70.0
        }
    );
    assert_eq!(
        minutes[1],
        Point {
            at: at(60),
            min: 10.0,
            avg: 17.5,
            max: 40.0
        }
    );
    let hours = store
        .metric_points(&node, Metric::Cpu, Resolution::Hour, START, at(7_200))
        .await
        .unwrap();
    assert_eq!(hours.len(), 2);
    // Minutes are weighed by their windows: (32.5 + 59 × 17.5) / 60.
    assert_eq!(
        hours[1],
        Point {
            at: at(3_600),
            min: 10.0,
            avg: 17.5,
            max: 40.0
        }
    );
    assert!((hours[0].avg - 17.75).abs() < 1e-9, "{}", hours[0].avg);
    assert_eq!(hours[0].max, 70.0);
}

#[tokio::test]
async fn reads_fill_the_tail_from_finer_resolutions() {
    let (_dir, store, _clock) = open().await;
    let radio = Entity::Radio {
        node: NODE,
        name: "radio0".to_owned(),
    };
    let samples = (0..20)
        .map(|i: u32| sample(&radio, Metric::Busy, u64::from(i) * 15, f64::from(i)))
        .collect();
    store.record_metrics(samples).await.unwrap();
    // Minutes up to 3:00 are rolled up; the windows after are raw.
    store.roll_up_metrics(at(200), START).await.unwrap();
    let points = store
        .metric_points(&radio, Metric::Busy, Resolution::Minute, START, at(300))
        .await
        .unwrap();
    let at_secs: Vec<_> = points.iter().map(|point| point.at).collect();
    assert_eq!(
        at_secs,
        [
            at(0),
            at(60),
            at(120),
            at(180),
            at(195),
            at(210),
            at(225),
            at(240),
            at(255),
            at(270),
            at(285)
        ]
    );
    assert_eq!(avgs(&points)[..3], [1.5, 5.5, 9.5]);
    assert_eq!(points[3].avg, 12.0);
    // Nothing for an unknown series.
    let none = store
        .metric_points(&radio, Metric::Noise, Resolution::Raw, START, at(300))
        .await
        .unwrap();
    assert_eq!(none, []);
}

#[tokio::test]
async fn the_catalogue_lists_series_by_entity() {
    let (_dir, store, _clock) = open().await;
    let device = Entity::Device {
        node: NODE,
        name: "br-lan".to_owned(),
    };
    let other = Entity::Node(NodeId::new(12));
    store
        .record_metrics(vec![
            sample(&Entity::Node(NODE), Metric::Memory, 0, 1.0),
            sample(&Entity::Node(NODE), Metric::Cpu, 0, 1.0),
            sample(&device, Metric::RxBps, 0, 1.0),
            sample(&other, Metric::Cpu, 0, 1.0),
            sample(&Entity::Site, Metric::Clients, 0, 1.0),
        ])
        .await
        .unwrap();
    let under = store.metric_series(Some(Entity::Node(NODE))).await.unwrap();
    assert_eq!(
        under,
        [
            (Entity::Node(NODE), vec![Metric::Cpu, Metric::Memory]),
            (device, vec![Metric::RxBps])
        ]
    );
    assert_eq!(store.metric_series(None).await.unwrap().len(), 4);
}

#[tokio::test]
async fn retention_deletes_old_points_and_empty_series() {
    let (_dir, store, _clock) = open().await;
    let old = Entity::Client("f0:18:98:00:00:01".parse().unwrap());
    let node = Entity::Node(NODE);
    store
        .record_metrics(vec![
            sample(&old, Metric::Signal, 0, -60.0),
            sample(&node, Metric::Cpu, 0, 5.0),
            sample(&node, Metric::Cpu, 7_200, 6.0),
        ])
        .await
        .unwrap();
    store.roll_up_metrics(at(3_700), START).await.unwrap();
    let deleted = store
        .prune_metrics(MetricsPrune {
            raw: at(3_600),
            minute: at(3_600),
            hour: START,
            client_raw: at(3_600),
            client_minute: at(3_600),
            client_hour: START,
        })
        .await
        .unwrap();
    // Two raw windows and two minutes.
    assert_eq!(deleted, 4);
    let left = store.metric_series(None).await.unwrap();
    // The client's hour of rollup keeps its series.
    assert_eq!(left.len(), 2);
    store
        .prune_metrics(MetricsPrune {
            raw: at(3_600),
            minute: at(3_600),
            hour: at(3_600),
            client_raw: at(3_600),
            client_minute: at(3_600),
            client_hour: at(3_600),
        })
        .await
        .unwrap();
    assert_eq!(
        store.metric_series(None).await.unwrap(),
        [(node, vec![Metric::Cpu])]
    );
}

fn client(i: u32) -> Entity {
    Entity::Client(
        format!("f0:18:98:00:{:02x}:{:02x}", i / 256, i % 256)
            .parse()
            .unwrap(),
    )
}

#[tokio::test]
async fn batched_upserts_span_chunks_and_keep_the_last_value() {
    let (_dir, store, _clock) = open().await;
    let mut samples = Vec::new();
    for i in 0..450_u32 {
        samples.push(sample(&client(i), Metric::Signal, 0, f64::from(i)));
        samples.push(sample(&client(i), Metric::Signal, 15, f64::from(i) + 0.5));
    }
    // Within one batch, the later duplicate replaces the earlier window value.
    samples.push(sample(&client(0), Metric::Signal, 0, 999.0));
    store.record_metrics(samples).await.unwrap();
    store.record_metrics(Vec::new()).await.unwrap();
    assert_eq!(store.metric_series(None).await.unwrap().len(), 450);
    let first = store
        .metric_points(&client(0), Metric::Signal, Resolution::Raw, START, at(30))
        .await
        .unwrap();
    assert_eq!(avgs(&first), [999.0, 0.5]);
    // A later call updates the same window instead of duplicating it.
    store
        .record_metrics(vec![sample(&client(10), Metric::Signal, 15, -5.0)])
        .await
        .unwrap();
    let updated = store
        .metric_points(&client(10), Metric::Signal, Resolution::Raw, START, at(30))
        .await
        .unwrap();
    assert_eq!(avgs(&updated), [10.0, -5.0]);
}

#[tokio::test]
async fn pruning_takes_bounded_batches_then_collects_empty_series() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    let batch = super::PRUNE_BATCH;
    let cutoff = at(160_000);
    // Roll up the still-empty store so the prune cutoffs are not gated by a missing watermark;
    // this test is about the bounded batches. Its bounded calls catch up in a few dozen steps.
    while store.roll_up_metrics(cutoff, START).await.unwrap() {}
    let samples: Vec<_> = (0..=batch)
        .map(|i| Sample {
            entity: node.clone(),
            metric: Metric::Cpu,
            at: START.saturating_add(Duration::from_secs(u64::try_from(i).unwrap() * 15)),
            value: f64::from(u32::try_from(i).unwrap()),
        })
        .collect();
    store.record_metrics(samples).await.unwrap();
    let prune = |client: Timestamp| MetricsPrune {
        raw: cutoff,
        minute: cutoff,
        hour: cutoff,
        client_raw: client,
        client_minute: client,
        client_hour: client,
    };
    assert_eq!(
        store.prune_metrics(prune(cutoff)).await.unwrap(),
        usize::try_from(batch).unwrap()
    );
    assert_eq!(store.metric_series(None).await.unwrap().len(), 1);
    assert_eq!(store.prune_metrics(prune(cutoff)).await.unwrap(), 1);
    assert_eq!(
        store.metric_series(None).await.unwrap(),
        Vec::<(Entity, Vec<Metric>)>::new()
    );
    assert_eq!(store.prune_metrics(prune(cutoff)).await.unwrap(), 0);
}

#[tokio::test]
async fn pruning_respects_the_shorter_client_tier() {
    let (_dir, store, _clock) = open().await;
    let client = client(1);
    let node = Entity::Node(NODE);
    // Roll up the still-empty store so the prune cutoffs are not gated by a missing watermark.
    store.roll_up_metrics(at(3_600), START).await.unwrap();
    store
        .record_metrics(vec![
            sample(&client, Metric::Signal, 0, -60.0),
            sample(&client, Metric::Signal, 7_200, -55.0),
            sample(&node, Metric::Cpu, 0, 5.0),
            sample(&node, Metric::Cpu, 7_200, 6.0),
            sample(&Entity::Site, Metric::Clients, 0, 3.0),
        ])
        .await
        .unwrap();
    // The global cutoff removes node and site windows even at 0 s, while the client tier's
    // cutoff keeps both of the client's windows.
    let deleted = store
        .prune_metrics(MetricsPrune {
            raw: at(3_600),
            minute: START,
            hour: START,
            client_raw: START,
            client_minute: START,
            client_hour: START,
        })
        .await
        .unwrap();
    assert_eq!(deleted, 2);
    let client_points = |store: crate::Store, client: Entity| async move {
        store
            .metric_points(&client, Metric::Signal, Resolution::Raw, START, at(7_200))
            .await
            .unwrap()
    };
    assert_eq!(
        avgs(&client_points(store.clone(), client.clone()).await),
        [-60.0]
    );
    // The client tier now removes its old window and keeps its newer one; node keeps its 7200.
    let deleted = store
        .prune_metrics(MetricsPrune {
            raw: START,
            minute: START,
            hour: START,
            client_raw: at(3_600),
            client_minute: START,
            client_hour: START,
        })
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(
        avgs(&client_points(store.clone(), client.clone()).await),
        Vec::<f64>::new()
    );
    let node_points = store
        .metric_points(&node, Metric::Cpu, Resolution::Raw, START, at(7_300))
        .await
        .unwrap();
    assert_eq!(avgs(&node_points), [6.0]);
}

#[tokio::test]
async fn many_metrics_are_read_in_one_call_in_requested_order() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    store
        .record_metrics(vec![
            sample(&node, Metric::Cpu, 0, 1.0),
            sample(&node, Metric::Cpu, 15, 3.0),
            sample(&node, Metric::Memory, 0, 40.0),
        ])
        .await
        .unwrap();
    let many = store
        .metric_points_many(
            &node,
            &[Metric::Memory, Metric::Cpu, Metric::RxBps],
            Resolution::Raw,
            START,
            at(60),
        )
        .await
        .unwrap();
    assert_eq!(
        many.iter().map(|(metric, _)| *metric).collect::<Vec<_>>(),
        [Metric::Memory, Metric::Cpu, Metric::RxBps]
    );
    assert_eq!(avgs(&many[0].1), [40.0]);
    assert_eq!(avgs(&many[1].1), [1.0, 3.0]);
    assert_eq!(many[2].1.len(), 0);
    // Matches the single-metric reads exactly, including finer-resolution tails.
    let cpu = store
        .metric_points(&node, Metric::Cpu, Resolution::Raw, START, at(60))
        .await
        .unwrap();
    assert_eq!(many[1].1, cpu);
}

#[tokio::test]
async fn a_clock_step_back_rewinds_the_rollup_watermark_and_keeps_late_windows() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    // Two windows and a rollup through 02:00: the first hour's minute and hour are written.
    store
        .record_metrics(vec![
            sample(&node, Metric::Cpu, 0, 10.0),
            sample(&node, Metric::Cpu, 3_660, 20.0),
        ])
        .await
        .unwrap();
    store.roll_up_metrics(at(7_200), START).await.unwrap();
    let before = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, at(3_600), at(4_320))
        .await
        .unwrap();
    assert_eq!(avgs(&before), [20.0]);

    // The clock steps back an hour; the watermark must not stay in the future.
    store.roll_up_metrics(at(3_600), START).await.unwrap();
    // A window arrives in the rewound hour, after the old watermark had already passed it.
    store
        .record_metrics(vec![sample(&node, Metric::Cpu, 3_660, 99.0)])
        .await
        .unwrap();
    store.roll_up_metrics(at(3_720), START).await.unwrap();
    let after = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, at(3_600), at(4_320))
        .await
        .unwrap();
    assert_eq!(avgs(&after), [99.0]);
}

#[tokio::test]
async fn an_old_watermark_rolls_up_raw_rows_before_the_retained_window() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    // Watermarks at 02:00, then the controller is down or stuck until long after.
    store.roll_up_metrics(at(7_200), START).await.unwrap();
    store.roll_up_metrics(at(7_200), START).await.unwrap();
    store
        .record_metrics(vec![
            sample(&node, Metric::Cpu, 50_000, 10.0),
            sample(&node, Metric::Cpu, 100_000, 20.0),
        ])
        .await
        .unwrap();

    // Raw rows older than `earliest` are rolled up rather than skipped and later pruned.
    assert!(
        store
            .roll_up_metrics(at(101_000), at(99_000))
            .await
            .unwrap()
    );
    assert!(
        !store
            .roll_up_metrics(at(101_000), at(99_000))
            .await
            .unwrap()
    );
    let minutes = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, START, at(200_000))
        .await
        .unwrap();
    assert_eq!(
        minutes,
        [
            Point {
                at: at(49_980),
                min: 10.0,
                avg: 10.0,
                max: 10.0
            },
            Point {
                at: at(99_960),
                min: 20.0,
                avg: 20.0,
                max: 20.0
            },
        ]
    );
    let hours = store
        .metric_points(&node, Metric::Cpu, Resolution::Hour, START, at(200_000))
        .await
        .unwrap();
    assert_eq!(
        hours,
        [
            Point {
                at: at(46_800),
                min: 10.0,
                avg: 10.0,
                max: 10.0
            },
            Point {
                at: at(97_200),
                min: 20.0,
                avg: 20.0,
                max: 20.0
            },
        ]
    );
    // Calling again is idempotent and leaves the rolled-up points unchanged.
    assert!(
        !store
            .roll_up_metrics(at(101_000), at(99_000))
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .metric_points(&node, Metric::Cpu, Resolution::Minute, START, at(200_000))
            .await
            .unwrap(),
        minutes
    );
}

#[tokio::test]
async fn an_old_watermark_is_clamped_when_no_old_rows_wait() {
    let (_dir, store, _clock) = open().await;
    let node = Entity::Node(NODE);
    store.roll_up_metrics(at(7_200), START).await.unwrap();
    store.roll_up_metrics(at(7_200), START).await.unwrap();
    store
        .record_metrics(vec![sample(&node, Metric::Cpu, 100_000, 20.0)])
        .await
        .unwrap();
    assert!(
        !store
            .roll_up_metrics(at(101_000), at(99_000))
            .await
            .unwrap()
    );
    let minutes = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, START, at(200_000))
        .await
        .unwrap();
    assert_eq!(
        minutes,
        [Point {
            at: at(99_960),
            min: 20.0,
            avg: 20.0,
            max: 20.0
        }]
    );
}

#[tokio::test]
async fn pruning_waits_for_each_rollup_watermark_for_both_series_classes() {
    let (_dir, store, _clock) = open().await;
    let client = client(1);
    let node = Entity::Node(NODE);
    store
        .record_metrics(vec![
            sample(&client, Metric::Signal, 0, -60.0),
            sample(&client, Metric::Signal, 3_600, -55.0),
            sample(&node, Metric::Cpu, 0, 1.0),
            sample(&node, Metric::Cpu, 3_600, 2.0),
            sample(&node, Metric::Cpu, 4_000, 3.0),
        ])
        .await
        .unwrap();
    let prune = |raw: Timestamp, minute: Timestamp, hour: Timestamp| MetricsPrune {
        raw,
        minute,
        hour,
        client_raw: raw,
        client_minute: minute,
        client_hour: hour,
    };
    // Without any rollup watermark, nothing at all is pruned.
    assert_eq!(
        store
            .prune_metrics(prune(at(10_000), at(10_000), at(10_000)))
            .await
            .unwrap(),
        0
    );

    // Roll up through 90 minutes in two bounded calls: the minute watermark reaches 01:30,
    // but the hour watermark stays at 01:00 because the second hour is not complete yet.
    while store.roll_up_metrics(at(5_400), START).await.unwrap() {}
    // Raw is gated to the minute watermark (01:30), minutes to the hour watermark (01:00):
    // the 01:00 and 01:06 minutes stay for the hour rollup, while the first hour is pruned.
    assert_eq!(
        store
            .prune_metrics(prune(at(10_000), at(10_000), START))
            .await
            .unwrap(),
        7
    );
    assert_eq!(
        store
            .metric_points(&node, Metric::Cpu, Resolution::Raw, START, at(10_000))
            .await
            .unwrap(),
        []
    );
    let node_minutes = store
        .metric_points(&node, Metric::Cpu, Resolution::Minute, START, at(7_200))
        .await
        .unwrap();
    assert_eq!(avgs(&node_minutes), [2.0, 3.0]);
    let client_minutes = store
        .metric_points(
            &client,
            Metric::Signal,
            Resolution::Minute,
            START,
            at(7_200),
        )
        .await
        .unwrap();
    assert_eq!(avgs(&client_minutes), [-55.0]);

    // Completing the rollup folds those minutes into the second hour.
    assert!(!store.roll_up_metrics(at(7_200), START).await.unwrap());
    let node_hours = store
        .metric_points(&node, Metric::Cpu, Resolution::Hour, START, at(7_200))
        .await
        .unwrap();
    assert_eq!(avgs(&node_hours), [1.0, 2.5]);
    let client_hours = store
        .metric_points(&client, Metric::Signal, Resolution::Hour, START, at(7_200))
        .await
        .unwrap();
    assert_eq!(avgs(&client_hours), [-60.0, -55.0]);
}
