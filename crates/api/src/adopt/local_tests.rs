//! The router the controller runs on (D-166) through the router: none outside OpenWrt (demo
//! mode, tests), its files read when there is one, and what refuses an adoption before the job.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use uniwrt_core::SystemClock;
use uniwrt_engine::{Engine, EngineConfig};
use uniwrt_jobs::LocalHost;
use uniwrt_sim::SimLink;
use uniwrt_store::Store;

use crate::testing::{
    Demo, Handles, PASSWORD, api_full, json as body, login, request, router_send,
};

#[tokio::test]
async fn a_controller_off_openwrt_finds_no_router_of_its_own() {
    let demo = Demo::start().await;
    let res = demo.send(demo.get("/v1/adopt/local")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body(res).await, Value::Null);
    let res = demo
        .send(request(
            Method::POST,
            "/v1/adopt/local",
            Some(&json!({})),
            Some(&demo.cookie),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn the_router_s_files_describe_it_and_a_controller_without_a_dial_adopts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "etc/openwrt_release",
        "DISTRIB_ID='OpenWrt'\nDISTRIB_RELEASE='24.10.8'\n",
    );
    write("etc/shadow", "root:::0:99999:7:::\n");
    write(
        "etc/config/dropbear",
        "config dropbear 'main'\n\toption Port '22'\n",
    );
    write("tmp/sysinfo/model", "Linksys E8450\n");

    let clock = Arc::new(SystemClock);
    let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
        .await
        .unwrap();
    let fleet = Engine::<SimLink>::new(EngineConfig::default(), clock.clone());
    let handles = Handles {
        local_host: Some(LocalHost::at(&root)),
        ..Handles::default()
    };
    let api = api_full(store, Arc::new(fleet), clock, None, handles).await;
    api.create_admin("admin", PASSWORD).await.unwrap();
    let cookie = login(&api).await;
    let send = async |method: Method, body_: Option<&Value>| {
        let res = router_send(
            &api,
            request(method, "/v1/adopt/local", body_, Some(&cookie)),
        )
        .await;
        (res.status(), body(res).await)
    };

    let (status, found) = send(Method::GET, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        found,
        json!({
            "host": "127.0.0.1", "port": 22, "blank": true, "model": "Linksys E8450",
            "hostname": null, "release": "OpenWrt 24.10.8", "unsupported": null,
            "unreachable": null, "adopted": null,
        })
    );
    let (status, _) = send(Method::POST, Some(&json!({ "name": "x" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "unknown fields");
    let (status, err) = send(Method::POST, Some(&json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(err.to_string().contains("cannot reach nodes"), "{err}");
}
