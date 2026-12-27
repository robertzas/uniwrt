//! Injectable faults on a [`SimLink`](super::SimLink) and the collect answers they shape. Tests
//! opt in to delayed ops and commands (their timeouts fire when the delay is longer) and to
//! failed collect sets (the other sets still arrive, as the agent reports a failed set).

use std::{collections::BTreeMap, time::Duration};

use serde_json::{Value, json};
use uniwrt_node::proto::{RemoteError, ops::Set};

use super::SimLink;
use crate::{fleet::lock, render};

/// Injectable network faults for one simulated node (tests only; default none).
#[derive(Debug, Clone, Default)]
pub struct LinkFaults {
    /// Delay before answering an agent op (`call`); the caller's `timeout` fires first when it
    /// is no longer than the delay.
    pub op_delays: BTreeMap<String, Duration>,
    /// Delays before running a command whose argv starts with the prefix, through `exec` or the
    /// agent's `exec` op.
    pub command_delays: Vec<(Vec<String>, Duration)>,
    /// Collect sets that fail with these errors instead of arriving; the other requested sets
    /// still arrive, as `node-agent/collect.uc` reports a failed set.
    pub collect_errors: BTreeMap<Set, RemoteError>,
}

impl SimLink {
    /// This node's injectable faults, as they are now.
    pub fn faults(&self) -> LinkFaults {
        lock(&self.shared.nodes[self.node].faults).clone()
    }

    /// Replaces this node's injectable faults.
    pub fn set_faults(&self, faults: LinkFaults) {
        *lock(&self.shared.nodes[self.node].faults) = faults;
    }

    /// Clears every fault on this node.
    pub fn clear_faults(&self) {
        self.set_faults(LinkFaults::default());
    }

    /// Delays answers to agent op `op` by `delay` (the caller's timeout can fire first).
    pub fn delay_op(&self, op: &str, delay: Duration) {
        lock(&self.shared.nodes[self.node].faults)
            .op_delays
            .insert(op.to_owned(), delay);
    }

    /// Delays running commands whose argv starts with `prefix` by `delay`.
    pub fn delay_command(&self, prefix: &[&str], delay: Duration) {
        let prefix = prefix.iter().map(|s| (*s).to_owned()).collect();
        lock(&self.shared.nodes[self.node].faults)
            .command_delays
            .push((prefix, delay));
    }

    /// Makes a `collect` of `set` fail with `code` and `msg`, leaving the other sets to arrive.
    pub fn fail_collect(&self, set: Set, code: &str, msg: &str) {
        lock(&self.shared.nodes[self.node].faults)
            .collect_errors
            .insert(
                set,
                RemoteError {
                    code: code.to_owned(),
                    msg: msg.to_owned(),
                },
            );
    }

    /// Runs `f` with this node's transaction tool (`/etc/config`, its services and faults): a
    /// hook for tests exercising the tool through the link or the API's demo dial.
    pub fn with_tool<R>(&self, f: impl FnOnce(&mut crate::txn::Tool) -> R) -> R {
        let mut disk = lock(&self.shared.nodes[self.node].disk);
        f(&mut disk.tool)
    }

    /// Replaces this node's transaction tool faults (busy, delayed states, check/install/reload
    /// failures).
    pub fn set_txn_faults(&self, faults: crate::txn::Faults) {
        self.with_tool(|tool| tool.faults = faults);
    }

    /// This node's transaction tool faults.
    pub fn txn_faults(&self) -> crate::txn::Faults {
        self.with_tool(|tool| tool.faults.clone())
    }
}

/// A `collect` answer with the node's injected collect errors split out of `sets`.
pub(crate) fn collect_with_faults(
    world: &crate::world::World,
    node: usize,
    sets: &[Set],
    disk: &render::commands::Disk,
    faults: &LinkFaults,
) -> Value {
    let mut body = render::collect(world, node, sets, disk);
    if faults.collect_errors.is_empty() {
        return body;
    }
    let failed: Vec<(&str, &RemoteError)> = faults
        .collect_errors
        .iter()
        .filter(|(set, _)| {
            body.get("sets")
                .and_then(Value::as_object)
                .is_some_and(|gathered| gathered.contains_key(set.as_str()))
        })
        .map(|(&set, error)| (set.as_str(), error))
        .collect();
    if failed.is_empty() {
        return body;
    }
    if let Some(gathered) = body.get_mut("sets").and_then(Value::as_object_mut) {
        for (name, _) in &failed {
            gathered.remove(*name);
        }
    }
    if let Some(errors) = body.get_mut("errors").and_then(Value::as_object_mut) {
        for (name, error) in failed {
            errors.insert(
                name.to_owned(),
                json!({"code": error.code, "msg": error.msg}),
            );
        }
    }
    body
}
