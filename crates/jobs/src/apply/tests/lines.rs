//! Backup lines at access points through the apply (D-169) over the scripted fleet: a line
//! comes on at its AP, which installs its USB tether's drivers first, before the gateway's WAN
//! round has mwan3 track it; and it comes off its AP in the Lines round, once the WAN round has
//! taken it out of mwan3.

use std::sync::{Arc, Mutex};

use uniwrt_model::{
    job::{JobState, StepName, StepState},
    node::NodeRole,
    site::{
        gateway::BackupProto,
        lines::{ApLine, Uplink},
    },
};

use super::{
    fleet::{Fleet, output},
    rounds::{applied, edit, step},
};

const GW: (NodeRole, &str) = (NodeRole::Gateway, "192.168.1.1");
const AP: (NodeRole, &str) = (NodeRole::Ap, "192.168.1.21");

/// Node `i`'s package manager, which starts with nothing from the feeds; the commands it ran.
fn packages(fleet: &Fleet, i: usize) -> Arc<Mutex<Vec<String>>> {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let log = ran.clone();
    *fleet.fake(i).exec_hook.lock().unwrap() = Some(Box::new(move |tool, argv| {
        let line = argv.join(" ");
        match argv[0].as_str() {
            "grep" if argv.last().is_some_and(|f| f == "/usr/lib/opkg/status") => Some(output(
                0,
                "Package: base-files\nVersion: 1\nStatus: install user installed\n",
            )),
            "opkg" => {
                if argv[1] == "install" && argv.iter().any(|p| p == "mwan3") {
                    tool.services.insert("mwan3".to_owned(), true);
                }
                log.lock().unwrap().push(line);
                Some(output(0, ""))
            }
            init if init.starts_with("/etc/init.d/") => {
                if argv[1] == "disable" {
                    let service = init.trim_start_matches("/etc/init.d/").to_owned();
                    tool.services.insert(service, false);
                }
                Some(output(0, ""))
            }
            _ => None,
        }
    }));
    ran
}

/// A fleet holding its first revision, its package managers scripted.
async fn fleet() -> (Fleet, [Arc<Mutex<Vec<String>>>; 2]) {
    let fleet = applied(&[GW, AP]).await;
    let ran = [packages(&fleet, 0), packages(&fleet, 1)];
    (fleet, ran)
}

/// Adds a USB tether's line at the AP.
async fn add_line(fleet: &Fleet) {
    let ap = fleet.nodes[1].0.id;
    edit(fleet, |site| {
        site.wan.lines.push(ApLine {
            id: 1,
            node: ap,
            vlan: 4093,
            uplink: Uplink::Usb {
                device: "usb0".to_owned(),
            },
            proto: BackupProto::Dhcp,
        });
    })
    .await;
}

/// The nodes that applied a transaction since `from`, in order.
fn applies(fleet: &Fleet, from: usize) -> Vec<String> {
    fleet.journal()[from..]
        .iter()
        .filter_map(|line| line.strip_suffix(" apply"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_line_comes_on_at_its_ap_before_the_gateway_tracks_it() {
    let (fleet, ran) = fleet().await;
    add_line(&fleet).await;
    let plan = fleet.jobs.plan().await.unwrap();
    let ap = plan.nodes.iter().find(|n| n.role == NodeRole::Ap).unwrap();
    assert_eq!(
        ap.installs,
        ["kmod-usb-net-rndis", "kmod-usb-net-cdc-ether"]
    );
    assert!(plan.nodes.iter().any(|n| n.wan_last), "{plan:?}");

    let from = fleet.journal().len();
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert_eq!(step(&job, StepName::Install), StepState::Done);
    assert_eq!(step(&job, StepName::Wan), StepState::Done);
    assert_eq!(step(&job, StepName::Lines), StepState::Skipped);
    assert_eq!(
        *ran[1].lock().unwrap(),
        [
            "opkg update",
            "opkg install kmod-usb-net-rndis kmod-usb-net-cdc-ether"
        ]
    );
    assert!(
        ran[0]
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "opkg install mwan3")
    );
    // The AP's part with the fleet's first transaction, mwan3's in the WAN's after it.
    assert_eq!(
        applies(&fleet, from),
        ["192.168.1.21", "192.168.1.1", "192.168.1.1"]
    );
    let network = fleet.fake(1).file("network").unwrap();
    assert!(network.contains("config interface 'uw_tr'"), "{network}");
    let network = fleet.fake(0).file("network").unwrap();
    assert!(network.contains("config interface 'wanl1'"), "{network}");
}

#[tokio::test]
async fn a_line_comes_off_its_ap_once_the_gateway_stopped_tracking_it() {
    let (fleet, _) = fleet().await;
    add_line(&fleet).await;
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);

    edit(&fleet, |site| site.wan.lines.clear()).await;
    let from = fleet.journal().len();
    let job = fleet.apply().await;
    assert_eq!(job.state, JobState::Succeeded, "{:?}", job.error);
    assert_eq!(step(&job, StepName::Wan), StepState::Done);
    assert_eq!(step(&job, StepName::Lines), StepState::Done);
    // The gateway's first transaction and its WAN's, then the AP's alone.
    assert_eq!(
        applies(&fleet, from),
        ["192.168.1.1", "192.168.1.1", "192.168.1.21"]
    );
    let network = fleet.fake(1).file("network").unwrap();
    assert!(!network.contains("uw_tr"), "{network}");
    assert!(!fleet.fake(0).file("network").unwrap().contains("wanl1"));
    assert_eq!(
        fleet.fake(1).tool.lock().unwrap().services.get("firewall"),
        Some(&false),
        "the AP's firewall went off with its line"
    );
}
