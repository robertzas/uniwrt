//! The blocklist sync over the simulated gateway: the engine's real migration, push and cleanup
//! commands run through the simulator's shell handling instead of a scripted fake, so the demo
//! and e2e exercise the same gateway path as a real node.

use std::{collections::BTreeMap, collections::BTreeSet, sync::Arc, time::Duration};

use bytes::Bytes;
use uniwrt_core::JobId;
use uniwrt_dns::{Blocklists, BoxFuture, Fetched, Source, Validators};
use uniwrt_model::{
    apply::{Applied, AppliedNode},
    blocklists::SyncState,
    facts::NodeFacts,
    node::NodeRole,
    site::{
        SiteConfig,
        blocking::{BLOCKLIST_CONF, BLOCKLIST_FILE, CONF_DIR_OPTION, CustomList, LEGACY_CONF_DIRS},
        node::{ManagedPackage, NodeConfig},
        revision::{NewRevision, RevisionKind},
    },
};
use uniwrt_node::{
    ExecRequest, ExitStatus, NodeLink as _,
    proto::ops::{Collect, Set},
};
use uniwrt_sim::{SimConfig, SimFleet};
use uniwrt_store::{ApplyRepo as _, NodeRepo as _, RevisionRepo as _, Store};

use super::{BlocklistConfig, BlocklistSync};
use crate::{Engine, EngineConfig, Identity};

const URL: &str = "https://lists.test/ads.txt";
const WAIT: Duration = Duration::from_secs(5);

struct Lists;

impl Source for Lists {
    fn fetch<'a>(
        &'a self,
        _url: &'a str,
        _validators: &'a Validators,
    ) -> BoxFuture<'a, Result<Fetched, uniwrt_dns::Error>> {
        Box::pin(async {
            Ok(Fetched::Body {
                body: Bytes::from_static(b"0.0.0.0 ads.example\n"),
                validators: Validators::default(),
            })
        })
    }
}

async fn exec(link: &uniwrt_sim::SimLink, argv: &[&str]) -> ExitStatus {
    let request = ExecRequest {
        argv: argv.iter().map(|&a| a.to_owned()).collect(),
        stdin: None,
        timeout: WAIT,
        max_output: 4096,
    };
    link.exec(request).await.unwrap().status
}

async fn services(link: &uniwrt_sim::SimLink) -> uniwrt_model::facts::BlocklistFacts {
    let sets = Collect {
        sets: vec![Set::Services],
    };
    let mut facts = NodeFacts::default();
    let _ = uniwrt_node::facts::apply(&link.request(&sets, WAIT).await.unwrap(), &mut facts);
    facts.services.blocklist
}

#[tokio::test(start_paused = true)]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end gateway migration scenario"
)]
async fn the_simulated_gateway_migrates_pushes_and_cleans_up_like_a_real_node() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(uniwrt_core::SystemClock);
    let fleet = SimFleet::spawn(
        &SimConfig {
            reboot_every: None,
            ..SimConfig::default()
        },
        clock.as_ref(),
    );
    let sim_node = fleet.nodes()[0].clone();
    assert_eq!(sim_node.role, NodeRole::Gateway);
    let link = fleet.link(0).unwrap();
    let legacy = LEGACY_CONF_DIRS[0];
    link.with_tool(|tool| {
        let mut dhcp = uniwrt_uci::parse("dhcp", &tool.files["dhcp"]).unwrap();
        let dnsmasq = dhcp
            .sections
            .iter_mut()
            .find(|section| section.kind == "dnsmasq")
            .unwrap();
        dnsmasq.set("confdir", format!("{legacy},*.conf"));
        tool.files.insert("dhcp".to_owned(), dhcp.to_file());
    });
    let legacy_servers = format!("{legacy}/blocklist.servers");
    let legacy_conf = format!("{legacy}/blocklist.conf");
    assert_eq!(
        exec(&link, &["mkdir", "-p", legacy]).await,
        ExitStatus::Code(0)
    );
    link.upload(&legacy_servers, Bytes::from_static(b"# old\n"), 0o644)
        .await
        .unwrap();
    link.upload(&legacy_conf, Bytes::new(), 0o644)
        .await
        .unwrap();
    assert_eq!(
        services(&link).await,
        uniwrt_model::facts::BlocklistFacts {
            sha256: None,
            domains: None,
            conf: true,
        }
    );

    let store = Store::open(dir.path().join("test.db"), clock.clone())
        .await
        .unwrap();
    let node = store
        .create_node(uniwrt_model::node::NewNode {
            name: sim_node.name.clone(),
            mac: sim_node.mac,
            board_name: sim_node.board_name.clone(),
            host: sim_node.host.clone(),
            port: 22,
            role: NodeRole::Gateway,
        })
        .await
        .unwrap()
        .id;
    let mut config = SiteConfig::defaults(None);
    let mut node_config = NodeConfig::new(node);
    node_config.managed = BTreeSet::from([ManagedPackage::Dhcp]);
    config.nodes = vec![node_config];
    let blocking = &mut config.services.blocking;
    blocking.enabled = true;
    blocking.lists.clear();
    blocking.custom = vec![CustomList {
        name: "Ads".to_owned(),
        url: URL.to_owned(),
    }];
    blocking.deny = vec!["own.example".to_owned()];
    let revision = store
        .commit_revision(
            NewRevision {
                base: None,
                kind: RevisionKind::Defaults,
                restored_from: None,
                author_id: None,
                author: None,
                message: "test".to_owned(),
                config,
            },
            Vec::new(),
        )
        .await
        .unwrap();
    store
        .record_applied(Applied {
            revision: revision.id,
            job: JobId::new(1),
            nodes: vec![AppliedNode {
                node,
                holds: true,
                host: None,
                packages: BTreeMap::default(),
            }],
        })
        .await
        .unwrap();
    let lists = Blocklists::open(dir.path().join("lists"), Arc::new(Lists))
        .await
        .unwrap();
    let engine = Engine::new(EngineConfig::default(), clock);
    let sync = BlocklistSync::start(
        &engine,
        store,
        lists,
        None,
        BlocklistConfig {
            tick_every: Duration::from_millis(20),
            repush: Duration::from_secs(60),
            timeout: WAIT,
            ..BlocklistConfig::default()
        },
    );
    engine
        .add(
            node,
            Identity {
                role: NodeRole::Gateway,
                mac: sim_node.mac,
            },
            link.clone(),
            None,
        )
        .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        engine.recollect(node);
        let state = sync.handle().state();
        if state.sync.state == SyncState::Synced {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{state:#?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        link.with_tool(|tool| {
            let dhcp = uniwrt_uci::parse("dhcp", &tool.files["dhcp"]).unwrap();
            dhcp.sections
                .iter()
                .find(|section| section.kind == "dnsmasq")
                .and_then(|section| section.option("confdir").map(str::to_owned))
        })
        .as_deref(),
        Some(CONF_DIR_OPTION)
    );
    sync.stop().await;
    engine.shutdown().await;

    // The legacy directory's controller files were cleaned up: with the new files removed and
    // the confdir back on the legacy path, nothing stale remains to report.
    assert_eq!(
        exec(&link, &["rm", "-f", BLOCKLIST_CONF, BLOCKLIST_FILE]).await,
        ExitStatus::Code(0)
    );
    link.with_tool(|tool| {
        let mut dhcp = uniwrt_uci::parse("dhcp", &tool.files["dhcp"]).unwrap();
        let dnsmasq = dhcp
            .sections
            .iter_mut()
            .find(|section| section.kind == "dnsmasq")
            .unwrap();
        dnsmasq.set("confdir", format!("{legacy},*.conf"));
        tool.files.insert("dhcp".to_owned(), dhcp.to_file());
    });
    assert_eq!(
        services(&link).await,
        uniwrt_model::facts::BlocklistFacts::default()
    );
    drop(fleet);
}
