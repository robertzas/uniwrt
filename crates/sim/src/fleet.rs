//! [`SimFleet`]: the world, a link per node, and the driver task that advances the world one
//! second per second of tokio's clock. Each second it pushes what the agents would: the
//! notifications of the topics they subscribed to, the ticks that are due, and the log
//! batches of a follow. A node that reboots drops its link, is retried with backoff while it
//! is down, and comes back with a new agent that remembers nothing.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use serde_json::value::to_raw_value;
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};
use uniwrt_core::{Clock, MacAddr};
use uniwrt_model::node::NodeRole;
use uniwrt_node::{
    AgentEvent, AgentState, LinkState,
    proto::ops::{LogMode, Set},
};

use crate::{
    SimConfig,
    backoff::{self, Backoff},
    link::{LinkFaults, Session, SimLink, collect_with_faults},
    render::{self, commands::Disk},
    world::{Happening, What, World},
};

/// Pushes a receiver may fall behind by before it skips ahead.
const PUSH_CAPACITY: usize = 256;

/// A node of the fleet, as it would be adopted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimNode {
    pub name: String,
    pub mac: MacAddr,
    pub role: NodeRole,
    pub model: String,
    pub board_name: String,
    /// Its LAN address.
    pub host: String,
}

/// The simulated fleet. Dropping it stops the world; its links then stay where they were.
pub struct SimFleet {
    shared: Arc<Shared>,
    driver: JoinHandle<()>,
}

pub(crate) struct Shared {
    world: Mutex<World>,
    pub(crate) nodes: Vec<Channel>,
}

pub(crate) struct Channel {
    pub(crate) state: watch::Sender<LinkState>,
    pub(crate) pushes: broadcast::Sender<AgentEvent>,
    session: Mutex<Session>,
    connection: Mutex<Connection>,
    /// Injectable link faults (`SimLink::fail_collect`, delays).
    pub(crate) faults: Mutex<LinkFaults>,
    /// This node's reconnect backoff, seeded from the fleet's seed.
    backoff: Mutex<Backoff>,
    /// What survives reboots: `authorized_keys`, the transaction tool.
    pub(crate) disk: Mutex<Disk>,
}

/// Where the controller's connection to a node stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    Up {
        since_ms: i64,
    },
    /// Down; the next attempt is at world ms `at_ms`.
    Retrying {
        at_ms: i64,
        attempt: u32,
    },
    Connecting {
        attempt: u32,
    },
    /// Logged in; the agent is starting.
    Starting,
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

impl SimFleet {
    /// Builds the world `config` describes, starting at `clock`'s now, and runs it on tokio's
    /// clock. Must be called within a tokio runtime.
    pub fn spawn(config: &SimConfig, clock: &dyn Clock) -> Self {
        let mut world = World::new(config, clock.now());
        let now_ms = world.now_ms();
        let nodes: Vec<_> = (0..world.nodes.len())
            .map(|node| Channel {
                state: watch::channel(running(&world, node)).0,
                pushes: broadcast::channel(PUSH_CAPACITY).0,
                session: Mutex::new(Session::default()),
                connection: Mutex::new(Connection::Up { since_ms: now_ms }),
                faults: Mutex::new(LinkFaults::default()),
                backoff: Mutex::new(Backoff::for_retry(backoff::seed(config.seed, node))),
                disk: Mutex::new(Disk::of(&world, node, config.factory)),
            })
            .collect();
        for (node, channel) in nodes.iter().enumerate() {
            let mut disk = lock(&channel.disk);
            if let Some(wiring) = disk.rewired() {
                world.nodes[node].wiring = wiring;
            }
            if let Some((wireless, network)) = disk.configured() {
                crate::world::apply_config(
                    &mut world.nodes[node],
                    wireless.as_deref(),
                    network.as_deref(),
                );
            }
        }
        let shared = Arc::new(Shared {
            world: Mutex::new(world),
            nodes,
        });
        let driver = tokio::spawn({
            let shared = Arc::clone(&shared);
            async move {
                let mut second = tokio::time::interval(Duration::from_secs(1));
                second.tick().await;
                loop {
                    second.tick().await;
                    shared.step();
                }
            }
        });
        Self { shared, driver }
    }

    /// The house's nodes, the gateway first (not the bench device: [`bench`](Self::bench)).
    pub fn nodes(&self) -> Vec<SimNode> {
        let world = self.shared.world();
        world
            .nodes
            .iter()
            .filter(|node| !node.bench)
            .map(|node| SimNode {
                name: node.name.clone(),
                mac: node.mac,
                role: if node.gateway {
                    NodeRole::Gateway
                } else {
                    NodeRole::Ap
                },
                model: node.model.name.to_owned(),
                board_name: node.model.board_name.to_owned(),
                host: node.ip.to_string(),
            })
            .collect()
    }

    /// What the nodes hold now, in the order of [`nodes`](Self::nodes): their facts and
    /// `/etc/config`, as a brownfield import reads them (the demo's first revision).
    pub fn brownfield(&self) -> Vec<crate::Brownfield> {
        crate::brownfield::of(&self.shared.world())
    }

    /// The link of the `index`-th node of [`nodes`](Self::nodes).
    pub fn link(&self, index: usize) -> Option<SimLink> {
        let house = index < self.shared.nodes.len() && !self.shared.world().is_bench(index);
        house.then(|| SimLink {
            shared: Arc::clone(&self.shared),
            node: index,
        })
    }

    /// The link of the factory-default device on the gateway's adoption port
    /// ([`SimConfig::bench`]).
    pub fn bench(&self) -> Option<SimLink> {
        let node = self.shared.world().bench.as_ref()?.node;
        Some(SimLink {
            shared: Arc::clone(&self.shared),
            node,
        })
    }

    /// Reboots the `index`-th node, an access point that is up; `false` otherwise.
    pub fn reboot(&self, index: usize) -> bool {
        let mut world = self.shared.world();
        let mut happenings = Vec::new();
        let rebooted = world.reboot(index, &mut happenings);
        self.shared.dispatch(&world, &happenings);
        rebooted
    }
}

impl Drop for SimFleet {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

impl Shared {
    pub(crate) fn world(&self) -> MutexGuard<'_, World> {
        lock(&self.world)
    }

    pub(crate) fn session(&self, node: usize) -> MutexGuard<'_, Session> {
        lock(&self.nodes[node].session)
    }

    /// One second of the world, and what the agents push about it.
    pub(crate) fn step(&self) {
        let mut world = self.world();
        for node in 0..self.nodes.len() {
            let mut disk = lock(&self.nodes[node].disk);
            world.nodes[node].steers = disk.steers();
            if let Some(wiring) = disk.rewired() {
                world.nodes[node].wiring = wiring;
            }
            if let Some((wireless, network)) = disk.configured() {
                crate::world::apply_config(
                    &mut world.nodes[node],
                    wireless.as_deref(),
                    network.as_deref(),
                );
            }
            if world.nodes[node].gateway {
                disk.query_log(world.nodes[node].booted_ms, |log| world.set_query_log(log));
            }
        }
        if let Some(bench) = world.bench.as_mut() {
            let files = &lock(&self.nodes[bench.node].disk).tool.files;
            bench.dhcp = render::config::lan_addresses(files).is_empty();
        }
        let happenings = world.step();
        self.dispatch(&world, &happenings);
        for node in 0..self.nodes.len() {
            let mut disk = lock(&self.nodes[node].disk);
            let Disk {
                tool, hand_edit, ..
            } = &mut *disk;
            hand_edit.step(tool, world.now_ms() / 1000);
            tool.tick(render::commands::now(&world.nodes[node], world.now_ms()));
            follow_bounces(&mut world, node, &mut disk);
            drop(disk);
            self.connect(&world, node);
            if matches!(*lock(&self.nodes[node].connection), Connection::Up { .. }) {
                self.push_due(&world, node);
            }
        }
    }

    pub(crate) fn dispatch(&self, world: &World, happenings: &[Happening]) {
        for happening in happenings {
            let node = happening.node;
            if happening.what == What::Down {
                self.drop_link(world, node);
                continue;
            }
            let Some((topic, name, data)) = render::notification(world, happening) else {
                continue;
            };
            let up = matches!(*lock(&self.nodes[node].connection), Connection::Up { .. });
            if up && self.session(node).topics.contains(&topic) {
                self.push(
                    node,
                    AgentEvent::Event {
                        topic: name,
                        ts: Some(happening.at),
                        data: raw(&data),
                    },
                );
            }
        }
    }

    /// Drops the link when the node goes down: the next attempt is after the seeded, jittered
    /// backoff, which starts over over once a connection stayed up long enough.
    fn drop_link(&self, world: &World, node: usize) {
        *self.session(node) = Session::default();
        let now_ms = world.now_ms();
        let mut backoff = lock(&self.nodes[node].backoff);
        let mut connection = lock(&self.nodes[node].connection);
        if let Connection::Up { since_ms } = *connection
            && now_ms.saturating_sub(since_ms) >= millis(backoff::stable_after())
        {
            backoff.reset();
        }
        let delay = backoff.next_delay();
        *connection = Connection::Retrying {
            at_ms: now_ms.saturating_add(millis(delay)),
            attempt: 1,
        };
        self.nodes[node].state.send_replace(LinkState::Down {
            error: "connection lost: Connection reset by peer".to_owned(),
            retry_at: world.now().saturating_add(delay),
        });
    }

    /// Advances the connection to a node that is not up by one stage.
    fn connect(&self, world: &World, node: usize) {
        let mut backoff = lock(&self.nodes[node].backoff);
        let mut connection = lock(&self.nodes[node].connection);
        let state = &self.nodes[node].state;
        let now_ms = world.now_ms();
        *connection = match *connection {
            Connection::Retrying { at_ms, attempt } if now_ms >= at_ms => {
                state.send_replace(LinkState::Connecting { attempt });
                Connection::Connecting { attempt }
            }
            Connection::Up { .. } | Connection::Retrying { .. } => return,
            Connection::Connecting { .. } if world.nodes[node].up() => {
                state.send_replace(LinkState::Up {
                    since: world.now(),
                    agent: AgentState::Starting,
                });
                Connection::Starting
            }
            Connection::Connecting { attempt } => {
                let delay = backoff.next_delay();
                state.send_replace(LinkState::Down {
                    error: "cannot connect: No route to host".to_owned(),
                    retry_at: world.now().saturating_add(delay),
                });
                Connection::Retrying {
                    at_ms: now_ms.saturating_add(millis(delay)),
                    attempt: attempt + 1,
                }
            }
            Connection::Starting => {
                state.send_replace(running(world, node));
                Connection::Up { since_ms: now_ms }
            }
        };
    }

    /// The ticks and the log batch that are due.
    fn push_due(&self, world: &World, node: usize) {
        let now_ms = world.now_ms();
        let faults = lock(&self.nodes[node].faults).clone();
        let mut pushes = Vec::new();
        {
            let mut session = self.session(node);
            for (&interval, tick) in &mut session.ticks {
                if tick.due_ms <= now_ms {
                    let sets: Vec<Set> = tick.sets.iter().copied().collect();
                    let disk = lock(&self.nodes[node].disk);
                    let body = collect_with_faults(world, node, &sets, &disk, &faults);
                    pushes.push(AgentEvent::Tick(raw(&body)));
                    tick.due_ms = (tick.due_ms + interval as i64).max(now_ms + 1);
                }
            }
            if let Some(log) = &mut session.log
                && log.due_ms <= now_ms
            {
                log.due_ms = (log.due_ms + log.interval_ms as i64).max(now_ms + 1);
                let records = &world.nodes[node].logd.records;
                let fresh: Vec<_> = records.iter().filter(|r| r.id > log.after_id).collect();
                if let Some(last) = fresh.last() {
                    let first = fresh[0].id;
                    let dropped = first.saturating_sub(log.after_id + 1);
                    let batch = match log.mode {
                        LogMode::Stream => render::log_lines(&fresh),
                        LogMode::Poll | LogMode::Off => render::log_entries(&fresh, dropped),
                    };
                    log.after_id = last.id;
                    pushes.push(AgentEvent::Event {
                        topic: "log".to_owned(),
                        ts: Some(world.now()),
                        data: raw(&batch),
                    });
                }
            }
        }
        for push in pushes {
            self.push(node, push);
        }
    }

    fn push(&self, node: usize, event: AgentEvent) {
        // Nobody listening is fine.
        let _ = self.nodes[node].pushes.send(event);
    }
}

/// Once the gateway's ports bounced (the tool's `bounce`, or a rollback's), the hosts behind
/// them asked for a lease again: the LAN is where `lan`'s first address is now (D-081).
pub(crate) fn follow_bounces(world: &mut World, node: usize, disk: &mut Disk) {
    let bounces = disk.tool.bounced.len();
    if !world.nodes[node].gateway || bounces == disk.bounces_followed {
        return;
    }
    disk.bounces_followed = bounces;
    if let Some(&gateway) = render::config::lan_addresses(&disk.tool.files).first() {
        world.renumber(gateway);
    }
}

fn running(world: &World, node: usize) -> LinkState {
    LinkState::Up {
        since: world.now(),
        agent: AgentState::Running(render::hello(world, node)),
    }
}

fn raw(value: &serde_json::Value) -> Arc<serde_json::value::RawValue> {
    // A Value always encodes; the default (null) is never used.
    Arc::from(to_raw_value(value).unwrap_or_default())
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
