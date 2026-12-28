//! [`Fleet`]: the engine as its readers see it, whatever the link type, so the API holds one
//! `Arc<dyn Fleet>` while the server runs `Engine<FleetLink>` (D-041).

use std::{future::Future, pin::Pin, sync::Arc};

use tokio::sync::broadcast;
use uniwrt_clients::{Client, Detail};
use uniwrt_core::{MacAddr, NodeId};
use uniwrt_model::client::ClientRecord;
use uniwrt_node::{
    ExecOutput, ExecRequest, ExecStream, NodeLink, PtySize, Terminal,
    proto::ops::{Tailscale, TailscaleAnswer},
};
use uniwrt_topo::Topology;

use crate::{Engine, Event, Identity, Interest, NodeView};

/// The engine's link-free face: the live state, the topology, the clients, the bus and
/// interest.
pub trait Fleet: Send + Sync + 'static {
    /// See [`Engine::all`].
    fn all(&self) -> Vec<(NodeId, NodeView)>;
    /// See [`Engine::node`].
    fn node(&self, node: NodeId) -> Option<NodeView>;
    /// See [`Engine::focus`].
    fn focus(&self, node: NodeId) -> Option<Interest>;
    /// See [`Engine::subscribe`].
    fn subscribe(&self) -> broadcast::Receiver<Event>;
    /// See [`Engine::topology`].
    fn topology(&self) -> Arc<Topology>;
    /// See [`Engine::clients`].
    fn clients(&self) -> Vec<Arc<Client>>;
    /// See [`Engine::clients_generation`].
    fn clients_generation(&self) -> u64 {
        0
    }
    /// See [`Engine::clients_snapshot`].
    fn clients_snapshot(&self) -> (u64, Vec<Arc<Client>>) {
        (self.clients_generation(), self.clients())
    }
    /// See [`Engine::client`].
    fn client(&self, mac: MacAddr) -> Option<Detail>;
    /// See [`Engine::rename_client`].
    fn rename_client(&self, mac: MacAddr, alias: Option<String>) -> Option<ClientRecord>;
    /// The alias on the client's own record, not one inherited from its randomized group; `None`
    /// for an unknown client. See [`uniwrt_clients::Book::explicit_alias`].
    fn client_own_alias(&self, mac: MacAddr) -> Option<Option<String>> {
        self.client(mac).map(|detail| detail.client.alias.clone())
    }
    /// Changes a client's alias if its own alias is still `expected` (a rollback CAS); `None`
    /// for an unknown client or one whose alias changed meanwhile. See
    /// [`uniwrt_clients::Book::restore_alias`].
    fn restore_client_alias(
        &self,
        mac: MacAddr,
        expected: Option<&str>,
        alias: Option<String>,
    ) -> Option<ClientRecord> {
        if self.client(mac)?.client.alias.as_deref() != expected {
            return None;
        }
        self.rename_client(mac, alias)
    }
    /// See [`Engine::block_client`].
    fn block_client(&self, mac: MacAddr, blocked: bool, by: Option<String>)
    -> Option<ClientRecord>;
    /// See [`Engine::identify`].
    fn identify(&self, node: NodeId, identity: Identity) -> bool;
    /// Runs a command on `node` over its link ([`NodeLink::exec`]); a node the engine doesn't
    /// watch is disconnected.
    fn exec(&self, node: NodeId, request: ExecRequest) -> Exec<'_>;
    /// Starts a long-running command on `node` over its link ([`NodeLink::stream`]); a node
    /// the engine doesn't watch is disconnected.
    fn stream(&self, node: NodeId, argv: Vec<String>) -> Stream<'_>;
    /// Starts a login shell on a pseudo-terminal of `size` on `node` over its link
    /// ([`NodeLink::terminal`], D-141); a node the engine doesn't watch is disconnected.
    fn terminal(&self, node: NodeId, size: PtySize) -> TerminalStart<'_>;
    /// Sends the `tailscale` op to `node` (D-140), waiting up to [`crate::TAILSCALE_TIMEOUT`];
    /// a node the engine doesn't watch is disconnected.
    fn tailscale(&self, node: NodeId, request: Tailscale) -> TailscaleCall<'_>;
}

/// What [`Fleet::tailscale`] answers.
pub type TailscaleCall<'a> =
    Pin<Box<dyn Future<Output = uniwrt_node::Result<TailscaleAnswer>> + Send + 'a>>;

/// What [`Fleet::stream`] answers.
pub type Stream<'a> = Pin<Box<dyn Future<Output = uniwrt_node::Result<ExecStream>> + Send + 'a>>;

/// What [`Fleet::terminal`] answers.
pub type TerminalStart<'a> =
    Pin<Box<dyn Future<Output = uniwrt_node::Result<Terminal>> + Send + 'a>>;

/// What [`Fleet::exec`] answers.
pub type Exec<'a> = Pin<Box<dyn Future<Output = uniwrt_node::Result<ExecOutput>> + Send + 'a>>;

impl<L: NodeLink> Fleet for Engine<L> {
    fn all(&self) -> Vec<(NodeId, NodeView)> {
        Self::all(self)
    }

    fn node(&self, node: NodeId) -> Option<NodeView> {
        Self::node(self, node)
    }

    fn focus(&self, node: NodeId) -> Option<Interest> {
        Self::focus(self, node)
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        Self::subscribe(self)
    }

    fn topology(&self) -> Arc<Topology> {
        Self::topology(self)
    }

    fn clients(&self) -> Vec<Arc<Client>> {
        Self::clients(self)
    }

    fn clients_generation(&self) -> u64 {
        Self::clients_generation(self)
    }

    fn clients_snapshot(&self) -> (u64, Vec<Arc<Client>>) {
        Self::clients_snapshot(self)
    }

    fn client(&self, mac: MacAddr) -> Option<Detail> {
        Self::client(self, mac)
    }

    fn rename_client(&self, mac: MacAddr, alias: Option<String>) -> Option<ClientRecord> {
        Self::rename_client(self, mac, alias)
    }

    fn client_own_alias(&self, mac: MacAddr) -> Option<Option<String>> {
        self.context().clients().explicit_alias(mac)
    }

    fn restore_client_alias(
        &self,
        mac: MacAddr,
        expected: Option<&str>,
        alias: Option<String>,
    ) -> Option<ClientRecord> {
        let ctx = self.context();
        let (record, changes) = ctx.clients().restore_alias(mac, expected, alias)?;
        ctx.publish_clients(changes);
        Some(record)
    }

    fn block_client(
        &self,
        mac: MacAddr,
        blocked: bool,
        by: Option<String>,
    ) -> Option<ClientRecord> {
        Self::block_client(self, mac, blocked, by)
    }

    fn identify(&self, node: NodeId, identity: Identity) -> bool {
        Self::identify(self, node, identity)
    }

    fn exec(&self, node: NodeId, request: ExecRequest) -> Exec<'_> {
        let link = self.link(node);
        Box::pin(async move {
            match link {
                Some(link) => link.exec(request).await,
                None => Err(uniwrt_node::Error::Disconnected {
                    what: request.argv.first().cloned().unwrap_or_default(),
                }),
            }
        })
    }

    fn stream(&self, node: NodeId, argv: Vec<String>) -> Stream<'_> {
        let link = self.link(node);
        Box::pin(async move {
            match link {
                Some(link) => link.stream(argv).await,
                None => Err(uniwrt_node::Error::Disconnected {
                    what: argv.first().cloned().unwrap_or_default(),
                }),
            }
        })
    }

    fn terminal(&self, node: NodeId, size: PtySize) -> TerminalStart<'_> {
        let link = self.link(node);
        Box::pin(async move {
            match link {
                Some(link) => link.terminal(size).await,
                None => Err(uniwrt_node::Error::Disconnected {
                    what: "a terminal".to_owned(),
                }),
            }
        })
    }

    fn tailscale(&self, node: NodeId, request: Tailscale) -> TailscaleCall<'_> {
        let link = self.link(node);
        Box::pin(async move {
            match link {
                Some(link) => link.request(&request, crate::TAILSCALE_TIMEOUT).await,
                None => Err(uniwrt_node::Error::Disconnected {
                    what: "tailscale".to_owned(),
                }),
            }
        })
    }
}
