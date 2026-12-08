use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::Stream;
use serde::Deserialize;

use mai_protocol::{
    AgentId, SendMessageRequest, SendMessageResponse, ThreadActiveTurnObservation, ThreadSnapshot,
    ThreadTurnPage,
};

use super::state::{ApiError, AppState};
use crate::services::events::{ThreadEventStreamService, stop_on_shutdown};

const DEFAULT_TURN_PAGE_SIZE: usize = 50;
const MAX_TURN_PAGE_SIZE: usize = 200;

#[derive(Debug, Deserialize)]
pub(crate) struct ThreadTurnsQuery {
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ThreadEventsQuery {
    after: Option<u64>,
}

pub(crate) async fn get_thread(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadSnapshot>, ApiError> {
    Ok(Json(state.runtime.thread_snapshot(thread_id).await?))
}

pub(crate) async fn list_thread_turns(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    Query(query): Query<ThreadTurnsQuery>,
) -> Result<Json<ThreadTurnPage>, ApiError> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_TURN_PAGE_SIZE)
        .clamp(1, MAX_TURN_PAGE_SIZE);
    Ok(Json(
        state
            .runtime
            .thread_turns(thread_id, query.cursor.as_deref(), limit)
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
pub(crate) struct TimelineQuery {
    pub(super) before: Option<String>,
    pub(super) after: Option<String>,
    pub(super) limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TimelineDetailQuery {
    pub(super) offset: Option<usize>,
}

pub(crate) async fn list_thread_timeline(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    Query(query): Query<TimelineQuery>,
) -> Result<Json<mai_runtime::TimelinePage>, ApiError> {
    Ok(Json(
        state
            .runtime
            .thread_timeline(
                &thread_id,
                query.before.as_deref(),
                query.after.as_deref(),
                query.limit.unwrap_or(40),
            )
            .await?,
    ))
}

pub(crate) async fn get_timeline_detail(
    State(state): State<Arc<AppState>>,
    Path((thread_id, source)): Path<(String, String)>,
    Query(query): Query<TimelineDetailQuery>,
) -> Result<Json<mai_runtime::TimelineDetail>, ApiError> {
    Ok(Json(
        state
            .runtime
            .thread_timeline_detail(&thread_id, &source, query.offset.unwrap_or(0))
            .await?,
    ))
}

pub(crate) async fn get_active_thread_turn(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
) -> Result<Json<ThreadActiveTurnObservation>, ApiError> {
    let agent_id = AgentId::parse_str(&thread_id).map_err(|error| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: format!("invalid product Thread id `{thread_id}`: {error}"),
    })?;
    Ok(Json(
        state.runtime.active_thread_turn_history(agent_id).await?,
    ))
}

pub(crate) async fn send_message(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Json<SendMessageResponse>, ApiError> {
    let agent_id = AgentId::parse_str(&thread_id).map_err(|error| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: format!("invalid product Thread id `{thread_id}`: {error}"),
    })?;
    let input_id = state
        .runtime
        .send_message(agent_id, request.message, request.skill_mentions)
        .await?;
    Ok(Json(SendMessageResponse { input_id }))
}

pub(crate) async fn events(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    Query(query): Query<ThreadEventsQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError> {
    tracing::debug!(%thread_id, "Thread SSE connection opened");
    let after = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("history:"))
        .and_then(|value| value.parse().ok())
        .or(query.after);
    let stream = ThreadEventStreamService::new(Arc::clone(&state.runtime))
        .stream(thread_id, after)
        .await?;
    let stream = stop_on_shutdown(stream, state.shutdown.clone());
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}
