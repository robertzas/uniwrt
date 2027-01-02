//! The client routes, with a session (features/observability.md, Clients): `GET
//! /api/v1/clients` is every client the controller knows (the WS topic `clients` keeps it
//! current), `GET /api/v1/clients/{mac}` one client with its last hour of samples and last day
//! of sessions ([`ClientDetail`], the `client:<mac>` topic's snapshot), `GET
//! /api/v1/clients/{mac}/sessions?since=<ms>` its sessions since a time, and `PATCH
//! /api/v1/clients/{mac}` renames it (admins; audited).

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
};
use serde::{Deserialize, Serialize};
use tracing::warn;
use ts_rs::TS;
use uniwrt_clients::{Client as ClientView, ClientSample};
use uniwrt_core::{MacAddr, Timestamp};
use uniwrt_model::{
    client::{ClientSession, alias},
    user::{AuditAction, AuditEntry, Role},
};
use uniwrt_store::{AuditRepo as _, ClientRepo as _};

use crate::{
    Api, ApiError, ApiResult, Client, CurrentUser,
    extract::{ApiPath, ApiQuery},
};

/// How far back a client's detail goes for sessions.
pub(crate) const SESSIONS_FOR: Duration = Duration::from_hours(24);
/// The furthest back `sessions?since=` goes: as long as sessions are kept.
const SESSIONS_KEPT: Duration = Duration::from_hours(30 * 24);

/// One client for its page: as it is now, its recent samples and its sessions.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ClientDetail {
    pub client: Arc<ClientView>,
    /// The last hour, oldest first.
    pub samples: Vec<ClientSample>,
    /// The sessions of the last day, oldest first; the last may go on.
    pub sessions: Vec<ClientSession>,
}

/// What `PATCH /api/v1/clients/{mac}` changes.
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct ClientPatch {
    /// The new alias; blank or `null` takes it away.
    pub alias: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SessionsQuery {
    since: Option<i64>,
}

pub(crate) async fn list(State(api): State<Api>, _: CurrentUser) -> Json<Vec<Arc<ClientView>>> {
    Json(api.fleet().clients())
}

pub(crate) async fn get(
    State(api): State<Api>,
    _: CurrentUser,
    mac: ApiPath<String>,
) -> ApiResult<Json<ClientDetail>> {
    let mac = parse_mac(&mac)?;
    detail(&api, mac)
        .await?
        .map(Json)
        .ok_or_else(|| unknown(mac))
}

pub(crate) async fn sessions(
    State(api): State<Api>,
    _: CurrentUser,
    mac: ApiPath<String>,
    ApiQuery(query): ApiQuery<SessionsQuery>,
) -> ApiResult<Json<Vec<ClientSession>>> {
    let mac = parse_mac(&mac)?;
    let now = api.now();
    let since = query
        .since
        .map_or_else(|| now.saturating_sub(SESSIONS_FOR), Timestamp::from_unix_ms);
    let since = since.max(now.saturating_sub(SESSIONS_KEPT));
    let live = api.fleet().client(mac).ok_or_else(|| unknown(mac))?;
    Ok(Json(merged(&api, mac, since, live.session).await?))
}

pub(crate) async fn patch(
    State(api): State<Api>,
    user: CurrentUser,
    client: Client,
    mac: ApiPath<String>,
    body: Result<Json<ClientPatch>, JsonRejection>,
) -> ApiResult<Json<Arc<ClientView>>> {
    let mac = parse_mac(&mac)?;
    let Json(body) = body?;
    if user.user.role != Role::Admin {
        return Err(ApiError::Forbidden("Only admins rename clients".to_owned()));
    }
    let alias = alias(body.alias.as_deref().unwrap_or_default())
        .map_err(|err| ApiError::BadRequest(err.to_string()))?;
    let old_alias = api
        .fleet()
        .client_own_alias(mac)
        .ok_or_else(|| unknown(mac))?;
    let record = api
        .fleet()
        .rename_client(mac, alias.clone())
        .ok_or_else(|| unknown(mac))?;
    let expected_alias = record.alias.clone();
    if let Err(err) = api.store().save_client_alias(record).await {
        // Keep the live book and the stored choices in step when persistence fails. Roll back
        // only if this request's alias is still the live one, restoring the client's own
        // previous alias so an inherited group alias is not materialized on it.
        let _ = api
            .fleet()
            .restore_client_alias(mac, alias.as_deref(), old_alias.clone());
        return Err(err.into());
    }
    if let Err(err) = api
        .store()
        .record(AuditEntry {
            at: api.now(),
            action: AuditAction::RenameClient,
            user_id: Some(user.user.id),
            username: Some(user.user.username.clone()),
            ip: Some(client.ip.to_string()),
            detail: Some(match &alias {
                Some(alias) => format!("{mac} as {alias:?}"),
                None => format!("{mac}, alias removed"),
            }),
        })
        .await
    {
        // Undo both the stored alias and the live view: the rename is not audited.
        if let Err(rollback) = api
            .store()
            .restore_client_alias(mac, expected_alias.as_deref(), old_alias.clone())
            .await
        {
            warn!(%rollback, %mac, "cannot roll back a client alias after an audit failure");
        }
        let _ = api
            .fleet()
            .restore_client_alias(mac, alias.as_deref(), old_alias);
        return Err(err.into());
    }
    let view = api.fleet().client(mac).ok_or_else(|| unknown(mac))?;
    Ok(Json(view.client))
}

/// A client's detail; `None` for one the engine does not know.
pub(crate) async fn detail(api: &Api, mac: MacAddr) -> ApiResult<Option<ClientDetail>> {
    let Some(live) = api.fleet().client(mac) else {
        return Ok(None);
    };
    let since = api.now().saturating_sub(SESSIONS_FOR);
    let sessions = merged(api, mac, since, live.session).await?;
    Ok(Some(ClientDetail {
        client: live.client,
        samples: live.samples,
        sessions,
    }))
}

/// The stored sessions since `since`, with the open one as the engine has it (the store may
/// not have it yet).
async fn merged(
    api: &Api,
    mac: MacAddr,
    since: Timestamp,
    open: Option<ClientSession>,
) -> ApiResult<Vec<ClientSession>> {
    let mut sessions = api.store().client_sessions(mac, since).await?;
    if let Some(open) = open {
        sessions.retain(|session| session.start != open.start);
        sessions.retain(|session| session.end.is_some());
        sessions.push(open);
        sessions.sort_by_key(|session| session.start);
    }
    Ok(sessions)
}

pub(crate) fn parse_mac(text: &str) -> ApiResult<MacAddr> {
    text.parse()
        .map_err(|_| ApiError::BadRequest(format!("{text:?} is not a MAC address")))
}

fn unknown(mac: MacAddr) -> ApiError {
    ApiError::NotFound(format!("There is no client {mac}"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        Json,
        body::Body,
        extract::{Request, State},
        http::{Method, StatusCode},
    };
    use serde_json::{Value, json};
    use tokio::time::Instant;
    use uniwrt_core::UserId;
    use uniwrt_engine::{ClientRecorder, Fleet as _, RecorderConfig};
    use uniwrt_model::{
        client::{ClientRecord, ClientWifi},
        user::{Role, User},
    };
    use uniwrt_store::{AuditRepo as _, ClientRepo as _};

    use crate::{
        Client, CurrentUser,
        extract::ApiPath,
        testing::{Demo, json, request},
    };

    use super::{ClientPatch, patch as api_patch};

    /// The demo's clients, once the fleet placed most of them.
    async fn clients(demo: &Demo) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let res = demo.send(demo.get("/v1/clients")).await;
            assert_eq!(res.status(), StatusCode::OK);
            let clients = json(res).await.as_array().unwrap().clone();
            if clients
                .iter()
                .filter(|client| client["online"] == true)
                .count()
                >= 15
            {
                return clients;
            }
            assert!(Instant::now() < deadline, "the clients never showed up");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn patch(demo: &Demo, mac: &str, body: &Value) -> Request<Body> {
        request(
            Method::PATCH,
            &format!("/v1/clients/{mac}"),
            Some(body),
            Some(&demo.cookie),
        )
    }

    #[tokio::test]
    async fn the_demo_clients_are_listed_detailed_and_renamed() {
        let demo = Demo::start().await;
        let clients = clients(&demo).await;
        let wifi = clients
            .iter()
            .find(|client| client["online"] == true && client["connection"]["medium"] == "wifi")
            .unwrap();
        assert!(wifi["experience"]["score"].is_number(), "{wifi}");
        assert!(wifi["connection"]["signal_dbm"].is_number());
        assert!(clients.iter().any(|client| client["vendor"].is_string()));
        let mac = wifi["mac"].as_str().unwrap();

        let res = demo.send(demo.get(&format!("/v1/clients/{mac}"))).await;
        assert_eq!(res.status(), StatusCode::OK);
        let detail = json(res).await;
        assert_eq!(detail["client"]["mac"], mac);
        let sessions = detail["sessions"].as_array().unwrap();
        assert_eq!(sessions.last().unwrap()["end"], Value::Null);

        let res = demo
            .send(patch(&demo, mac, &json!({ "alias": "  Kitchen tablet " })))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(json(res).await["alias"], "Kitchen tablet");
        let audit = demo.store.audit_log(1).await.unwrap();
        assert_eq!(
            audit[0].detail.as_deref(),
            Some(&*format!("{mac} as \"Kitchen tablet\""))
        );
        let res = demo
            .send(patch(&demo, mac, &json!({ "alias": null })))
            .await;
        assert_eq!(json(res).await["alias"], Value::Null);

        let res = demo
            .send(patch(&demo, mac, &json!({ "alias": "x".repeat(65) })))
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let res = demo
            .send(patch(&demo, "02:00:00:00:00:fe", &json!({ "alias": "x" })))
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let res = demo.send(demo.get("/v1/clients/nope")).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        let res = demo
            .send(demo.get(&format!("/v1/clients/{mac}/sessions?since=0")))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        let sessions = json(res).await;
        assert_eq!(sessions.as_array().unwrap().last().unwrap()["mac"], mac);
    }

    #[tokio::test]
    async fn a_failed_rename_rolls_back_a_grouped_client_without_materializing_the_group_alias() {
        let demo = Demo::start_with(false).await;
        let now = demo.api.now();
        let first = "02:00:00:00:00:01".parse().unwrap();
        let second = "02:00:00:00:00:02".parse().unwrap();
        let record = |mac| ClientRecord {
            mac,
            alias: None,
            hostname: Some("Pixel-9".to_owned()),
            first_seen: now,
            last_seen: now,
            blocked: None,
            wifi: ClientWifi::default(),
        };
        demo.store
            .save_clients(vec![record(first), record(second)])
            .await
            .unwrap();
        let recorder =
            ClientRecorder::start(&demo.engine, demo.store.clone(), RecorderConfig::default())
                .await;
        recorder.stop().await;
        assert!(
            demo.engine
                .rename_client(first, Some("Anna's Pixel".to_owned()))
                .is_some()
        );
        let view = demo.engine.client(second).unwrap().client;
        assert_eq!(view.alias.as_deref(), Some("Anna's Pixel"));
        assert_eq!(view.group.as_deref(), Some("name:pixel-9"));
        assert_eq!(demo.engine.client_own_alias(second), Some(None));

        // Persisting the rename fails while the store is closed; the live book must roll back
        // to the client's own (empty) alias, not materialize the alias inherited from its group.
        demo.store.close().await;
        let user = User {
            id: UserId::new(1),
            username: "admin".to_owned(),
            role: Role::Admin,
            created_at: now,
            updated_at: now,
        };
        let result = api_patch(
            State(demo.api.clone()),
            CurrentUser { user },
            Client {
                ip: "127.0.0.1".parse().unwrap(),
                secure: true,
                host: None,
            },
            ApiPath(second.to_string()),
            Ok(Json(ClientPatch {
                alias: Some("New name".to_owned()),
            })),
        )
        .await;
        assert!(result.is_err(), "the store refuses the write");
        let view = demo.engine.client(second).unwrap().client;
        assert_eq!(view.alias.as_deref(), Some("Anna's Pixel"));
        assert_eq!(
            demo.engine.client_own_alias(second),
            Some(None),
            "the rollback did not materialize the inherited group alias"
        );
    }
}
