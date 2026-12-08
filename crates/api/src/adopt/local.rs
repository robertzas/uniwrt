//! The router this controller runs on (features/adoption.md, Path F; D-166), for admins:
//! `GET /api/v1/adopt/local` ([`LocalGatewayView`], or `null` when the controller doesn't run on
//! OpenWrt) and `POST /api/v1/adopt/local` ([`LocalAdoptBody`]), which adopts it as the gateway
//! over loopback, its key installed in the router's files, answering 202 with the job (audited
//! as an adoption).

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse as _, Response},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uniwrt_core::NodeId;

use super::{adopter, audit};
use crate::{Api, ApiError, ApiResult, Client, CurrentUser, alerts::admin, jobs::jobs_error};

/// The router this controller runs on.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct LocalGatewayView {
    /// Where the controller logs in to it: `127.0.0.1`.
    pub host: String,
    pub port: u16,
    /// Root has no password: adopting it sets a random one, which the vault keeps.
    pub blank: bool,
    pub model: Option<String>,
    pub hostname: Option<String>,
    /// `OpenWrt 24.10.8`.
    pub release: String,
    /// Why adoption refuses its release, if it does (D-145: `allow_unsupported_release`).
    pub unsupported: Option<String>,
    /// Why it can't be adopted over loopback, if it can't.
    pub unreachable: Option<String>,
    /// The node adopted from it, if any.
    pub adopted: Option<NodeId>,
}

/// Adopting the router this controller runs on.
#[derive(Debug, Default, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct LocalAdoptBody {
    /// Adopt it even if its release is one adoption refuses (D-145).
    #[serde(default)]
    #[ts(optional)]
    pub allow_unsupported_release: Option<bool>,
}

pub(crate) async fn read(
    State(api): State<Api>,
    user: CurrentUser,
) -> ApiResult<Json<Option<LocalGatewayView>>> {
    admin(&user, "adopt the router the controller runs on")?;
    let Some(host) = api.local_host() else {
        return Ok(Json(None));
    };
    let found = api.jobs().local_gateway(host).await.map_err(jobs_error)?;
    Ok(Json(found.map(|(found, adopted)| LocalGatewayView {
        host: found.target.host,
        port: found.target.port,
        blank: found.blank,
        model: found.model,
        hostname: found.hostname,
        release: found.release,
        unsupported: found.unsupported,
        unreachable: found.unreachable,
        adopted,
    })))
}

pub(crate) async fn adopt(
    State(api): State<Api>,
    user: CurrentUser,
    client: Client,
    body: Result<Json<LocalAdoptBody>, JsonRejection>,
) -> ApiResult<Response> {
    let user = adopter(user)?;
    let Json(body) = body?;
    let Some(host) = api.local_host() else {
        return Err(ApiError::Conflict(
            "This controller doesn't run on an OpenWrt router".to_owned(),
        ));
    };
    let overrode = body.allow_unsupported_release == Some(true);
    let job = api
        .jobs()
        .adopt_local(host, overrode, Some(user.id))
        .await
        .map_err(jobs_error)?;
    audit(&api, &user, &client, &job, overrode).await?;
    let location = format!("/api/v1/jobs/{}", job.id);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(job),
    )
        .into_response())
}
