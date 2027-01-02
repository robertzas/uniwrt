//! [`start`] and the [`Renewer`] over a real vault, on a manual clock.

use std::{sync::Arc, time::Duration};

use uniwrt_api::{Certificate as _, HealthState};
use uniwrt_core::{ManualClock, Timestamp};
use uniwrt_store::{MasterKey, Store, Vault, VaultRepo as _};

use super::{
    CA_SECRET, CHECK_EVERY, ClockWatch, LEAF_SECRET, Renewer, Tls, issue::RENEW_BEFORE,
    names::TlsName, start,
};

/// 2026-10-30T00:00:00Z.
const NOW: Timestamp = Timestamp::from_unix_secs(1_793_318_400);

struct Setup {
    _dir: tempfile::TempDir,
    store: Store,
    vault: Vault,
    clock: ManualClock,
}

async fn setup() -> Setup {
    setup_at(NOW).await
}

async fn setup_at(now: Timestamp) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(now);
    let store = Store::open(dir.path().join("uniwrt.db"), Arc::new(clock.clone()))
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    Setup {
        _dir: dir,
        store,
        vault,
        clock,
    }
}

async fn start_with(setup: &Setup, configured: &[&str]) -> (Tls, Renewer) {
    let configured: Vec<TlsName> = configured.iter().map(|n| n.parse().unwrap()).collect();
    start(
        setup.vault.clone(),
        Arc::new(setup.clock.clone()),
        configured,
        vec!["127.0.0.1:8443".parse().unwrap()],
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_first_start_makes_both_and_later_starts_reuse_them() {
    let setup = setup().await;
    let (tls, _) = start_with(&setup, &[]).await;
    let first = tls.info();
    assert!(first.ca_name.starts_with("uniwrt local CA "));
    assert_eq!(first.ca_sha256.len(), 32 * 3 - 1);
    assert_eq!(first.ca_not_after, "2036-10-29T00:00:00Z");
    assert_eq!(first.not_after, "2027-12-01T00:00:00Z");
    assert!(first.names.iter().any(|n| n == "uniwrt.lan"));
    assert!(tls.ca_pem().starts_with("-----BEGIN CERTIFICATE-----"));
    assert!(setup.vault.secret(CA_SECRET).await.unwrap().is_some());
    let leaf = setup.vault.secret(LEAF_SECRET).await.unwrap();

    setup.clock.advance(Duration::from_hours(1));
    let (again, _) = start_with(&setup, &[]).await;
    assert_eq!(again.info().ca_sha256, first.ca_sha256);
    assert_eq!(again.info().not_after, first.not_after);
    assert_eq!(setup.vault.secret(LEAF_SECRET).await.unwrap(), leaf);
    setup.store.close().await;
}

#[tokio::test]
async fn new_names_reissue_the_leaf_under_the_same_ca_unless_it_may_not_sign_them() {
    let setup = setup().await;
    let (tls, _) = start_with(&setup, &[]).await;
    let ca = tls.info().ca_sha256;

    let (tls, _) = start_with(&setup, &["192.168.7.7", "nas.home.arpa"]).await;
    let info = tls.info();
    assert_eq!(info.ca_sha256, ca);
    assert!(info.names.iter().any(|n| n == "192.168.7.7"));
    assert!(info.names.iter().any(|n| n == "nas.home.arpa"));

    // Made before it was configured, the CA may not sign a public name: the leaf leaves it out.
    let (tls, _) = start_with(&setup, &["uniwrt.example.com"]).await;
    assert!(!tls.info().names.iter().any(|n| n == "uniwrt.example.com"));
    setup.store.close().await;
}

#[tokio::test]
async fn names_configured_on_the_first_run_are_permitted_to_the_ca() {
    let setup = setup().await;
    let (tls, _) = start_with(&setup, &["uniwrt.example.com", "203.0.113.9"]).await;
    let names = tls.info().names;
    assert!(names.iter().any(|n| n == "uniwrt.example.com"));
    assert!(names.iter().any(|n| n == "203.0.113.9"));
    setup.store.close().await;
}

#[tokio::test]
async fn the_renewer_swaps_in_a_new_leaf_once_one_is_due() {
    let setup = setup().await;
    let (tls, renewals) = start_with(&setup, &[]).await;
    let first = tls.info();
    assert!(!renewals.check().await.unwrap());

    let lifetime = Duration::from_hours(397 * 24);
    setup
        .clock
        .advance(lifetime.saturating_sub(RENEW_BEFORE) + Duration::from_secs(1));
    assert!(renewals.check().await.unwrap());
    let renewed = tls.info();
    assert_eq!(renewed.ca_sha256, first.ca_sha256);
    assert_eq!(renewed.not_after, "2028-12-02T00:00:01Z");
    assert!(!renewals.check().await.unwrap());

    // The renewed leaf is the one the vault holds for the next start.
    let (again, _) = start_with(&setup, &[]).await;
    assert_eq!(again.info().not_after, renewed.not_after);
    setup.store.close().await;
}

#[tokio::test]
async fn a_wall_clock_jump_is_noticed_within_one_tick_and_reissues_an_invalid_leaf() {
    let setup = setup().await;
    let (tls, renewals) = start_with(&setup, &[]).await;
    let first = tls.info();
    let mut watch = ClockWatch::new(NOW);
    // Normal ticks wait for the full daily check.
    assert!(!watch.due(NOW.saturating_add(Duration::from_mins(5)), CHECK_EVERY));
    // A big forward step (a router getting NTP after booting without an RTC) triggers a check
    // at the very next 5-minute tick, and the leaf is reissued at the new time.
    let jumped = NOW.saturating_add(Duration::from_hours(400 * 24));
    assert!(watch.due(jumped, CHECK_EVERY));
    setup.clock.advance(Duration::from_hours(400 * 24));
    assert!(renewals.check().await.unwrap());
    assert_ne!(tls.info().not_after, first.not_after);
    setup.store.close().await;
}

#[tokio::test]
async fn a_backward_clock_jump_before_the_ca_is_valid_keeps_the_stored_ca_and_leaf() {
    let setup = setup().await;
    let (tls, renewals) = start_with(&setup, &[]).await;
    let first = tls.info();
    let ca_secret = setup.vault.secret(CA_SECRET).await.unwrap();
    let leaf_secret = setup.vault.secret(LEAF_SECRET).await.unwrap();
    // The CA and leaf are backdated one day; move the clock three days back, before either is
    // valid. The stored CA and leaf are kept so clients that trusted the CA keep trusting it.
    setup
        .clock
        .set(NOW.saturating_sub(Duration::from_hours(3 * 24)));
    assert!(!renewals.check().await.unwrap());
    let kept = tls.info();
    assert_eq!(kept.ca_sha256, first.ca_sha256);
    assert_eq!(kept.not_after, first.not_after);
    assert_eq!(setup.vault.secret(CA_SECRET).await.unwrap(), ca_secret);
    assert_eq!(setup.vault.secret(LEAF_SECRET).await.unwrap(), leaf_secret);
    setup.store.close().await;
}

#[tokio::test]
async fn starting_on_a_clock_behind_keeps_the_ca_and_leaf_it_stored() {
    let setup = setup().await;
    let (booted, _) = start_with(&setup, &[]).await;
    let first = booted.info();
    let ca = setup.vault.secret(CA_SECRET).await.unwrap();
    let leaf = setup.vault.secret(LEAF_SECRET).await.unwrap();

    // A board without a battery-backed clock starts before NTP, at 1970.
    setup.clock.set(Timestamp::from_unix_ms(0));
    let (cold, _) = start_with(&setup, &[]).await;
    assert_eq!(cold.info().ca_sha256, first.ca_sha256);
    assert_eq!(cold.info().not_after, first.not_after);
    assert_eq!(setup.vault.secret(CA_SECRET).await.unwrap(), ca);
    assert_eq!(setup.vault.secret(LEAF_SECRET).await.unwrap(), leaf);

    // Back at the right time, the same CA and leaf are still served.
    setup.clock.set(NOW);
    let (synced, _) = start_with(&setup, &[]).await;
    assert_eq!(synced.info().ca_sha256, first.ca_sha256);
    assert_eq!(synced.info().not_after, first.not_after);
    assert_eq!(setup.vault.secret(CA_SECRET).await.unwrap(), ca);
    assert_eq!(setup.vault.secret(LEAF_SECRET).await.unwrap(), leaf);
    setup.store.close().await;
}

#[tokio::test(start_paused = true)]
async fn the_renewer_checks_after_its_interval_and_on_a_clock_jump() {
    let setup = setup().await;
    let (tls, renewer) = start_with(&setup, &[]).await;
    let first = tls.info();
    let health = HealthState::default();
    health.task_started("tls-renewer");
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(renewer.run_until(stopped, health.clone()));
    // Nothing is due at the start; the first check waits for CHECK_EVERY.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(tls.info().not_after, first.not_after);

    // A wall-clock step makes the leaf due at once, but the check still waits for its tick.
    setup.clock.advance(Duration::from_hours(400 * 24));
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(tls.info().not_after, first.not_after);

    // The health pulse every 30 s must not keep cancelling the 5-minute sleep.
    tokio::time::advance(CHECK_EVERY).await;
    let latest = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let info = tls.info();
            if info.not_after != first.not_after {
                return info;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the renewer checked after CHECK_EVERY on a clock jump");
    assert_eq!(latest.ca_sha256, first.ca_sha256);
    assert!(
        health
            .task_beat_age("tls-renewer")
            .is_some_and(|age| age <= CHECK_EVERY)
    );

    let _ = stop.send(true);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the renewer stops promptly")
        .unwrap();
    setup.store.close().await;
}

#[tokio::test]
async fn a_ca_created_at_epoch_zero_is_replaced_once_the_clock_reaches_2026() {
    let setup = setup_at(Timestamp::from_unix_ms(0)).await;
    let (tls, _) = start_with(&setup, &[]).await;
    let epoch = tls.info();
    assert_eq!(epoch.ca_not_after, "1980-01-01T00:00:00Z");
    // The router gets NTP after booting at 1970: the old CA is expired, so both are replaced.
    setup.clock.set(NOW);
    let (tls, _) = start_with(&setup, &[]).await;
    let rotated = tls.info();
    assert_ne!(rotated.ca_sha256, epoch.ca_sha256);
    assert_eq!(rotated.ca_not_after, "2036-10-29T00:00:00Z");
    assert_eq!(rotated.not_after, "2027-12-01T00:00:00Z");
    // The new CA is the one kept for later starts.
    let (again, _) = start_with(&setup, &[]).await;
    assert_eq!(again.info().ca_sha256, rotated.ca_sha256);
    setup.store.close().await;
}

#[tokio::test]
async fn the_renewer_replaces_an_expired_ca_and_its_leaf() {
    let setup = setup().await;
    let (tls, renewals) = start_with(&setup, &[]).await;
    let first = tls.info();
    // Ten years and two days: the CA has expired while the controller kept running.
    setup.clock.advance(Duration::from_hours((3_652 + 2) * 24));
    assert!(renewals.check().await.unwrap());
    let renewed = tls.info();
    assert_ne!(renewed.ca_sha256, first.ca_sha256);
    assert!(renewed.ca_not_after > renewed.not_after);
    assert_eq!(renewed.ca_not_after, "2046-10-31T00:00:00Z");
    assert!(!renewals.check().await.unwrap());
    setup.store.close().await;
}

#[tokio::test]
async fn the_renewer_replaces_a_ca_with_less_than_a_year_left() {
    let setup = setup().await;
    let (tls, renewals) = start_with(&setup, &[]).await;
    let first = tls.info();
    // About nine and a half years: the CA is still valid but has under a year left.
    setup
        .clock
        .advance(Duration::from_hours(3_652 * 24 - 30 * 24));
    assert!(renewals.check().await.unwrap());
    let renewed = tls.info();
    assert_ne!(renewed.ca_sha256, first.ca_sha256);
    setup.store.close().await;
}
