//! Scans over a real database: stored, the latest per radio, listed, read, pruned, and gone with
//! their node.

use std::time::Duration;

use uniwrt_core::{MacAddr, NodeId, Timestamp};
use uniwrt_model::{
    rf::{Bss, ChannelSurvey, Heard, NewScan, ScanTrigger, Security},
    wifi::{Band, ChannelWidth, WifiStandard},
};

use crate::{
    NodeRepo as _, RfPrune, RfRepo as _, SettingsRepo as _, Store,
    repo::nodes::tests::new_node,
    testing::{START, open},
};

fn new_scan(node: NodeId, radio: &str, at: Timestamp, signal_dbm: i16) -> NewScan {
    NewScan {
        node,
        radio: radio.to_owned(),
        band: Band::G5,
        at,
        trigger: ScanTrigger::Scheduled,
        heard: Heard {
            duration_ms: 3_200,
            bsss: vec![Bss {
                bssid: MacAddr::new([2, 0, 0, 0, 0, 1]),
                ssid: Some("cafe".to_owned()),
                mesh_id: None,
                channel: 36,
                frequency_mhz: 5180,
                center_frequency_mhz: 5210,
                width: ChannelWidth::Mhz80,
                signal_dbm,
                standard: WifiStandard::He,
                security: Security::Wpa3,
                stations: Some(4),
                utilization_percent: Some(20),
            }],
            channels: vec![ChannelSurvey {
                channel: 36,
                frequency_mhz: 5180,
                noise_dbm: Some(-95),
                busy_percent: Some(12.5),
                dwell_ms: Some(110),
            }],
        },
    }
}

#[tokio::test]
async fn scans_round_trip_and_the_latest_of_each_radio_is_found() {
    let (_dir, store, _clock) = open().await;
    let node = store.create_node(new_node(1)).await.unwrap().id;
    let later = START.saturating_add(Duration::from_hours(4));
    let first = store
        .add_scan(new_scan(node, "radio1", START, -60))
        .await
        .unwrap();
    let second = store
        .add_scan(new_scan(node, "radio1", later, -62))
        .await
        .unwrap();
    let other = store
        .add_scan(new_scan(node, "radio0", START, -70))
        .await
        .unwrap();
    assert!(second.id > first.id);
    assert_eq!(store.scan(first.id).await.unwrap(), Some(first.clone()));
    assert_eq!(first.bsss[0].signal_dbm, -60);

    let latest = store.latest_scans(START).await.unwrap();
    assert_eq!(latest, [other.clone(), second.clone()]);
    let recent = store.latest_scans(later).await.unwrap();
    assert_eq!(recent, std::slice::from_ref(&second));

    let listed = store
        .scans(Some(node), Some("radio1".into()), None, 10)
        .await
        .unwrap();
    assert_eq!(listed, [second.summary(), first.summary()]);
    assert_eq!(listed[0].networks, 1);
    let page = store.scans(None, None, Some(second.id), 1).await.unwrap();
    assert_eq!(page, [first.summary()]);

    assert_eq!(
        store
            .prune_scans(RfPrune {
                before: later,
                max_rows: 0,
                max_bytes: 0,
            })
            .await
            .unwrap(),
        2
    );
    assert_eq!(store.scan(first.id).await.unwrap(), None);
    assert!(store.delete_node(node).await.unwrap());
    assert_eq!(
        store.scan(second.id).await.unwrap(),
        None,
        "gone with its node"
    );
}

#[tokio::test]
async fn pruning_enforces_scan_row_and_byte_caps() {
    let (_dir, store, _clock) = open().await;
    let node = store.create_node(new_node(2)).await.unwrap().id;
    for hour in 0..5u64 {
        let at = START.saturating_add(Duration::from_hours(hour));
        store
            .add_scan(new_scan(node, "radio0", at, -60))
            .await
            .unwrap();
    }
    let prune = |max_rows, max_bytes| RfPrune {
        before: START,
        max_rows,
        max_bytes,
    };
    assert_eq!(store.prune_scans(prune(2, 0)).await.unwrap(), 3);
    assert_eq!(store.prune_scans(prune(2, 0)).await.unwrap(), 0);
    let left = store.scans(Some(node), None, None, 10).await.unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(left[0].at, START.saturating_add(Duration::from_hours(4)));
    // A byte cap below any stored heard JSON eventually removes all scans.
    assert_eq!(store.prune_scans(prune(0, 1)).await.unwrap(), 2);
    assert_eq!(
        store.scans(Some(node), None, None, 10).await.unwrap().len(),
        0
    );
}

#[tokio::test]
async fn maintained_scan_totals_follow_adds_node_cascades_and_pruning() {
    let (_dir, store, _clock) = open().await;
    let totals = |store: Store| async move {
        let rows = store
            .setting("rf/scans_rows")
            .await
            .unwrap()
            .and_then(|value| value.as_u64());
        let bytes = store
            .setting("rf/scans_bytes")
            .await
            .unwrap()
            .and_then(|value| value.as_u64());
        (rows, bytes)
    };
    let exact = |store: Store| async move {
        store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT count(*), COALESCE(SUM(length(CAST(heard AS BLOB))), 0) FROM rf_scans",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )?)
            })
            .await
            .unwrap()
    };
    let first = store.create_node(new_node(3)).await.unwrap().id;
    let second = store.create_node(new_node(4)).await.unwrap().id;
    assert_eq!(totals(store.clone()).await, (None, None));
    let s1 = store
        .add_scan(new_scan(first, "radio0", START, -60))
        .await
        .unwrap();
    let s2 = store
        .add_scan(new_scan(
            first,
            "radio0",
            START.saturating_add(Duration::from_hours(1)),
            -61,
        ))
        .await
        .unwrap();
    let s3 = store
        .add_scan(new_scan(second, "radio0", START, -62))
        .await
        .unwrap();
    let (rows, bytes) = totals(store.clone()).await;
    assert_eq!(rows, Some(3));
    assert!(bytes.unwrap() > 0);
    let (exact_rows, exact_bytes) = exact(store.clone()).await;
    assert_eq!(rows, Some(u64::try_from(exact_rows).unwrap()));
    assert_eq!(bytes, Some(u64::try_from(exact_bytes).unwrap()));

    // Deleting a node cascades its scans and updates the maintained totals.
    assert!(store.delete_node(second).await.unwrap());
    let (rows, bytes) = totals(store.clone()).await;
    let (exact_rows, exact_bytes) = exact(store.clone()).await;
    assert_eq!(exact_rows, 2);
    assert_eq!(rows, Some(2));
    assert_eq!(bytes, Some(u64::try_from(exact_bytes).unwrap()));

    // Pruning keeps the maintained totals in step with the remaining rows.
    let deleted = store
        .prune_scans(RfPrune {
            before: START,
            max_rows: 1,
            max_bytes: 0,
        })
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    let (rows, bytes) = totals(store.clone()).await;
    let (exact_rows, exact_bytes) = exact(store.clone()).await;
    assert_eq!(exact_rows, 1);
    assert_eq!(rows, Some(1));
    assert_eq!(bytes, Some(u64::try_from(exact_bytes).unwrap()));
    assert!(store.scan(s1.id).await.unwrap().is_none());
    assert!(store.scan(s2.id).await.unwrap().is_some());
    assert!(store.scan(s3.id).await.unwrap().is_none());
}
