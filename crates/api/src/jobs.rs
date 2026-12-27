//! The job routes, with a session: `GET /api/v1/jobs` (the latest, newest first; `?limit=`, 50
//! by default) and `GET /api/v1/jobs/{id}`. The WS hub's `jobs` topic carries their changes.

use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
};
use serde::Deserialize;
use uniwrt_core::JobId;
use uniwrt_model::job::Job;

use crate::{
    Api, ApiError, ApiResult, CurrentUser, extract::ApiQuery, pagination, problem::error_chain,
};

/// How many jobs a list has unless asked for another number, and at most.
pub(crate) const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    limit: Option<usize>,
}

pub(crate) async fn list(
    State(api): State<Api>,
    _: CurrentUser,
    ApiQuery(query): ApiQuery<ListQuery>,
) -> ApiResult<Json<Vec<Job>>> {
    let limit = pagination::limit(query.limit, DEFAULT_LIMIT, MAX_LIMIT)?;
    Ok(Json(api.jobs().jobs(limit).await.map_err(jobs_error)?))
}

pub(crate) async fn get(
    State(api): State<Api>,
    _: CurrentUser,
    id: Result<Path<i64>, PathRejection>,
) -> ApiResult<Json<Job>> {
    let Path(id) = id.map_err(|_| ApiError::BadRequest("A job ID is a number".to_owned()))?;
    let id = JobId::new(id);
    api.jobs()
        .job(id)
        .await
        .map_err(jobs_error)?
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("There is no job {id}")))
}

/// What the job runner's errors mean to a client.
pub(crate) fn jobs_error(err: uniwrt_jobs::Error) -> ApiError {
    use uniwrt_jobs::Error;
    match err {
        Error::Unavailable => ApiError::Conflict("This controller cannot reach nodes".to_owned()),
        Error::Busy { target } => {
            ApiError::Conflict(format!("A job is running for {target} already"))
        }
        Error::NoNode(id) => ApiError::NotFound(format!("There is no node {id}")),
        Error::Refused(why) => ApiError::Conflict(why),
        Error::Node(err) => ApiError::BadGateway(error_chain(&err)),
        Error::Store(err) => err.into(),
        _ => ApiError::Internal(err.to_string()),
    }
}
