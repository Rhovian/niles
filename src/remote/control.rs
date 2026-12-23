use super::{ApiError, Grants, blocking, session_id};
use crate::config::user::Access::Operate;
use crate::projects::lifecycle::{self, Closed, Start, Stop};
use axum::{
    Extension,
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

pub(super) async fn start(
    Path(project): Path<String>,
    Extension(grants): Extension<Arc<Grants>>,
) -> Result<Response, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let response = blocking(move || {
        Ok(match lifecycle::start(&project)? {
            Start::Running { previous_lead: Some(id) } => (
                StatusCode::OK,
                [("x-niles-previous-session", session_id(&project, &id))],
                (),
            )
                .into_response(),
            Start::Running { previous_lead: None } => StatusCode::OK.into_response(),
            Start::Unregistered => StatusCode::NOT_FOUND.into_response(),
            Start::Conflict(reason) => (StatusCode::CONFLICT, reason).into_response(),
        })
    })
    .await?;
    Ok(response)
}
pub(super) async fn stop(
    Path(project): Path<String>,
    Extension(grants): Extension<Arc<Grants>>,
) -> Result<StatusCode, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN);
    }
    Ok(
        match blocking(move || lifecycle::stop(&project, &lifecycle::niles_in)).await? {
            Stop::Stopped => StatusCode::OK,
            Stop::NotRunning => StatusCode::NOT_FOUND,
        },
    )
}
pub(super) async fn close(
    Path((project, id)): Path<(String, String)>,
    Extension(grants): Extension<Arc<Grants>>,
) -> Result<StatusCode, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN);
    }
    Ok(
        match blocking(move || lifecycle::close_worker(&project, &id, &lifecycle::niles_in)).await?
        {
            Closed::Closed => StatusCode::OK,
            Closed::NotFound => StatusCode::NOT_FOUND,
        },
    )
}
