//! HTTPS (features/security.md, TLS; D-039): the controller's local CA and the leaf it signs,
//! kept in the vault, served by rustls on the HTTPS listener and renewed while running.
//!
//! [`start`] loads both from the vault, making the CA on the first run and reissuing the leaf
//! when its names, its CA or its expiry call for it; [`Tls`] serves the current leaf to rustls
//! and describes it to the API; [`Renewer`] notices wall-clock jumps within
//! [`CHECK_EVERY`] and fully checks the leaf once a day, swapping in a new leaf when needed, so
//! no restart is needed.

mod issue;
pub(crate) mod listener;
pub(crate) mod names;
pub(crate) mod slots;

use std::{
    fmt,
    net::SocketAddr,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use anyhow::Context as _;
use ring::digest;
use rustls::{
    ServerConfig,
    crypto::{CryptoProvider, ring as provider},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use serde::Serialize;
use tokio::sync::watch;
use tracing::{info, warn};
use uniwrt_api::{Certificate, HealthState, TlsInfo};
use uniwrt_core::Clock;
use uniwrt_store::{Vault, VaultRepo as _};
use zeroize::Zeroizing;

use issue::{Ca, Leaf};
use names::{Host, Names, Permitted, TlsName};

const CA_SECRET: &str = "tls/ca";
const LEAF_SECRET: &str = "tls/leaf";
/// How often the renewer wakes to notice a wall-clock jump.
pub(super) const CHECK_EVERY: Duration = Duration::from_mins(5);
/// A full check runs at least this often even without a jump.
const FULL_CHECK_EVERY: Duration = Duration::from_hours(24);
/// A wall-clock step larger than this triggers an immediate check (a router getting NTP after
/// booting at 1970, for example, must not wait a day to reissue its leaf).
const CLOCK_JUMP: Duration = Duration::from_hours(1);

/// What the HTTPS listener serves now. Clones share it.
#[derive(Clone)]
pub(crate) struct Tls {
    current: Arc<RwLock<Current>>,
    provider: Arc<CryptoProvider>,
}

/// The CA's key stays in the vault: only a renewal loads it.
struct Current {
    ca_pem: String,
    leaf: Leaf,
    key: Arc<CertifiedKey>,
    info: TlsInfo,
}

/// Renews the leaf while the controller runs; see [`Renewer::run_until`].
#[derive(Clone)]
pub(crate) struct Renewer {
    tls: Tls,
    vault: Vault,
    clock: Arc<dyn Clock>,
    configured: Vec<TlsName>,
    listen: Vec<SocketAddr>,
}

/// Loads the CA and leaf from the vault, making or reissuing what is missing or due.
pub(crate) async fn start(
    vault: Vault,
    clock: Arc<dyn Clock>,
    configured: Vec<TlsName>,
    listen: Vec<SocketAddr>,
) -> anyhow::Result<(Tls, Renewer)> {
    #[expect(
        deprecated,
        reason = "ring has no post-quantum key exchange; kept for the cross builds (D-168)"
    )]
    let provider = Arc::new(provider::default_provider());
    let now = clock.now();
    let wanted = Names::wanted(&configured, &listen, &Host::detect());
    let ca = if let Some(ca) = load::<Ca>(&vault, CA_SECRET).await? {
        if let Some(why) = ca.replacement(now) {
            let next = Ca::create(Permitted::for_ca(&wanted), now)?;
            store(&vault, CA_SECRET, &next).await?;
            warn!(
                old = %ca.name,
                new = %next.name,
                why,
                "replaced the controller's local CA ({why}); clients must download \
                 /api/v1/tls/ca.crt again to trust the controller"
            );
            next
        } else {
            ca
        }
    } else {
        let ca = Ca::create(Permitted::for_ca(&wanted), now)?;
        store(&vault, CA_SECRET, &ca).await?;
        info!(ca = %ca.name, "created the controller's local CA; download it from /api/v1/tls/ca.crt to trust it");
        ca
    };
    let names = signable(&ca, &wanted);
    let before_ca = now < ca.not_before();
    let leaf = match load::<Leaf>(&vault, LEAF_SECRET).await? {
        Some(leaf) if leaf.renewal(&ca.name, &names, now).is_none() => leaf,
        Some(leaf) if before_ca => {
            warn!(
                ca = %ca.name,
                now = %now,
                "the controller's clock is before its local CA's validity; keeping the stored CA and certificate until the clock steps"
            );
            leaf
        }
        _ => issue(&vault, &ca, &names, now).await?,
    };
    let tls = Tls {
        current: Arc::new(RwLock::new(Current::new(&ca, leaf, &provider)?)),
        provider,
    };
    let renewer = Renewer {
        tls: tls.clone(),
        vault,
        clock,
        configured,
        listen,
    };
    Ok((tls, renewer))
}

impl Tls {
    /// rustls' configuration for the HTTPS listener: TLS 1.2 and 1.3, HTTP/2 and HTTP/1.1.
    pub(crate) fn server_config(&self) -> anyhow::Result<Arc<ServerConfig>> {
        let mut config = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(self.clone()));
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    fn read<T>(&self, f: impl FnOnce(&Current) -> T) -> T {
        f(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// A CA and leaf made in memory, for tests of what serves them.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        #[expect(
            deprecated,
            reason = "ring has no post-quantum key exchange; kept for the cross builds (D-168)"
        )]
        let provider = Arc::new(provider::default_provider());
        let now = uniwrt_core::SystemClock.now();
        let names = Names::wanted(&[], &[], &Host::default());
        let ca = Ca::create(Permitted::local(), now).unwrap();
        let leaf = ca.issue(&names, now).unwrap();
        Self {
            current: Arc::new(RwLock::new(Current::new(&ca, leaf, &provider).unwrap())),
            provider,
        }
    }
}

impl Certificate for Tls {
    fn info(&self) -> TlsInfo {
        self.read(|current| current.info.clone())
    }

    fn ca_pem(&self) -> String {
        self.read(|current| current.ca_pem.clone())
    }
}

impl ResolvesServerCert for Tls {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.read(|current| Arc::clone(&current.key)))
    }
}

impl fmt::Debug for Tls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tls")
            .field("info", &self.info())
            .finish_non_exhaustive()
    }
}

/// Watches the wall clock between renewer ticks: a big step (in either direction) or a full day
/// elapsed means check now.
#[derive(Debug)]
pub(super) struct ClockWatch {
    last_now: uniwrt_core::Timestamp,
    since_check: Duration,
}

impl ClockWatch {
    pub(super) fn new(now: uniwrt_core::Timestamp) -> Self {
        Self {
            last_now: now,
            since_check: Duration::ZERO,
        }
    }

    pub(super) fn due(&mut self, now: uniwrt_core::Timestamp, elapsed: Duration) -> bool {
        self.since_check = self.since_check.saturating_add(elapsed);
        let step = i128::from(now.as_unix_ms()) - i128::from(self.last_now.as_unix_ms());
        self.last_now = now;
        let jump = CLOCK_JUMP.as_millis();
        let jumped = step.unsigned_abs() > jump;
        let full = self.since_check >= FULL_CHECK_EVERY;
        if jumped || full {
            self.since_check = Duration::ZERO;
            true
        } else {
            false
        }
    }
}

impl Renewer {
    /// Wakes every [`CHECK_EVERY`] and checks the leaf on a wall-clock jump or once a day; runs
    /// until `stopped` turns true.
    pub(crate) async fn run_until(self, mut stopped: watch::Receiver<bool>, health: HealthState) {
        let mut watch = ClockWatch::new(self.clock.now());
        let mut pulse = crate::supervisor::pulse();
        // A persistent interval, so a health pulse never cancels the wait for the next check.
        let mut check =
            tokio::time::interval_at(tokio::time::Instant::now() + CHECK_EVERY, CHECK_EVERY);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_tick = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = check.tick() => {
                    let now_tick = tokio::time::Instant::now();
                    let elapsed = now_tick.duration_since(last_tick);
                    last_tick = now_tick;
                    let now = self.clock.now();
                    if watch.due(now, elapsed)
                        && let Err(err) = self.check().await
                    {
                        warn!("cannot renew the HTTPS certificate: {err:#}");
                    }
                }
                _ = pulse.tick() => health.beat("tls-renewer"),
                () = crate::supervisor::wait_stopped(&mut stopped) => return,
            }
        }
    }

    /// Reissues the leaf if it is due, or replaces the CA and leaf when the CA is no longer
    /// valid or lacks remaining lifetime; true when it did.
    async fn check(&self) -> anyhow::Result<bool> {
        let now = self.clock.now();
        let wanted = Names::wanted(&self.configured, &self.listen, &Host::detect());
        let ca = load::<Ca>(&self.vault, CA_SECRET)
            .await?
            .context("the vault has lost the local CA")?;
        if now < ca.not_before() {
            warn!(
                ca = %ca.name,
                now = %now,
                "the controller's clock is before its local CA's validity; keeping the stored CA and certificate until the clock steps"
            );
            return Ok(false);
        }
        let (ca, replaced) = match ca.replacement(now) {
            None => (ca, false),
            Some(why) => {
                let next = Ca::create(Permitted::for_ca(&wanted), now)?;
                store(&self.vault, CA_SECRET, &next).await?;
                warn!(
                    old = %ca.name,
                    new = %next.name,
                    why,
                    "replaced the controller's local CA ({why}); clients must download \
                     /api/v1/tls/ca.crt again to trust the controller"
                );
                (next, true)
            }
        };
        let names = signable(&ca, &wanted);
        if replaced {
            info!("renewing the HTTPS certificate: its CA was replaced");
        } else {
            let Some(why) = self
                .tls
                .read(|current| current.leaf.renewal(&ca.name, &names, now))
            else {
                return Ok(false);
            };
            info!("renewing the HTTPS certificate: {why}");
        }
        let leaf = issue(&self.vault, &ca, &names, now).await?;
        let next = Current::new(&ca, leaf, &self.tls.provider)?;
        *self
            .tls
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner) = next;
        Ok(true)
    }
}

impl Current {
    fn new(ca: &Ca, leaf: Leaf, provider: &CryptoProvider) -> anyhow::Result<Self> {
        let der = ca.der()?;
        let fingerprint = digest::digest(&digest::SHA256, &der);
        let key = leaf.certified_key(der, provider)?;
        let ca_sha256 = fingerprint
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        let names = leaf
            .names
            .dns
            .iter()
            .cloned()
            .chain(leaf.names.ips.iter().map(ToString::to_string))
            .collect();
        let info = TlsInfo {
            ca_name: ca.name.clone(),
            ca_sha256,
            ca_not_after: ca.not_after.to_string(),
            names,
            not_after: leaf.not_after.to_string(),
        };
        Ok(Self {
            ca_pem: ca.cert.clone(),
            leaf,
            key,
            info,
        })
    }
}

/// The wanted names the CA may sign; the rest are left out, with a warning.
fn signable(ca: &Ca, wanted: &Names) -> Names {
    let (signable, outside) = ca.permitted.split(wanted);
    if outside != Names::default() {
        warn!(ca = %ca.name, "the HTTPS certificate cannot cover {outside}: the local CA was made before these names were configured, and may not sign them");
    }
    signable
}

async fn issue(
    vault: &Vault,
    ca: &Ca,
    names: &Names,
    now: uniwrt_core::Timestamp,
) -> anyhow::Result<Leaf> {
    let leaf = ca.issue(names, now)?;
    store(vault, LEAF_SECRET, &leaf).await?;
    info!(names = %leaf.names, not_after = %leaf.not_after, "issued the HTTPS certificate");
    Ok(leaf)
}

async fn load<T: serde::de::DeserializeOwned>(
    vault: &Vault,
    name: &str,
) -> anyhow::Result<Option<T>> {
    let Some(json) = vault.secret(name).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&json)
        .map(Some)
        .with_context(|| format!("the vault's {name} is unreadable"))
}

async fn store(vault: &Vault, name: &str, value: &impl Serialize) -> anyhow::Result<()> {
    let json = Zeroizing::new(serde_json::to_vec(value)?);
    vault
        .put_secret(name, json)
        .await
        .with_context(|| format!("cannot store {name} in the vault"))
}

#[cfg(test)]
mod tests;
