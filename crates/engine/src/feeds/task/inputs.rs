//! Reading the mirror task's inputs: the settings, then (only while the mirror is on) the
//! inventories and the nodes' facts, reusing cached copies until a change or the store
//! interval asks for them again.

use std::{collections::BTreeMap, sync::Arc};

use tracing::warn;
use uniwrt_core::{NodeId, Timestamp};
use uniwrt_model::{facts::NodeFacts, feeds::MirrorSettings, inventory::Inventory};
use uniwrt_node::NodeLink;
use uniwrt_store::{FactsRepo, InventoryRepo, SettingsRepo};

use super::{STORE_RELOAD_EVERY, Task};

impl<L, R> Task<L, R>
where
    L: NodeLink,
    R: InventoryRepo + FactsRepo + SettingsRepo + 'static,
{
    /// Reads the settings, the inventories and the nodes' facts, and plans from them. With the
    /// mirror off only the settings and `via` follow the setting; nothing is read, looked up,
    /// planned or synced until it is turned on again. While it is on, the cached inventories
    /// and stored facts are reused unless `force_store`, a newly enabled setting,
    /// [`STORE_RELOAD_EVERY`], or an engine event asks for them again.
    pub(super) async fn reload(&mut self, force_store: bool) {
        let Some(settings) = self.read_settings().await else {
            return;
        };
        let was_enabled = self.read_settings.is_some_and(|s| s.enabled);
        self.read_settings = Some(settings);
        self.config.via.set(settings.enabled);
        self.settings.send_if_modified(|current| {
            let moved = *current != settings;
            *current = settings;
            moved
        });
        if !settings.enabled {
            self.reload_now = false;
            return;
        }
        let now = self.engine.context().clock.now();
        let store_due = self
            .store_read_at
            .is_none_or(|at| now.saturating_duration_since(at) >= STORE_RELOAD_EVERY);
        if (force_store || !was_enabled || store_due || self.inventories.is_none())
            && !self.read_store(now).await
        {
            return;
        }
        let nodes = self.collect_nodes();
        if self.look_up_next(&nodes) {
            let lookups = &self.lookups;
            self.plan = Some(crate::feeds::plan::plan(
                nodes.iter().map(|(node, facts, inventory)| {
                    let next = crate::feeds::next::running(facts)
                        .map_or(&[][..], |v| lookups.of(*node, v));
                    (&**facts, &**inventory, next)
                }),
                settings.whole_feeds,
            ));
        }
    }

    async fn read_settings(&self) -> Option<MirrorSettings> {
        match self.repo.setting(MirrorSettings::KEY).await {
            Ok(Some(value)) => Some(serde_json::from_value(value).unwrap_or_else(|err| {
                warn!(%err, "feed mirror: the settings don't read; the defaults apply");
                MirrorSettings::default()
            })),
            Ok(None) => Some(MirrorSettings::default()),
            Err(err) => {
                warn!(%err, "feed mirror: cannot read the settings");
                None
            }
        }
    }

    /// Reads the inventories and, for the nodes the engine doesn't watch, their stored facts;
    /// false when a read failed (the previous cache and plan stay).
    async fn read_store(&mut self, now: Timestamp) -> bool {
        let inventories = match self.repo.inventories().await {
            Ok(inventories) => inventories,
            Err(err) => {
                warn!(%err, "feed mirror: cannot read the inventories");
                return false;
            }
        };
        let inventories: Vec<(NodeId, Arc<Inventory>)> = inventories
            .into_iter()
            .map(|(node, inventory)| (node, Arc::new(inventory)))
            .collect();
        let mut stored_facts = BTreeMap::new();
        for (node, _) in &inventories {
            if self
                .engine
                .node(*node)
                .and_then(|view| view.facts)
                .is_some()
            {
                continue;
            }
            match self.repo.latest_facts(*node).await {
                Ok(Some(facts)) => {
                    stored_facts.insert(*node, Some(Arc::new(facts)));
                }
                Ok(None) => {
                    stored_facts.insert(*node, None);
                }
                Err(err) => {
                    warn!(%err, %node, "feed mirror: cannot read the node's facts");
                    return false;
                }
            }
        }
        self.inventories = Some(inventories);
        self.stored_facts = stored_facts;
        self.store_read_at = Some(now);
        self.reload_now = false;
        true
    }

    /// The nodes from the cached inventories and live facts (else cached stored facts), plus
    /// watched nodes without an inventory; reads missing feeds over their links as needed.
    fn collect_nodes(&mut self) -> Vec<(NodeId, Arc<NodeFacts>, Arc<Inventory>)> {
        let mut nodes: Vec<(NodeId, Arc<NodeFacts>, Arc<Inventory>)> = Vec::new();
        for (node, inventory) in self.inventories.iter().flatten() {
            let live = self.engine.node(*node).and_then(|view| view.facts);
            let facts = match live {
                Some(facts) => facts,
                None => match self.stored_facts.get(node).and_then(Clone::clone) {
                    Some(facts) => facts,
                    None => continue,
                },
            };
            nodes.push((*node, facts, Arc::clone(inventory)));
        }
        for (node, facts, inventory) in &nodes {
            if inventory.feeds.is_empty() {
                self.read_feeds(*node, facts);
            }
        }
        // Watched nodes without an inventory (none is stored before adoption reads it).
        self.unstored
            .retain(|node, _| nodes.iter().all(|(n, ..)| n != node));
        for (node, view) in self.engine.all() {
            let Some(facts) = view
                .facts
                .filter(|_| nodes.iter().all(|(n, ..)| *n != node))
            else {
                continue;
            };
            match self.unstored.get(&node) {
                Some(feeds) => {
                    let inventory = Arc::new(Inventory {
                        taken_at: facts.collected_at,
                        packages: Vec::new(),
                        feeds: feeds.clone(),
                    });
                    nodes.push((node, facts, inventory));
                }
                None => self.read_feeds(node, &facts),
            }
        }
        nodes
    }
}
