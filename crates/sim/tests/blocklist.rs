//! The DNS blocklist's push on the simulated gateway (D-133): uploads go to its `/tmp` once the
//! directory is there, the `services` set reports the list's header and the conf file, and
//! `rm -f` takes them away; uploads elsewhere are refused.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use bytes::Bytes;
use uniwrt_core::SystemClock;
use uniwrt_model::{
    blocklists::header,
    facts::{BlocklistFacts, NodeFacts},
    site::blocking::{BLOCKLIST_CONF, BLOCKLIST_FILE, CONF_DIR, CONF_DIR_OPTION, LEGACY_CONF_DIRS},
};
use uniwrt_node::{
    Error, ExecRequest, ExitStatus, NodeLink as _, facts,
    proto::ops::{Collect, Set},
};
use uniwrt_sim::{SimConfig, SimFleet, SimLink};

const WAIT: Duration = Duration::from_secs(5);
const RESTART_MARKER: &str = "/var/run/uniwrt-dnsmasq.d/.restarting";

async fn blocklist(link: &SimLink) -> BlocklistFacts {
    let sets = Collect {
        sets: vec![Set::Services],
    };
    let mut found = NodeFacts::default();
    let _ = facts::apply(&link.request(&sets, WAIT).await.unwrap(), &mut found);
    found.services.blocklist
}

async fn run(link: &SimLink, argv: &[&str]) -> ExitStatus {
    let request = ExecRequest {
        argv: argv.iter().map(|&a| a.to_owned()).collect(),
        stdin: None,
        timeout: WAIT,
        max_output: 4096,
    };
    link.exec(request).await.unwrap().status
}

/// Sets the main dnsmasq's `confdir` in the simulated gateway's `dhcp` package.
fn set_confdir(link: &SimLink, confdir: &str) {
    link.with_tool(|tool| {
        let mut dhcp = uniwrt_uci::parse("dhcp", &tool.files["dhcp"]).unwrap();
        let dnsmasq = dhcp
            .sections
            .iter_mut()
            .find(|section| section.kind == "dnsmasq")
            .unwrap();
        dnsmasq.set("confdir", confdir);
        tool.files.insert("dhcp".to_owned(), dhcp.to_file());
    });
}

async fn put_list(link: &SimLink) {
    let sha = "0a".repeat(32);
    let list = format!("{}\nserver=/ads.example/\n", header(&sha, 1));
    assert_eq!(
        run(link, &["mkdir", "-p", CONF_DIR]).await,
        ExitStatus::Code(0)
    );
    link.upload(BLOCKLIST_FILE, list.into(), 0o644)
        .await
        .unwrap();
    link.upload(
        BLOCKLIST_CONF,
        Bytes::from(format!("servers-file={BLOCKLIST_FILE}\n")),
        0o644,
    )
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_gateway_holds_the_pushed_list_until_it_is_removed() {
    let fleet = SimFleet::spawn(&SimConfig::default(), &SystemClock);
    let link = fleet.link(0).unwrap();
    assert_eq!(blocklist(&link).await, BlocklistFacts::default());
    set_confdir(&link, CONF_DIR_OPTION);

    let sha = "0a".repeat(32);
    let list = Bytes::from(format!("{}\nserver=/ads.example/\n", header(&sha, 1)));
    let missing = link.upload(BLOCKLIST_FILE, list.clone(), 0o644).await;
    assert!(matches!(missing, Err(Error::Remote { .. })), "{missing:?}");

    assert_eq!(
        run(&link, &["mkdir", "-p", CONF_DIR]).await,
        ExitStatus::Code(0)
    );
    assert_eq!(
        run(&link, &["chmod", "0755", CONF_DIR]).await,
        ExitStatus::Code(0)
    );
    link.upload(BLOCKLIST_FILE, list, 0o644).await.unwrap();
    let conf = Bytes::from(format!("servers-file={BLOCKLIST_FILE}\n"));
    link.upload(BLOCKLIST_CONF, conf, 0o644).await.unwrap();
    let signal = r#"{"name":"dnsmasq","signal":1}"#;
    let hup = ["ubus", "call", "service", "signal", signal];
    assert_eq!(run(&link, &hup).await, ExitStatus::Code(0));
    let restart = ["/etc/init.d/dnsmasq", "restart"];
    assert_eq!(run(&link, &restart).await, ExitStatus::Code(0));
    let held = BlocklistFacts {
        sha256: Some(sha),
        domains: Some(1),
        conf: true,
    };
    assert_eq!(blocklist(&link).await, held);

    // A pending migration restart (committed confdir, dnsmasq not restarted yet) hides the list
    // while reporting the stale files, as the real agent's collector does.
    link.upload(RESTART_MARKER, Bytes::new(), 0o644)
        .await
        .unwrap();
    assert_eq!(
        blocklist(&link).await,
        BlocklistFacts {
            sha256: None,
            domains: None,
            conf: true,
        }
    );
    assert_eq!(
        run(&link, &["rm", "-f", RESTART_MARKER]).await,
        ExitStatus::Code(0)
    );
    assert_eq!(blocklist(&link).await, held);

    let rm = ["rm", "-f", BLOCKLIST_CONF, BLOCKLIST_FILE];
    assert_eq!(run(&link, &rm).await, ExitStatus::Code(0));
    assert_eq!(blocklist(&link).await, BlocklistFacts::default());

    let elsewhere = link.upload("/etc/passwd", Bytes::new(), 0o644).await;
    assert!(
        matches!(elsewhere, Err(Error::Remote { .. })),
        "{elsewhere:?}"
    );
    assert_eq!(
        run(&link, &["rm", "-f", "/tmp/../etc/passwd"]).await,
        ExitStatus::Code(127)
    );
}

#[tokio::test(start_paused = true)]
async fn a_legacy_confdir_hides_the_new_files_and_reports_them_stale() {
    let fleet = SimFleet::spawn(&SimConfig::default(), &SystemClock);
    let link = fleet.link(0).unwrap();
    let legacy = LEGACY_CONF_DIRS[0];
    set_confdir(&link, &format!("{legacy},*.conf"));
    let legacy_servers = format!("{legacy}/blocklist.servers");
    assert_eq!(
        run(&link, &["mkdir", "-p", legacy]).await,
        ExitStatus::Code(0)
    );
    link.upload(
        &legacy_servers,
        Bytes::from_static(b"# uniwrt old\n"),
        0o644,
    )
    .await
    .unwrap();
    assert_eq!(
        blocklist(&link).await,
        BlocklistFacts {
            sha256: None,
            domains: None,
            conf: true,
        }
    );

    // Files at the new path are still not loaded while dnsmasq points at the legacy directory.
    put_list(&link).await;
    assert_eq!(
        blocklist(&link).await,
        BlocklistFacts {
            sha256: None,
            domains: None,
            conf: true,
        }
    );

    // Once the confdir names the new directory (and no restart is pending), the new list is
    // reported; with only legacy files left, an inactive confdir still reports stale files.
    set_confdir(&link, CONF_DIR_OPTION);
    let held = blocklist(&link).await;
    assert_eq!(held.sha256, Some("0a".repeat(32)));
    assert_eq!((held.domains, held.conf), (Some(1), true));
    set_confdir(&link, &format!("{legacy},*.conf"));
    assert!(blocklist(&link).await.sha256.is_none());
    assert_eq!(
        blocklist(&link).await,
        BlocklistFacts {
            sha256: None,
            domains: None,
            conf: true,
        }
    );
}
