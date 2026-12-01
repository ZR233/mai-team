use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use mai_protocol::{AccountTestRequest, AccountsConfigRequest, AccountsResponse};

use super::state::{ApiError, AppState};

pub(crate) async fn get_accounts(
    State(state): State<Arc<AppState>>,
) -> Result<Json<AccountsResponse>, ApiError> {
    Ok(Json(state.runtime.accounts_response().await?))
}

pub(crate) async fn save_accounts(
    State(state): State<Arc<AppState>>,
    request: Result<Json<AccountsConfigRequest>, JsonRejection>,
) -> Result<Json<AccountsResponse>, ApiError> {
    let Json(request) = request.map_err(|_| {
        mai_runtime::RuntimeError::InvalidInput("invalid accounts configuration request".into())
    })?;
    Ok(Json(state.runtime.update_accounts(request).await?))
}

pub(crate) async fn test_account(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<AccountTestRequest>,
) -> Response {
    let result = crate::services::accounts::run_account_test(&state.runtime, &id, request).await;
    (result.status, Json(result.response)).into_response()
}
