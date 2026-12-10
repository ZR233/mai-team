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
pub(crate) struct TimelineGroupQuery {
    pub(super) cursor: Option<usize>,
    pub(super) limit: Option<usize>,
    pub(super) failures_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TimelineDetailQuery {
    pub(super) section: Option<String>,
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
                query.limit.unwrap_or(20),
            )
            .await?,
    ))
}

pub(crate) async fn list_thread_timeline_group(
    State(state): State<Arc<AppState>>,
    Path((thread_id, group_ref)): Path<(String, String)>,
    Query(query): Query<TimelineGroupQuery>,
) -> Result<Json<mai_runtime::TimelineWorkGroupPage>, ApiError> {
    Ok(Json(
        state
            .runtime
            .thread_timeline_group(
                &thread_id,
                &group_ref,
                query.cursor.unwrap_or(0),
                query.limit.unwrap_or(32),
                query.failures_only.unwrap_or(false),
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
            .thread_timeline_detail(
                &thread_id,
                &source,
                query.section.as_deref(),
                query.offset.unwrap_or(0),
            )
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
    let after = resume_cursor(&headers, query.after)?;
    let stream = ThreadEventStreamService::new(Arc::clone(&state.runtime))
        .stream(thread_id, after)
        .await?;
    let stream = stop_on_shutdown(stream, state.shutdown.clone());
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// 客户端断点只接受规范的 `history:<正数>`；完全缺省才是新订阅。
///
/// `query.after` 是创建 `EventSource` 时的首连下界，`Last-Event-ID` 是该连接后续原生自动
/// 重连的真实进度（URL 不随重连改写）。两者都合法时这是明确的时序关系，不是同义值兜底：
///
/// - `header >= query`：正常推进，采用 header；
/// - `header < query`：真正的进度回退，报参数错误。
///
/// 只有一项时使用该项。任何已提供项自身非法、裸 revision 或 0 都直接报错，不因另一项有效
/// 而吞掉；也不退化成全新订阅或 latest。
fn resume_cursor(headers: &HeaderMap, query: Option<u64>) -> Result<Option<u64>, ApiError> {
    let header = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .map_err(|_| invalid_resume("Last-Event-ID 不是合法 UTF-8 断点"))
        })
        .transpose()?
        .map(parse_history_cursor)
        .transpose()?;
    if let Some(after) = query
        && after == 0
    {
        return Err(invalid_resume("after 必须是正数持久断点"));
    }
    match (header, query) {
        (Some(header), Some(query)) if header >= query => Ok(Some(header)),
        (Some(header), Some(query)) => Err(invalid_resume(format!(
            "Last-Event-ID 早于 after 首连下界：{header} < {query}"
        ))),
        (header, query) => Ok(header.or(query)),
    }
}

fn parse_history_cursor(value: &str) -> Result<u64, ApiError> {
    let raw = value
        .strip_prefix("history:")
        .ok_or_else(|| invalid_resume(format!("断点必须是 history:<正数>，收到 {value}")))?;
    let cursor: u64 = raw
        .parse()
        .map_err(|_| invalid_resume(format!("断点游标不是数字：{raw}")))?;
    if cursor == 0 {
        return Err(invalid_resume("断点游标必须为正数"));
    }
    Ok(cursor)
}

fn invalid_resume(message: impl Into<String>) -> ApiError {
    ApiError {
        status: StatusCode::BAD_REQUEST,
        message: message.into(),
    }
}
