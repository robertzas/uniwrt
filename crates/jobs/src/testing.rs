//! A scripted node for the jobs' tests: a [`Dial`] that plays dropbear, the agent (from a capture
//! of OpenWrt 24.10 in a container) and the transaction tool, and a temporary store.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use tokio::sync::Notify;
use uniwrt_core::{ManualClock, Timestamp};
use uniwrt_model::{
    facts::NodeFacts,
    job::{Job, JobState, StepName, StepState},
    node::Node,
};
use uniwrt_node::{
    ControllerKey, Credential, ExecOutput, ExecRequest, ExecStream, ExitStatus, HostKey, Output,
    Result, Target,
    exec::StreamSource,
    proto::ops::{Collected, Set},
    txn::{self, Footprint},
};
use uniwrt_store::{JobRepo as _, MasterKey, Store, Vault};
use zeroize::Zeroizing;

use crate::adopt::{AdoptRequest, INSTALL_KEY};
use crate::{BoxFuture, Dial, Jobs, JobsConfig, Remote, Watch};

pub(crate) const COLLECTED: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../node/fixtures/collect/x86-64-24.10.8.json"
));
pub(crate) const PASSWORD: &str = "correct horse battery staple";
/// The fake node's one feed.
pub(crate) const FEED: &str =
    "https://downloads.openwrt.org/releases/24.10.4/targets/x86/64/packages";
pub(crate) const OPKG_STATUS: &str = "Package: dropbear\nVersion: 2024.86-r3\nStatus: install ok installed\n\
                           Package: luci\nVersion: 25.1\nStatus: install user installed\n";
pub(crate) const BOARD: &str = r#"{"model":"QEMU Standard PC (Q35 + ICH9, 2009)","hostname":"OpenWrt","board_name":"qemu-standard-pc-q35-ich9-2009"}"#;
pub(crate) const TARBALL: &[u8] = b"\x1f\x8b\x08\x00 etc/config/network";
/// The controller's own files, as the OpenWrt package lays them out ([`JobsConfig::own_files`]).
pub(crate) const OWN_FILES: [&str; 3] = [
    "/opt/uniwrt/uniwrt.db",
    "/opt/uniwrt/master.key",
    "/usr/bin/uniwrt",
];

/// A node as the job sees it over SSH.
pub(crate) struct FakeNode {
    pub(crate) host_key: HostKey,
    pub(crate) release: Mutex<String>,
    pub(crate) authorized_keys: Mutex<String>,
    /// Root's password; empty for none (factory defaults).
    pub(crate) password: Mutex<String>,
    /// Every command run, by argv.
    pub(crate) commands: Mutex<Vec<Vec<String>>>,
    /// Logins wait here while held.
    pub(crate) gate: Mutex<Option<Arc<Notify>>>,
    /// The version of the transaction tool installed, if any.
    pub(crate) footprint: Mutex<Option<String>>,
    /// The id of the transaction open on the node, if any.
    pub(crate) open_txn: Mutex<Option<String>>,
    /// That transaction's state (applied when `None`).
    pub(crate) open_state: Mutex<Option<txn::OpenState>>,
    /// A test's own answers, asked first: `None` leaves a command to the node's.
    pub(crate) script: Mutex<Option<Script>>,
    /// What the agent collects, when not the capture.
    pub(crate) collected: Mutex<Option<String>>,
    /// The device a login's [`Remote::dial`] reaches behind this node, if one answers.
    pub(crate) behind: Mutex<Option<Arc<FakeNode>>>,
    /// Other nodes a [`FakeDial`] of this one reaches, by host.
    pub(crate) hosts: Mutex<BTreeMap<String, Arc<FakeNode>>>,
    /// The files `dd of=<path>` wrote from a stream (an upgrade's image).
    pub(crate) files: Mutex<BTreeMap<String, Vec<u8>>>,
    /// How many banner reads and logins fail before the node answers again (it reboots).
    pub(crate) down: AtomicU32,
}

/// A test's answers to commands, by argv.
pub(crate) type Script = Box<dyn FnMut(&[&str]) -> Option<Result<ExecOutput>> + Send>;

impl FakeNode {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            host_key: HostKey::parse(&ControllerKey::generate().unwrap().authorized_key().unwrap())
                .unwrap(),
            release: Mutex::new("DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='24.10.8'\n".to_owned()),
            authorized_keys: Mutex::default(),
            password: Mutex::new(PASSWORD.to_owned()),
            commands: Mutex::default(),
            gate: Mutex::default(),
            footprint: Mutex::default(),
            open_txn: Mutex::default(),
            open_state: Mutex::default(),
            script: Mutex::default(),
            collected: Mutex::default(),
            behind: Mutex::default(),
            hosts: Mutex::default(),
            files: Mutex::default(),
            down: AtomicU32::new(0),
        })
    }

    /// Another node: factory defaults (root without a password) unless told otherwise.
    pub(crate) fn factory() -> Arc<Self> {
        let node = Self::new();
        node.password.lock().unwrap().clear();
        node
    }

    /// Whether the node is down: counts one try of reaching it.
    fn is_down(&self) -> bool {
        self.down
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
    }

    pub(crate) fn commands(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .map(|argv| argv[0].clone())
            .collect()
    }

    fn run(&self, request: &ExecRequest) -> ExecOutput {
        let argv = &request.argv;
        self.commands.lock().unwrap().push(argv.clone());
        let ok = |stdout: &[u8]| ExecOutput {
            status: ExitStatus::Code(0),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        };
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        match argv.as_slice() {
            ["cat", "/etc/openwrt_release"] => ok(self.release.lock().unwrap().as_bytes()),
            ["uname", "-r"] => ok(b"6.6.93\n"),
            ["sh", "-c", script, "sh", line] if *script == INSTALL_KEY => {
                let mut keys = self.authorized_keys.lock().unwrap();
                if keys.lines().any(|known| known == *line) {
                    ok(b"present\n")
                } else {
                    keys.push_str(line);
                    keys.push('\n');
                    ok(b"added\n")
                }
            }
            ["passwd", "root"] => {
                let stdin = String::from_utf8(request.stdin.clone().unwrap().to_vec()).unwrap();
                let lines: Vec<_> = stdin.lines().collect();
                assert_eq!(lines.len(), 2, "the new password twice");
                assert_eq!(lines[0], lines[1]);
                *self.password.lock().unwrap() = lines[0].to_owned();
                ok(b"")
            }
            ["grep", _, _, "/usr/lib/opkg/status"] => ok(OPKG_STATUS.as_bytes()),
            ["sh", "-c", script] if *script == uniwrt_node::pkg::feeds::OPKG => {
                ok(format!("src/gz openwrt_core {FEED}\n").as_bytes())
            }
            ["ubus", "call", "system", "board"] => ok(BOARD.as_bytes()),
            ["sysupgrade", "-b", "-"] => ok(TARBALL),
            ["sh", "-c", script] if *script == script_of(&txn::status().request) => {
                let footprint = self.footprint.lock().unwrap();
                let state = match *self.open_state.lock().unwrap() {
                    Some(txn::OpenState::Confirmed) => "confirmed",
                    _ => "applied",
                };
                let open = self.open_txn.lock().unwrap().as_ref().map_or_else(
                    || "null".to_owned(),
                    |id| format!(r#"{{"id":"{id}","state":"{state}","remaining_s":90}}"#),
                );
                ok(match &*footprint {
                    Some(version) => {
                        format!(r#"{{"ok":{{"version":"{version}","open":{open},"last":null}}}}"#)
                    }
                    None => r#"{"ok":null}"#.to_owned(),
                }
                .as_bytes())
            }
            ["sh", "-c", script] if *script == script_of(&Footprint::get().install().request) => {
                if matches!(
                    *self.open_state.lock().unwrap(),
                    Some(txn::OpenState::Confirmed)
                ) {
                    *self.open_txn.lock().unwrap() = None;
                    *self.open_state.lock().unwrap() = None;
                }
                *self.footprint.lock().unwrap() = Some(Footprint::get().version().to_owned());
                ok(br#"{"ok":{}}"#)
            }
            ["sh", "-c", script] if *script == script_of(&txn::uninstall().request) => {
                let confirmed = matches!(
                    *self.open_state.lock().unwrap(),
                    Some(txn::OpenState::Confirmed)
                );
                if self.open_txn.lock().unwrap().is_some() && !confirmed {
                    return ExecOutput {
                        status: ExitStatus::Code(1),
                        stdout: br#"{"err":{"code":"busy","msg":"transaction j1 is open"}}"#
                            .to_vec(),
                        stderr: Vec::new(),
                    };
                }
                *self.open_txn.lock().unwrap() = None;
                *self.open_state.lock().unwrap() = None;
                *self.footprint.lock().unwrap() = None;
                ok(br#"{"ok":{}}"#)
            }
            ["sh", "-c", _, "sh", _, log, key, _] if *log == uniwrt_node::decommission::LOG => {
                let mut keys = self.authorized_keys.lock().unwrap();
                *keys = keys
                    .lines()
                    .filter(|line| line != key)
                    .fold(String::new(), |kept, line| kept + line + "\n");
                ok(b"started\n")
            }
            _ => ExecOutput {
                status: ExitStatus::Code(127),
                stdout: Vec::new(),
                stderr: b"not found".to_vec(),
            },
        }
    }
}

/// The script of an `sh -c` request.
fn script_of(request: &ExecRequest) -> String {
    request.argv[2].clone()
}

pub(crate) struct FakeDial(pub(crate) Arc<FakeNode>);

impl FakeDial {
    /// The node at `target`: one of [`FakeNode::hosts`], else this one.
    fn at(&self, target: &Target) -> Self {
        let other = self.0.hosts.lock().unwrap().get(&target.host).cloned();
        Self(other.unwrap_or_else(|| Arc::clone(&self.0)))
    }
}

impl Dial for FakeDial {
    fn banner<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            if self.at(target).0.is_down() {
                return Err(uniwrt_node::Error::Connect {
                    target: target.to_string(),
                    source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
                });
            }
            Ok(Some("SSH-2.0-dropbear_2024.86".to_owned()))
        })
    }

    fn probe<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<HostKey>> {
        Box::pin(async move { Ok(self.at(target).0.host_key.clone()) })
    }

    fn connect<'a>(
        &'a self,
        target: &'a Target,
        host_key: &'a HostKey,
        credential: &'a Credential,
    ) -> BoxFuture<'a, Result<Box<dyn Remote>>> {
        Box::pin(async move {
            let this = self.at(target);
            let gate = this.0.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if this.0.is_down() {
                return Err(uniwrt_node::Error::Connect {
                    target: target.to_string(),
                    source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
                });
            }
            if *host_key != this.0.host_key {
                return Err(uniwrt_node::Error::HostKeyMismatch {
                    target: target.to_string(),
                    presented: this.0.host_key.clone(),
                    pinned: host_key.clone(),
                });
            }
            let accepted = match credential {
                Credential::Password(password) => {
                    password.as_str() == this.0.password.lock().unwrap().as_str()
                }
                Credential::Key(key) => this
                    .0
                    .authorized_keys
                    .lock()
                    .unwrap()
                    .lines()
                    .any(|line| line == key.authorized_key().unwrap()),
            };
            if !accepted {
                return Err(uniwrt_node::Error::AuthRejected {
                    target: target.to_string(),
                    user: "root".to_owned(),
                    method: "password",
                });
            }
            Ok(Box::new(FakeRemote(Arc::clone(&this.0))) as Box<dyn Remote>)
        })
    }
}

pub(crate) struct FakeRemote(pub(crate) Arc<FakeNode>);

impl Remote for FakeRemote {
    fn exec(&self, request: ExecRequest) -> BoxFuture<'_, Result<ExecOutput>> {
        Box::pin(async move {
            // A package command through the controller's feed mirror answers as itself.
            let command = uniwrt_node::pkg::via::unwrap(&request.argv)
                .map_or(request.argv.as_slice(), |(_, _, command)| command);
            let argv: Vec<&str> = command.iter().map(String::as_str).collect();
            let scripted = self
                .0
                .script
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|script| script(&argv));
            if let Some(result) = scripted {
                self.0.commands.lock().unwrap().push(request.argv.clone());
                return result;
            }
            let mut request = request.clone();
            request.argv = command.to_vec();
            Ok(self.0.run(&request))
        })
    }

    fn collect<'a>(&'a self, _sets: &'a [Set]) -> BoxFuture<'a, Result<Collected>> {
        Box::pin(async {
            let collected = self.0.collected.lock().unwrap().clone();
            Ok(serde_json::from_str(collected.as_deref().unwrap_or(COLLECTED)).unwrap())
        })
    }

    fn stream<'a>(&'a self, argv: &'a [String]) -> BoxFuture<'a, Result<ExecStream>> {
        Box::pin(async move {
            let path = match argv {
                [dd, of, ..] if dd == "dd" => of.strip_prefix("of=").map(str::to_owned),
                _ => None,
            }
            .ok_or_else(|| uniwrt_node::Error::Protocol(format!("can't stream to {argv:?}")))?;
            self.0.commands.lock().unwrap().push(argv.to_vec());
            let (stream, source) = uniwrt_node::exec::pipe("dd", 1 << 20);
            let node = Arc::clone(&self.0);
            tokio::spawn(async move {
                let StreamSource { mut stdin, output } = source;
                let mut written = Vec::new();
                while let Some(data) = stdin.next().await {
                    written.extend_from_slice(&data);
                }
                node.files.lock().unwrap().insert(path, written);
                output.push(Output::Exit(ExitStatus::Code(0)));
            });
            Ok(stream)
        })
    }

    fn dial(&self) -> Option<Arc<dyn Dial>> {
        Some(Arc::new(Behind(Arc::clone(&self.0))))
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// What a fake login reaches through its node: the device behind it at the time, or nothing
/// answering.
struct Behind(Arc<FakeNode>);

impl Behind {
    fn device(&self, target: &Target) -> Result<FakeDial> {
        self.0
            .behind
            .lock()
            .unwrap()
            .as_ref()
            .map(|node| FakeDial(Arc::clone(node)))
            .ok_or_else(|| uniwrt_node::Error::Timeout {
                what: format!("connecting to {target}"),
                after: std::time::Duration::from_secs(3),
            })
    }
}

impl Dial for Behind {
    fn banner<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { self.device(target)?.banner(target).await })
    }

    fn probe<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Result<HostKey>> {
        Box::pin(async move { self.device(target)?.probe(target).await })
    }

    fn connect<'a>(
        &'a self,
        target: &'a Target,
        host_key: &'a HostKey,
        credential: &'a Credential,
    ) -> BoxFuture<'a, Result<Box<dyn Remote>>> {
        Box::pin(async move {
            self.device(target)?
                .connect(target, host_key, credential)
                .await
        })
    }
}

/// The nodes adopted, the nodes an apply moved, and the nodes no longer watched.
#[derive(Default)]
pub(crate) struct Watched(
    pub(crate) Mutex<Vec<(Node, HostKey, NodeFacts)>>,
    pub(crate) Mutex<Vec<Node>>,
    pub(crate) Mutex<Vec<uniwrt_core::NodeId>>,
);

impl Watch for Watched {
    fn watch(&self, node: Node, host_key: HostKey, facts: NodeFacts) -> BoxFuture<'_, ()> {
        self.0.lock().unwrap().push((node, host_key, facts));
        Box::pin(async {})
    }

    fn moved(&self, node: Node, _host_key: HostKey) -> BoxFuture<'_, ()> {
        self.1.lock().unwrap().push(node);
        Box::pin(async {})
    }

    fn unwatch(&self, node: uniwrt_core::NodeId) -> BoxFuture<'_, ()> {
        self.2.lock().unwrap().push(node);
        Box::pin(async {})
    }
}

pub(crate) struct Setup {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) store: Store,
    pub(crate) vault: Vault,
    pub(crate) key: ControllerKey,
    pub(crate) node: Arc<FakeNode>,
    pub(crate) watched: Arc<Watched>,
    pub(crate) jobs: Jobs,
    pub(crate) clock: Arc<ManualClock>,
    /// The way to the controller's feed mirror: off until a test turns it on.
    pub(crate) via: uniwrt_node::pkg::via::Via,
}

pub(crate) async fn setup(dial: bool) -> Setup {
    setup_timed(dial, crate::ApplyTiming::default()).await
}

/// [`setup`] with the apply's `timing`.
pub(crate) async fn setup_timed(dial: bool, timing: crate::ApplyTiming) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(Timestamp::from_unix_secs(1_793_059_200)));
    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let vault = Vault::open(&store, &MasterKey::generate().unwrap())
        .await
        .unwrap();
    let key = ControllerKey::generate().unwrap();
    let node = FakeNode::new();
    let watched = Arc::new(Watched::default());
    let via = uniwrt_node::pkg::via::Via::new(8443);
    let jobs = Jobs::start_with(
        JobsConfig {
            store: store.clone(),
            vault: vault.clone(),
            clock: clock.clone(),
            key: key.clone(),
            dial: dial.then(|| Arc::new(FakeDial(Arc::clone(&node))) as Arc<dyn Dial>),
            watch: Arc::clone(&watched) as Arc<dyn Watch>,
            via: via.clone(),
            own_files: OWN_FILES.iter().map(std::path::PathBuf::from).collect(),
        },
        timing,
    )
    .await
    .unwrap();
    Setup {
        via,
        _dir: dir,
        store,
        vault,
        key,
        node,
        watched,
        jobs,
        clock,
    }
}

impl Setup {
    pub(crate) fn request(&self, password: Option<&str>) -> AdoptRequest {
        AdoptRequest {
            target: Target::new("10.0.0.2", 22),
            host_key: self.node.host_key.clone(),
            password: password.map(|password| Zeroizing::new(password.to_owned())),
            remember_password: false,
            allow_unsupported_release: false,
            name: None,
            role: None,
            ztp: None,
            port: None,
            replace: None,
        }
    }

    /// Adopts and waits for the job to end; returns the updates announced, the last one first.
    pub(crate) async fn adopt(&self, request: AdoptRequest) -> (Job, Vec<Arc<Job>>) {
        let mut updates = self.jobs.subscribe();
        let started = self.jobs.adopt(request, None).await.unwrap();
        assert_eq!(started.state, JobState::Running);
        let mut seen = Vec::new();
        let job = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let job = updates.recv().await.unwrap();
                seen.push(Arc::clone(&job));
                if job.id == started.id && job.state != JobState::Running {
                    return job;
                }
            }
        })
        .await
        .expect("the job ends");
        assert_eq!(self.store.job(job.id).await.unwrap().as_ref(), Some(&*job));
        ((*job).clone(), seen)
    }
}

pub(crate) fn states(job: &Job) -> Vec<(StepName, StepState)> {
    job.steps
        .iter()
        .map(|step| (step.name, step.state))
        .collect()
}
