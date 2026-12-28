//! Firmware upgrades (features/lifecycle.md, M7.1a1; D-121):
//!
//! - `GET /api/v1/firmware` ([`FirmwareCatalog`]): every adopted node's release and the
//!   upgrades on offer (the latest of its branch, the next branch's), each with the device's
//!   profile in that release, or why none can be offered, and the uploaded images that fit it.
//!   ASU off or unreachable gives an `error` instead of offers (uploads are still listed).
//!   A node whose source is a GitHub repo (D-122: its own, or the site's) gets the repo's
//!   newest releases with an image for it instead (`firmware_github.rs`); the site's sources
//!   come with the catalog.
//! - `POST /api/v1/firmware/uploads?name=<file name>` and `DELETE …/uploads/{sha256}`:
//!   `firmware_uploads.rs`; `PUT …/sources` and `PUT …/nodes/{id}/source`: `firmware_sources.rs`.
//! - `POST /api/v1/firmware/nodes/{id}/plan` ([`PlanBody`]; [`UpgradePlan`]), for admins: with
//!   ASU or an official image (D-122), reads the node's packages again (observe mode too:
//!   nothing changes on it) and works out what the upgrade keeps, renames, adds, drops and
//!   removes, baked into ASU's image or installed after the official one (whose files it lists);
//!   with an uploaded image, checks that it fits the node's board and reads nothing; with a
//!   GitHub release of the node's repo, lists its images (flashed as they are).
//! - `POST /api/v1/firmware/nodes/{id}/builds` ([`UpgradeBody`]; [`ImageBuildStarted`]), for
//!   admins: reads the packages again and asks ASU for that image (no first-boot script: the
//!   upgrade keeps the configuration). Audited (`firmware`).
//! - `GET /api/v1/firmware/builds/{hash}` ([`ImageBuild`]): how a build stands.
//! - `POST /api/v1/firmware/nodes/{id}/install`: `firmware_install.rs` (M7.1c1, D-124).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    Json,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
};
use serde::Deserialize;
use ts_rs::TS;
use uniwrt_core::NodeId;
use uniwrt_firmware::{Error, Upgrade, upload_fits};
use uniwrt_model::{
    facts::NodeFacts,
    firmware::{
        FirmwareCatalog, FirmwareUpload, ImageBuild, ImageBuildStarted, ImageSource, NodeFirmware,
        NodeSource, UpgradePlan,
    },
    inventory::Inventory,
    node::Node,
    user::{AuditAction, AuditEntry, Role, User},
};
use uniwrt_store::{AuditRepo as _, NodeRepo as _};

use crate::{Api, ApiError, ApiResult, Client, CurrentUser, jobs::jobs_error};

pub(crate) fn routes() -> axum::Router<Api> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route("/v1/firmware", get(catalog))
        .route("/v1/firmware/nodes/{id}/plan", post(plan))
        .route("/v1/firmware/nodes/{id}/builds", post(build))
        .route("/v1/firmware/builds/{hash}", get(status))
        .route(
            "/v1/firmware/nodes/{id}/install",
            post(crate::firmware_install::install),
        )
        .merge(crate::firmware_uploads::routes())
        .merge(crate::firmware_sources::routes())
        .merge(crate::firmware_rollouts::routes())
}

/// The image to plan a node's upgrade with (D-122).
#[derive(Debug, Deserialize, TS)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
#[ts(export)]
pub enum PlanBody {
    /// Built by ASU: `release` is one of the node's offers.
    Asu { release: String },
    /// OpenWrt's image of `release`, one of the node's offers.
    Official { release: String },
    /// The uploaded image `sha256`.
    Upload { sha256: String },
    /// The release tagged `release` of the node's GitHub repo, one of its releases on offer.
    Github { release: String },
}

/// The release to upgrade a node to.
#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export)]
pub struct UpgradeBody {
    /// One of the node's offers in `GET v1/firmware`.
    pub release: String,
}

pub(crate) async fn catalog(
    State(api): State<Api>,
    _: CurrentUser,
) -> ApiResult<Json<FirmwareCatalog>> {
    let views: BTreeMap<_, _> = api.fleet().all().into_iter().collect();
    let nodes = api.store().nodes().await?;
    let asu = api.asu().map_err(|_| {
        "Firmware upgrades are off: the controller runs without ASU (--asu-url off)".to_owned()
    });
    let error = Arc::new(Mutex::new(asu.as_ref().err().cloned()));
    let asu = asu.as_ref().ok();
    let sources = crate::firmware_github::Sources::load(&api).await?;
    let uploads = match api.uploads() {
        Ok(uploads) => uploads.list().await.map_err(firmware_error)?,
        Err(_) => Vec::new(),
    };
    let mut pending = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let facts = views.get(&node.id).and_then(|view| view.facts.clone());
        let entry = match &facts {
            Some(facts) => firmware(node.id, facts),
            None => NodeFirmware {
                note: Some("Waiting for the node's facts".to_owned()),
                ..firmware(node.id, &NodeFacts::default())
            },
        };
        pending.push((entry, facts));
    }
    let deadline = tokio::time::Instant::now() + api.firmware_deadline();
    let listed = futures_util::future::join_all(pending.into_iter().map(|(mut entry, facts)| {
        let api = &api;
        let sources = &sources;
        let uploads = &uploads;
        let error = Arc::clone(&error);
        async move {
            let Some(facts) = facts else {
                return entry;
            };
            entry.uploads = fitting(uploads, &facts);
            entry.source = sources.kept.node(entry.node);
            let work = async {
                if sources.kept.repo_of(entry.node).is_some() {
                    let mut profile = None;
                    if let Some(asu) = asu
                        && !has_error(&error)
                    {
                        match asu
                            .profile_of(&facts.board.release, &facts.board.board_name)
                            .await
                        {
                            Ok(found) => profile = found,
                            Err(err) => record_error(&error, firmware_error(err).to_string()),
                        }
                    }
                    sources
                        .fill(api, &mut entry, &facts, profile.as_deref())
                        .await;
                } else if let Some(asu) = asu
                    && !has_error(&error)
                {
                    match asu
                        .offers(&facts.board.release, &facts.board.board_name)
                        .await
                    {
                        Ok((offers, note)) => {
                            entry.offers = offers;
                            entry.note = note;
                        }
                        // One failure stands for all: ASU is down or its answers are off.
                        Err(err) => record_error(&error, firmware_error(err).to_string()),
                    }
                }
            };
            if tokio::time::timeout_at(deadline, work).await.is_err() {
                entry.note = Some(
                    "Timed out reading this node's firmware sources: try again later".to_owned(),
                );
            }
            entry
        }
    }))
    .await;
    let error = error.lock().unwrap_or_else(PoisonError::into_inner).take();
    Ok(Json(FirmwareCatalog {
        nodes: listed,
        uploads,
        error,
        sources: crate::firmware_sources::view(&sources.kept, sources.has_token()),
    }))
}

fn has_error(error: &Mutex<Option<String>>) -> bool {
    error
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

fn record_error(error: &Mutex<Option<String>>, why: String) {
    let mut error = error.lock().unwrap_or_else(PoisonError::into_inner);
    if error.is_none() {
        *error = Some(why);
    }
}

/// The uploads that fit a node, by SHA-256 (newest first, as listed).
fn fitting(uploads: &[FirmwareUpload], facts: &NodeFacts) -> Vec<String> {
    uploads
        .iter()
        .filter(|upload| upload_fits(upload, &facts.board.release.target, &facts.board.board_name))
        .map(|upload| upload.sha256.clone())
        .collect()
}

fn firmware(node: NodeId, facts: &NodeFacts) -> NodeFirmware {
    let release = &facts.board.release;
    NodeFirmware {
        node,
        distribution: release.distribution.clone(),
        version: release.version.clone(),
        revision: release.revision.clone(),
        target: release.target.clone(),
        board: facts.board.board_name.clone(),
        offers: Vec::new(),
        note: None,
        uploads: Vec::new(),
        source: NodeSource::Site,
        repo: None,
        releases: Vec::new(),
    }
}

pub(crate) async fn plan(
    State(api): State<Api>,
    user: CurrentUser,
    id: Result<Path<i64>, PathRejection>,
    body: Result<Json<PlanBody>, JsonRejection>,
) -> ApiResult<Json<UpgradePlan>> {
    admin(&user.user)?;
    let Json(body) = body?;
    let (release, official) = match body {
        PlanBody::Upload { sha256 } => return upload_plan(&api, id, &sha256).await.map(Json),
        PlanBody::Github { release } => {
            let (node, facts) = node_facts(&api, id).await?;
            return crate::firmware_github::plan(&api, &node, &facts, &release)
                .await
                .map(Json);
        }
        PlanBody::Asu { release } => (release, false),
        PlanBody::Official { release } => (release, true),
    };
    let (node, facts, inventory) = read(&api, id, &release).await?;
    let asu = api.asu()?;
    let upgrade = upgrade(node.id, &facts, &inventory, &release);
    let plan = if official {
        asu.official_plan(upgrade).await
    } else {
        asu.upgrade_plan(upgrade).await
    };
    Ok(Json(plan.map_err(firmware_error)?))
}

/// An uploaded image's plan: it must fit the node; it is flashed as it is, so nothing is read.
pub(crate) async fn upload_plan(
    api: &Api,
    id: Result<Path<i64>, PathRejection>,
    sha256: &str,
) -> ApiResult<UpgradePlan> {
    let (node, facts) = node_facts(api, id).await?;
    let upload = api
        .uploads()?
        .get(sha256)
        .await
        .map_err(firmware_error)?
        .ok_or_else(|| ApiError::NotFound(format!("There is no uploaded image {sha256}")))?;
    let board = &facts.board;
    if !upload_fits(&upload, &board.release.target, &board.board_name) {
        return Err(ApiError::Conflict(format!(
            "{} is made for {} ({}), not {} ({})",
            upload.name,
            if upload.boards.is_empty() {
                "any board".to_owned()
            } else {
                upload.boards.join(", ")
            },
            upload.target,
            node.name,
            board.board_name,
        )));
    }
    Ok(UpgradePlan {
        node: node.id,
        source: ImageSource::Upload,
        from: board.release.version.clone(),
        release: upload
            .version
            .clone()
            .unwrap_or_else(|| upload.name.clone()),
        target: upload.target.clone(),
        profile: String::new(),
        packages: Vec::new(),
        kept: Vec::new(),
        renamed: Vec::new(),
        added: Vec::new(),
        dropped: Vec::new(),
        removed: Vec::new(),
        packages_at: None,
        image_bytes: Some(upload.size_bytes),
        tmp_free_bytes: facts.system.tmp.map(|tmp| tmp.available_bytes),
        images: Vec::new(),
        upload: Some(upload),
        repo: None,
    })
}

pub(crate) async fn build(
    State(api): State<Api>,
    user: CurrentUser,
    client: Client,
    id: Result<Path<i64>, PathRejection>,
    body: Result<Json<UpgradeBody>, JsonRejection>,
) -> ApiResult<Json<ImageBuildStarted>> {
    let user = user.user;
    admin(&user)?;
    let Json(body) = body?;
    let (node, facts, inventory) = read(&api, id, &body.release).await?;
    let started = api
        .asu()?
        .build_upgrade(upgrade(node.id, &facts, &inventory, &body.release))
        .await
        .map_err(firmware_error)?;
    api.store()
        .record(AuditEntry {
            at: api.now(),
            action: AuditAction::Firmware,
            user_id: Some(user.id),
            username: Some(user.username.clone()),
            ip: Some(client.ip.to_string()),
            detail: Some(format!(
                "asked ASU for an upgrade image of {} (node {}) from {} to {} ({})",
                node.name, node.id, facts.board.release.version, body.release, started.build.hash
            )),
        })
        .await?;
    Ok(Json(started))
}

pub(crate) async fn status(
    State(api): State<Api>,
    _: CurrentUser,
    hash: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<ImageBuild>> {
    let Path(hash) = hash.map_err(|_| ApiError::BadRequest("A build is needed".to_owned()))?;
    Ok(Json(
        api.asu()?.status(&hash).await.map_err(firmware_error)?,
    ))
}

pub(crate) fn admin(user: &User) -> ApiResult<()> {
    if user.role == Role::Admin {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "Only admins prepare firmware upgrades".to_owned(),
        ))
    }
}

/// The node, its facts and its packages read again, once `release` is known to be on offer for
/// it (so nothing is read for a release it can't get).
pub(crate) async fn read(
    api: &Api,
    id: Result<Path<i64>, PathRejection>,
    release: &str,
) -> ApiResult<(Node, std::sync::Arc<NodeFacts>, Inventory)> {
    let (node, facts) = node_facts(api, id).await?;
    let id = node.id;
    let (offers, why) = api
        .asu()?
        .offers(&facts.board.release, &facts.board.board_name)
        .await
        .map_err(firmware_error)?;
    if !offers
        .iter()
        .any(|offer| offer.release == release && offer.profile.is_some())
    {
        return Err(ApiError::NotFound(why.unwrap_or_else(|| {
            format!(
                "{release} isn't an upgrade on offer for {} on {}",
                node.name, facts.board.release.version
            )
        })));
    }
    let manager = facts.capabilities.package_manager.ok_or_else(|| {
        ApiError::Conflict("The node has no package manager uniwrt knows".to_owned())
    })?;
    let mut inventory = api
        .jobs()
        .read_packages(id, manager)
        .await
        .map_err(|err| match err {
            uniwrt_jobs::Error::Failed(why) => ApiError::BadGateway(why),
            other => jobs_error(other),
        })?;
    // The controller's own package, on the router it runs on: never in OpenWrt's feeds, so ASU
    // can't build it in; the upgrade puts it back from its feed after the flash (D-166).
    if node.is_local() {
        inventory
            .packages
            .retain(|package| package.name != uniwrt_jobs::CONTROLLER_PACKAGE);
    }
    Ok((node, facts, inventory))
}

/// The node and its facts.
pub(crate) async fn node_facts(
    api: &Api,
    id: Result<Path<i64>, PathRejection>,
) -> ApiResult<(Node, std::sync::Arc<NodeFacts>)> {
    let Path(id) = id.map_err(|_| ApiError::BadRequest("A node ID is a number".to_owned()))?;
    let id = NodeId::new(id);
    let node = api
        .store()
        .node(id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("There is no node {id}")))?;
    let facts = api
        .fleet()
        .node(id)
        .and_then(|view| view.facts)
        .ok_or_else(|| ApiError::Conflict("The node's facts haven't arrived yet".to_owned()))?;
    Ok((node, facts))
}

pub(crate) fn upgrade<'a>(
    node: NodeId,
    facts: &'a NodeFacts,
    inventory: &'a Inventory,
    to: &'a str,
) -> Upgrade<'a> {
    Upgrade {
        node,
        release: &facts.board.release,
        board: &facts.board.board_name,
        to,
        packages: &inventory.packages,
        packages_at: inventory.taken_at,
        tmp_free_bytes: facts.system.tmp.map(|tmp| tmp.available_bytes),
    }
}

/// What the firmware client's errors mean to a client.
pub(crate) fn firmware_error(err: Error) -> ApiError {
    match err {
        Error::NotFound(why) => ApiError::NotFound(why),
        Error::Busy(_) => ApiError::Unavailable(err.to_string()),
        Error::TooLarge(why) => ApiError::PayloadTooLarge(why),
        Error::NoSpace(why) => ApiError::InsufficientStorage(why),
        Error::Unreachable { .. }
        | Error::Status { .. }
        | Error::Invalid(_)
        | Error::Refused(_)
        | Error::GitHub(_)
        | Error::Unauthorized(_)
        | Error::Untrusted(_) => ApiError::BadGateway(err.to_string()),
        Error::Storage(_) => ApiError::Internal(err.to_string()),
    }
}
