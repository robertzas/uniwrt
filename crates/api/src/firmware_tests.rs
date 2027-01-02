//! Firmware upgrades through the router, on the simulated fleet against the fake ASU: the
//! catalog per node, ASU off, and the plan's gates before anything is read from a node.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router, body::Body, extract::State, http::Method, http::StatusCode, routing::get,
};
use serde_json::{Value, json};
use uniwrt_core::SystemClock;
use uniwrt_engine::{Engine, EngineConfig};
use uniwrt_firmware::{
    Asu, GitHub,
    testing::{FakeAsu, sysupgrade_image},
};
use uniwrt_model::firmware::{FirmwareSources, NodeSource};
use uniwrt_sim::SimLink;
use uniwrt_store::{SettingsRepo as _, Store};

use crate::testing::{
    Demo, Handles, PASSWORD, api_full, json as body, login, post, request, router_send,
};

async fn catalog(demo: &Demo) -> Value {
    let res = demo.send(demo.get("/v1/firmware")).await;
    assert_eq!(res.status(), StatusCode::OK);
    body(res).await
}

/// The catalog once every node's facts are in.
pub(crate) async fn settled(demo: &Demo) -> Value {
    for _ in 0..200 {
        let catalog = catalog(demo).await;
        let nodes = catalog["nodes"].as_array().unwrap();
        if !nodes.is_empty() && nodes.iter().all(|node| node["version"] != "") {
            return catalog;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the facts never came: {}", catalog(demo).await);
}

#[tokio::test]
async fn every_node_shows_its_release_and_the_upgrades_on_offer() {
    let fake = FakeAsu::start().await;
    let asu = Asu::new(fake.url(), "uniwrt/test").unwrap();
    let demo = Demo::start_full(false, Some(asu)).await;
    let catalog = settled(&demo).await;
    assert_eq!(catalog["error"], Value::Null);
    let nodes = catalog["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), demo.ids.len());
    let mut older = 0;
    for node in nodes {
        assert_eq!(node["distribution"], "OpenWrt");
        assert_eq!(node["target"], "mediatek/filogic");
        match node["version"].as_str().unwrap() {
            "24.10.8" => {
                older += 1;
                let offer = &node["offers"][0];
                assert_eq!(offer["release"], "25.12.6");
                assert_eq!(offer["kind"], "branch");
                let profile = node["board"].as_str().unwrap().replace(',', "_");
                assert_eq!(offer["profile"], profile.as_str());
                assert_eq!(offer["image_bytes"], 10_598_720);
                assert!(offer["notes"].as_str().unwrap().ends_with("notes-25.12.6"));
                assert_eq!(node["note"], Value::Null);
            }
            "25.12.6" => assert_eq!(node["offers"], json!([])),
            other => panic!("the sim runs {other}"),
        }
    }
    assert!(older > 0, "some node runs 24.10: {catalog}");
}

#[tokio::test]
async fn without_asu_the_catalog_says_so() {
    let demo = Demo::start_full(false, None).await;
    let catalog = settled(&demo).await;
    assert!(catalog["error"].as_str().unwrap().contains("--asu-url off"));
    assert!(
        catalog["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["offers"] == json!([]))
    );
}

#[tokio::test]
async fn a_plan_is_refused_before_reading_the_node_unless_the_release_is_on_offer() {
    let fake = FakeAsu::start().await;
    let asu = Asu::new(fake.url(), "uniwrt/test").unwrap();
    let demo = Demo::start_full(false, Some(asu)).await;
    let catalog = settled(&demo).await;
    let nodes = catalog["nodes"].as_array().unwrap();
    let upgradable = nodes
        .iter()
        .find(|node| node["offers"][0]["profile"] != Value::Null)
        .expect("a node with an image on offer");
    let id = upgradable["node"].as_i64().unwrap();
    let plan = |release: &str| {
        post(
            &format!("/v1/firmware/nodes/{id}/plan"),
            &json!({ "source": "asu", "release": release }),
            Some(&demo.cookie),
        )
    };

    for release in ["25.12.5", "26.06.0", "../x"] {
        let res = demo.send(plan(release)).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{release}");
    }
    // On offer: the next step reads the node, which this controller can't reach.
    let res = demo.send(plan("25.12.6")).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        body(res).await["detail"]
            .as_str()
            .unwrap()
            .contains("cannot reach")
    );

    let res = demo
        .send(post(
            "/v1/firmware/nodes/999/plan",
            &json!({"source": "official", "release": "25.12.6"}),
            Some(&demo.cookie),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = demo
        .send(post(
            &format!("/v1/firmware/nodes/{id}/plan"),
            &json!({"source": "asu", "release": "25.12.6"}),
            None,
        ))
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(fake.builds(), [] as [serde_json::Value; 0]);
}

pub(crate) fn upload(demo: &Demo, name: &str, image: Vec<u8>) -> axum::extract::Request {
    let uri = format!("/v1/firmware/uploads?name={name}");
    let (parts, _) = request(Method::POST, &uri, None, Some(&demo.cookie)).into_parts();
    axum::extract::Request::from_parts(parts, Body::from(image))
}

#[tokio::test]
async fn an_uploaded_image_is_offered_to_the_nodes_it_fits_and_planned_without_reading_them() {
    // Without ASU: uploads don't need it.
    let demo = Demo::start_full(false, None).await;
    let settled = settled(&demo).await;
    let nodes = settled["nodes"].as_array().unwrap();
    let board = nodes[0]["board"].as_str().unwrap().to_owned();
    let other = nodes
        .iter()
        .find(|node| node["board"] != board.as_str())
        .map(|node| node["node"].as_i64().unwrap());

    let res = demo
        .send(upload(&demo, "notes.txt", b"not an image".to_vec()))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(res).await["detail"]
            .as_str()
            .unwrap()
            .contains("metadata")
    );

    let image = sysupgrade_image(&board, "25.12.7", 50_000);
    let res = demo.send(upload(&demo, "custom.bin", image.clone())).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let kept = body(res).await;
    assert_eq!(kept["name"], "custom.bin");
    assert_eq!(kept["boards"], json!([board]));
    assert_eq!(kept["version"], "25.12.7");
    let sha256 = kept["sha256"].as_str().unwrap().to_owned();

    let listed = catalog(&demo).await;
    assert_eq!(listed["uploads"], json!([kept]));
    for node in listed["nodes"].as_array().unwrap() {
        let fits = node["board"] == board.as_str();
        assert_eq!(node["uploads"] == json!([sha256]), fits, "{node}");
    }

    let plan = |id: i64| {
        post(
            &format!("/v1/firmware/nodes/{id}/plan"),
            &json!({"source": "upload", "sha256": sha256}),
            Some(&demo.cookie),
        )
    };
    let id = nodes[0]["node"].as_i64().unwrap();
    let res = demo.send(plan(id)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let planned = body(res).await;
    assert_eq!(planned["source"], "upload");
    assert_eq!(planned["release"], "25.12.7");
    assert_eq!(planned["image_bytes"], image.len());
    assert_eq!(planned["packages_at"], Value::Null);
    assert_eq!(planned["upload"]["sha256"], sha256.as_str());
    if let Some(other) = other {
        assert_eq!(demo.send(plan(other)).await.status(), StatusCode::CONFLICT);
    }

    let gone = format!("/v1/firmware/uploads/{sha256}");
    let res = demo
        .send(request(Method::DELETE, &gone, None, Some(&demo.cookie)))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = demo
        .send(request(Method::DELETE, &gone, None, Some(&demo.cookie)))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(demo.send(plan(id)).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(catalog(&demo).await["uploads"], json!([]));
}

#[tokio::test]
async fn an_upload_over_the_size_limit_is_a_413() {
    let demo = Demo::start_full(false, None).await;
    let uri = "/v1/firmware/uploads?name=huge.bin";
    let (mut parts, _) = request(Method::POST, uri, None, Some(&demo.cookie)).into_parts();
    parts.headers.insert(
        axum::http::header::CONTENT_LENGTH,
        axum::http::header::HeaderValue::from_str(
            &(uniwrt_firmware::MAX_UPLOAD_BYTES + 1).to_string(),
        )
        .unwrap(),
    );
    let res = demo
        .send(axum::extract::Request::from_parts(parts, Body::empty()))
        .await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        body(res).await["detail"],
        "The image is larger than 256 MiB"
    );
}

#[tokio::test]
async fn an_upload_without_free_space_is_a_507() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(SystemClock);
    let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
        .await
        .unwrap();
    let fleet = Engine::<SimLink>::new(EngineConfig::default(), clock.clone());
    let uploads = uniwrt_firmware::Uploads::open(dir.path().join("firmware"))
        .await
        .unwrap()
        .with_free_bytes(Arc::new(|_| Some(0)));
    let handles = Handles {
        uploads: Some(uploads),
        ..Handles::default()
    };
    let api = api_full(store, Arc::new(fleet), clock, None, handles).await;
    api.create_admin("admin", PASSWORD).await.unwrap();
    let cookie = login(&api).await;
    let uri = "/v1/firmware/uploads?name=small.bin";
    let (parts, _) = request(Method::POST, uri, None, Some(&cookie)).into_parts();
    let res = router_send(
        &api,
        axum::extract::Request::from_parts(parts, Body::from(vec![0u8; 64])),
    )
    .await;
    assert_eq!(res.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert!(
        body(res).await["detail"]
            .as_str()
            .unwrap()
            .contains("MiB free")
    );
}

/// Serves GitHub's releases path, recording hits, sleeping `delay` and answering `status`.
async fn slow_github(status: u16, delay: Duration) -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/releases",
            get(
                |State((hits, status, delay)): State<(Arc<AtomicUsize>, u16, Duration)>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    (
                        StatusCode::from_u16(status).unwrap(),
                        Json(json!({"message": "boom"})),
                    )
                },
            ),
        )
        .with_state((Arc::clone(&hits), status, delay));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), hits)
}

async fn set_node_repos(demo: &Demo, repos: &[String]) {
    let mut nodes = std::collections::BTreeMap::new();
    for (id, repo) in demo.ids.iter().zip(repos) {
        nodes.insert(*id, NodeSource::Github { repo: repo.clone() });
    }
    let sources = FirmwareSources {
        repo: None,
        prereleases: false,
        nodes,
    };
    demo.store
        .put_setting(FirmwareSources::KEY, serde_json::to_value(sources).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_catalog_reads_distinct_github_repos_concurrently() {
    let (base, hits) = slow_github(200, Duration::from_millis(250)).await;
    let github = GitHub::new(&base, "uniwrt/test").unwrap();
    let demo = Demo::start_firmware(false, None, Some(github)).await;
    settled(&demo).await;
    let repos: Vec<String> = (0..demo.ids.len())
        .map(|i| format!("owner/repo{i}"))
        .collect();
    set_node_repos(&demo, &repos).await;

    let started = Instant::now();
    let catalog = catalog(&demo).await;
    let elapsed = started.elapsed();
    assert_eq!(hits.load(Ordering::SeqCst), demo.ids.len());
    // Serial reads would take len × 250 ms; concurrent ones one delay.
    assert!(
        elapsed < Duration::from_millis(250 * 2),
        "the catalog fetched serially: {elapsed:?}"
    );
    for (node, repo) in catalog["nodes"].as_array().unwrap().iter().zip(&repos) {
        assert_eq!(node["repo"], repo.as_str(), "{node}");
    }
}

#[tokio::test]
async fn a_hung_github_answer_is_cut_off_by_the_catalog_deadline() {
    // The server accepts the connection and never answers: the catalog deadline must still
    // release the viewer request promptly.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut accepted = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            accepted.push(stream);
        }
    });
    let github = GitHub::new(&format!("http://{addr}"), "uniwrt/test").unwrap();
    let demo =
        Demo::start_firmware_deadline(false, None, Some(github), Duration::from_millis(400)).await;
    settled(&demo).await;
    let repos = vec!["owner/hung".to_owned(); demo.ids.len()];
    set_node_repos(&demo, &repos).await;

    let started = Instant::now();
    let catalog = tokio::time::timeout(Duration::from_secs(2), catalog(&demo))
        .await
        .expect("the catalog returns within its deadline");
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(300), "{elapsed:?}");
    let nodes = catalog["nodes"].as_array().unwrap();
    assert!(
        nodes.iter().all(|node| node["note"]
            .as_str()
            .is_some_and(|note| note.contains("Timed out"))),
        "{catalog}"
    );
}
