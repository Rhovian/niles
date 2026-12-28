use super::{ApiError, Grants, blocking};
use crate::config::user::Access::Operate;
use crate::projects::lifecycle::{self, Closed, Start, Stop};
use axum::{
    Extension,
    extract::{FromRequestParts, Path},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use std::collections::BTreeMap;
use std::sync::Arc;
use url::form_urlencoded;

pub(super) struct Selection {
    pub candidate: Option<String>,
}

impl<S: Sync> FromRequestParts<S> for Selection {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        // axum 0.8.9's Query extractor requires its optional query feature. URL's
        // form_urlencoded parser supplies the same decoding for this single selector.
        let Some(query) = parts.uri.query() else {
            return Ok(Self { candidate: None });
        };
        let mut values = form_urlencoded::parse(query.as_bytes())
            .filter_map(|(name, value)| (name == "candidate").then_some(value.into_owned()));
        let candidate = values.next();
        if values.next().is_some() || candidate.as_ref().is_some_and(String::is_empty) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Self { candidate })
    }
}

pub(super) async fn start(
    Path(project): Path<String>,
    Extension(grants): Extension<Arc<Grants>>,
    selection: Selection,
) -> Result<Response, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    if selection.candidate.is_some() {
        return Ok((
            StatusCode::BAD_REQUEST,
            "Session selection requires an existing lead action",
        )
            .into_response());
    }
    Ok(match blocking(move || lifecycle::start(&project)).await? {
        Start::Running => StatusCode::OK.into_response(),
        Start::Unregistered => StatusCode::NOT_FOUND.into_response(),
        Start::Conflict(reason) => (StatusCode::CONFLICT, reason).into_response(),
    })
}

pub(super) async fn stop(
    Path(project): Path<String>,
    Extension(grants): Extension<Arc<Grants>>,
    selection: Selection,
    axum::Json(workers): axum::Json<BTreeMap<String, uuid::Uuid>>,
) -> Result<StatusCode, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN);
    }
    Ok(
        match blocking(move || lifecycle::stop(&project, selection.candidate.as_deref(), &workers))
            .await?
        {
            Stop::Stopped => StatusCode::OK,
            Stop::NotRunning => StatusCode::NOT_FOUND,
        },
    )
}
pub(super) async fn close(
    Path((project, id, generation)): Path<(String, String, uuid::Uuid)>,
    Extension(grants): Extension<Arc<Grants>>,
    selection: Selection,
) -> Result<StatusCode, ApiError> {
    if !grants.allows(&project, Operate) {
        return Ok(StatusCode::FORBIDDEN);
    }
    Ok(
        match blocking(move || {
            lifecycle::close_worker(&project, &id, generation, selection.candidate.as_deref())
        })
        .await?
        {
            Closed::Closed => StatusCode::OK,
            Closed::NotFound => StatusCode::NOT_FOUND,
        },
    )
}
