//! Controller backups and their restore through the router (D-129): the passphrase, *Back up
//! now*, the download, and a restore uploaded, unlocked and applied, by an admin or during
//! first-run setup.

use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use std::time::Duration;

use axum::{
    body::{self, Body},
    http::{Method, StatusCode, header},
};
use serde_json::{Value, json};
use uniwrt_core::{Clock as _, SystemClock};
use uniwrt_engine::{Engine, EngineConfig};
use uniwrt_model::{
    controller_backup::BackupOutcome,
    user::{AuditAction, Role},
};
use uniwrt_sim::SimLink;
use uniwrt_store::{
    AuditRepo as _, NewSession, SessionRepo as _, SettingsRepo as _, Store, UserRepo as _,
    controller_backup::{
        ControllerBackups, RESERVE_BYTES, Staging, unpacked_bound, unpacked_estimate,
    },
};

use crate::{
    Api,
    controller_backups::{BackupConfig, MAX_UPLOAD_BYTES},
    testing::{Handles, PASSWORD, api_full, json as body, login, request, router_send},
};

struct Harness {
    dir: tempfile::TempDir,
    store: Store,
    api: Api,
    /// The admin's session; `None` before first-run setup.
    cookie: Option<String>,
    restarts: Arc<AtomicUsize>,
    /// Bytes the backup/restore preflight believes are free.
    free: Arc<AtomicU64>,
}

async fn harness(with_admin: bool) -> Harness {
    harness_with_free(with_admin, u64::MAX >> 1).await
}

async fn harness_with_free(with_admin: bool, free_bytes: u64) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(SystemClock);
    let store = Store::open(dir.path().join("uniwrt.db"), clock.clone())
        .await
        .unwrap();
    let fleet = Engine::<SimLink>::new(EngineConfig::default(), clock.clone());
    let restarts = Arc::new(AtomicUsize::new(0));
    let free = Arc::new(AtomicU64::new(free_bytes));
    let handles = Handles {
        controller_backups: Some(BackupConfig {
            backups: ControllerBackups::new(dir.path().join("backups"), None).with_work_factor(4),
            staging: Staging::new(dir.path()),
            restart: Arc::new({
                let restarts = Arc::clone(&restarts);
                move || {
                    restarts.fetch_add(1, Ordering::SeqCst);
                }
            }),
            free_bytes: Some(Arc::new({
                let free = Arc::clone(&free);
                move |_| Some(free.load(Ordering::Relaxed))
            })),
        }),
        ..Handles::default()
    };
    let api = api_full(store.clone(), Arc::new(fleet), clock, None, handles).await;
    let cookie = if with_admin {
        api.create_admin("admin", PASSWORD).await.unwrap();
        Some(login(&api).await)
    } else {
        None
    };
    Harness {
        dir,
        store,
        api,
        cookie,
        restarts,
        free,
    }
}

impl Harness {
    async fn send(&self, method: Method, uri: &str, body_: Option<&Value>) -> (StatusCode, Value) {
        let res = router_send(
            &self.api,
            request(method, uri, body_, self.cookie.as_deref()),
        )
        .await;
        let status = res.status();
        let bytes = body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn upload(&self, file: Vec<u8>) -> (StatusCode, Value) {
        let (parts, _) = request(
            Method::PUT,
            "/v1/controller/restore",
            None,
            self.cookie.as_deref(),
        )
        .into_parts();
        let res = router_send(
            &self.api,
            axum::http::Request::from_parts(parts, Body::from(file)),
        )
        .await;
        (res.status(), body(res).await)
    }

    async fn upload_raw(
        &self,
        file: Body,
        content_length: Option<u64>,
    ) -> (StatusCode, Value, String) {
        let (mut parts, _) = request(
            Method::PUT,
            "/v1/controller/restore",
            None,
            self.cookie.as_deref(),
        )
        .into_parts();
        if let Some(len) = content_length {
            parts.headers.insert(
                header::CONTENT_LENGTH,
                header::HeaderValue::from_str(&len.to_string()).unwrap(),
            );
        }
        let res = router_send(&self.api, axum::http::Request::from_parts(parts, file)).await;
        let status = res.status();
        let content_type = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        (status, body(res).await, content_type)
    }

    async fn viewer_cookie(&self) -> String {
        let viewer = self
            .store
            .create_user("viewer", Role::Viewer, "not-a-hash")
            .await
            .unwrap();
        let token = "viewer-session-token";
        let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        let mut hash = [0u8; 32];
        hash.copy_from_slice(digest.as_ref());
        self.store
            .create_session(NewSession {
                token_sha256: hash,
                user: viewer.id,
                expires_at: SystemClock.now().saturating_add(Duration::from_hours(1)),
                ip: None,
                user_agent: None,
            })
            .await
            .unwrap();
        format!("{}={token}", crate::auth::session::COOKIE)
    }

    async fn audits(&self) -> Vec<String> {
        self.store
            .audit_log(100)
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry.action == AuditAction::Backup)
            .filter_map(|entry| entry.detail)
            .collect()
    }
}

#[tokio::test]
async fn an_admin_sets_the_passphrase_backs_up_and_downloads() {
    let h = harness(true).await;
    let (status, state) = h.send(Method::GET, "/v1/controller/backups", None).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["passphrase_set"], false);
    assert_eq!(state["backups"], json!([]));
    assert_eq!(
        (state["running"].clone(), state["at_min"].clone()),
        (json!(false), json!(120))
    );
    assert_eq!(state["restore"], json!({ "state": "none" }));

    let (status, _) = h.send(Method::POST, "/v1/controller/backups", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let short = json!({ "passphrase": "too short" });
    let (status, _) = h
        .send(
            Method::PUT,
            "/v1/controller/backups/passphrase",
            Some(&short),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let good = json!({ "passphrase": "a long enough passphrase" });
    let (status, _) = h
        .send(
            Method::PUT,
            "/v1/controller/backups/passphrase",
            Some(&good),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, backup) = h.send(Method::POST, "/v1/controller/backups", None).await;
    assert_eq!(status, StatusCode::CREATED, "{backup}");
    let name = backup["name"].as_str().unwrap().to_owned();
    let (_, state) = h.send(Method::GET, "/v1/controller/backups", None).await;
    assert_eq!(state["passphrase_set"], true);
    assert_eq!(state["backups"], json!([backup]));
    assert_eq!(state["last"]["error"], Value::Null);

    let get = request(
        Method::GET,
        &format!("/v1/controller/backups/{name}"),
        None,
        h.cookie.as_deref(),
    );
    let res = router_send(&h.api, get).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["cache-control"], "no-store");
    let bytes = body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        bytes,
        std::fs::read(h.dir.path().join("backups").join(&name)).unwrap()
    );
    let (status, _) = h
        .send(Method::GET, "/v1/controller/backups/uniwrt.db", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let audits = h.audits().await;
    assert!(
        audits
            .iter()
            .any(|a| a == "set the controller backup passphrase"),
        "{audits:?}"
    );
    assert!(
        audits
            .iter()
            .any(|a| a == &format!("downloaded the controller backup {name}"))
    );
}

#[tokio::test]
async fn a_restore_is_uploaded_unlocked_and_applied_by_a_restart() {
    let h = harness(true).await;
    let good = json!({ "passphrase": "a long enough passphrase" });
    h.send(
        Method::PUT,
        "/v1/controller/backups/passphrase",
        Some(&good),
    )
    .await;
    let (_, backup) = h.send(Method::POST, "/v1/controller/backups", None).await;
    let file = std::fs::read(
        h.dir
            .path()
            .join("backups")
            .join(backup["name"].as_str().unwrap()),
    )
    .unwrap();

    let (status, _) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, state) = h.upload(b"not a backup".to_vec()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(state, json!({ "state": "uploaded", "size_bytes": 12 }));
    let (status, err) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    h.upload(file).await;
    let wrong = json!({ "passphrase": "not the passphrase" });
    let (status, err) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&wrong))
        .await;
    assert_eq!(
        (status, err["detail"].as_str()),
        (
            StatusCode::BAD_REQUEST,
            Some("The passphrase doesn't open this backup")
        )
    );
    let (status, state) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(
        (
            state["state"].as_str(),
            state["manifest"]["version"].as_str()
        ),
        (Some("ready"), Some("1.2.3"))
    );
    let (_, state) = h.send(Method::GET, "/v1/controller/restore", None).await;
    assert_eq!(state["state"], "ready");

    assert_eq!(h.restarts.load(Ordering::SeqCst), 0);
    let (status, _) = h
        .send(Method::POST, "/v1/controller/restore/apply", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(h.restarts.load(Ordering::SeqCst), 1);

    let (status, _) = h.send(Method::DELETE, "/v1/controller/restore", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, state) = h.send(Method::GET, "/v1/controller/restore", None).await;
    assert_eq!(state, json!({ "state": "none" }));
    let (status, _) = h
        .send(Method::POST, "/v1/controller/restore/apply", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_new_host_restores_during_first_run_setup_without_a_session() {
    let h = harness(false).await;
    let (status, state) = h.send(Method::GET, "/v1/controller/restore", None).await;
    assert_eq!(
        (status, state),
        (StatusCode::OK, json!({ "state": "none" }))
    );
    let (status, _) = h.upload(b"x".to_vec()).await;
    assert_eq!(status, StatusCode::CREATED);
    // The rest stays behind a session.
    let (status, _) = h.send(Method::GET, "/v1/controller/backups", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let audits = h.audits().await;
    assert_eq!(
        audits,
        ["uploaded a controller backup to restore (1 bytes)"]
    );

    // Once the admin exists, a session is needed.
    let with_admin = harness(true).await;
    let anonymous = request(Method::GET, "/v1/controller/restore", None, None);
    assert_eq!(
        router_send(&with_admin.api, anonymous).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_oversized_or_incomplete_upload_is_refused_and_leaves_no_part() {
    let h = harness(true).await;
    let part = h.dir.path().join("restore").join("upload.age.part");
    let upload = h.dir.path().join("restore").join("upload.age");

    // A declared length past the cap is refused before a byte is read.
    let (status, body, content_type) = h
        .upload_raw(Body::empty(), Some(MAX_UPLOAD_BYTES + 1))
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(content_type, "application/problem+json");
    assert!(!part.exists());
    assert!(!upload.exists());
    assert_eq!(
        h.send(Method::GET, "/v1/controller/restore", None).await.1,
        json!({ "state": "none" })
    );

    // A declared length that doesn't match the streamed bytes is refused and cleaned up.
    let (status, body, content_type) = h
        .upload_raw(Body::from(b"123456789012".to_vec()), Some(5))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(content_type, "application/problem+json");
    assert!(!part.exists());
    assert!(!upload.exists());
    assert_eq!(
        h.send(Method::GET, "/v1/controller/restore", None).await.1,
        json!({ "state": "none" })
    );

    // A small valid upload still works.
    let (status, state) = h.upload(b"not a backup".to_vec()).await;
    assert_eq!(status, StatusCode::CREATED, "{state}");
    assert_eq!(state["size_bytes"], 12);
}

#[tokio::test]
async fn an_interrupted_upload_leftover_is_swept_by_state_delete_and_a_new_upload() {
    let h = harness(true).await;
    let restore = h.dir.path().join("restore");
    std::fs::create_dir_all(&restore).unwrap();
    let part = restore.join("upload.age.part");
    std::fs::write(&part, b"partial upload").unwrap();
    let (status, state) = h.send(Method::GET, "/v1/controller/restore", None).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state, json!({ "state": "none" }));
    assert!(!part.exists(), "reading the state swept the leftover part");

    std::fs::write(&part, b"partial upload").unwrap();
    let (status, _) = h.send(Method::DELETE, "/v1/controller/restore", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!part.exists(), "DELETE swept the leftover part");

    std::fs::write(&part, b"partial upload").unwrap();
    let (status, state) = h.upload(b"not a backup".to_vec()).await;
    assert_eq!(status, StatusCode::CREATED, "{state}");
    assert_eq!(state["size_bytes"], 12);
    assert!(!part.exists());
}

#[tokio::test]
async fn low_space_refuses_backups_uploads_and_unlock_with_problem_json() {
    let h = harness(true).await;
    let good = json!({ "passphrase": "a long enough passphrase" });
    h.send(
        Method::PUT,
        "/v1/controller/backups/passphrase",
        Some(&good),
    )
    .await;

    // Manual backup preflight: no room leaves no backup.
    h.free.store(0, Ordering::SeqCst);
    let (status, err) = h.send(Method::POST, "/v1/controller/backups", None).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{err}");
    assert!(err["detail"].as_str().unwrap().contains("MiB free"));
    assert!(!h.dir.path().join("backups").exists());

    // Restore upload preflight: no room refuses before writing a part.
    let (status, body, content_type) = h
        .upload_raw(Body::from(b"123456789012".to_vec()), Some(12))
        .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(content_type, "application/problem+json");
    assert!(!h.dir.path().join("restore").join("upload.age").exists());

    // An upload that fits is refused at unlock when its expansion estimate doesn't fit.
    h.free.store(u64::MAX >> 1, Ordering::SeqCst);
    let (status, state) = h.upload(b"not a backup".to_vec()).await;
    assert_eq!(status, StatusCode::CREATED, "{state}");
    // The unlock preflight uses the realistic expansion estimate, plus the shared reserve.
    let expansion = unpacked_estimate(12);
    assert!(expansion < unpacked_bound(12));
    h.free
        .store(expansion + RESERVE_BYTES - 1, Ordering::SeqCst);
    let (status, err) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{err}");
    h.free.store(1, Ordering::SeqCst);
    let (status, err) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{err}");
    assert_eq!(
        h.send(Method::GET, "/v1/controller/restore", None).await.1["state"],
        "uploaded"
    );
    h.free.store(expansion + RESERVE_BYTES, Ordering::SeqCst);
    let (status, _) = h
        .send(Method::POST, "/v1/controller/restore/unlock", Some(&good))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "it reaches the passphrase check"
    );
}

#[tokio::test]
async fn viewers_see_backup_status_without_paths_or_error_text() {
    let h = harness(true).await;
    let at = uniwrt_core::Timestamp::from_unix_ms(1_793_318_400_000);
    h.store
        .put_setting(
            BackupOutcome::KEY,
            json!({ "at": at, "error": "cannot write /secret/data/backups: permission denied" }),
        )
        .await
        .unwrap();
    let viewer = h.viewer_cookie().await;
    let res = router_send(
        &h.api,
        request(Method::GET, "/v1/controller/backups", None, Some(&viewer)),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let viewer_status = body(res).await;
    let text = viewer_status.to_string();
    assert!(!text.contains("/secret"), "{text}");
    assert!(!text.contains(h.dir.path().to_str().unwrap()), "{text}");
    assert_eq!(viewer_status["last"]["at"], at.as_unix_ms());
    assert_eq!(
        viewer_status["last"]["error"],
        "The backup failed; see the controller's log"
    );

    let (_, admin_status) = h.send(Method::GET, "/v1/controller/backups", None).await;
    assert!(
        admin_status["last"]["error"]
            .as_str()
            .unwrap()
            .contains("/secret/data/backups")
    );
    assert!(
        admin_status["dir"]
            .as_str()
            .unwrap()
            .contains(h.dir.path().to_str().unwrap())
    );
}
