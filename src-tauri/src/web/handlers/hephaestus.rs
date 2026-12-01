use std::sync::Arc;

use axum::extract::{Extension, Query, Request};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::hephaestus::{
    self, ConfigState, CreateVolume, DevpodAction, HephaestusConfig, LoginCallback, LoginStart,
    Overview, Resource, SecretMetadata,
};

// The CLI credential file belongs to the host owner. Only token-only Heph Work
// deployments may share it with their authenticated clients.
pub(crate) async fn require_single_owner(request: Request, next: Next, enabled: bool) -> Response {
    if enabled {
        return next.run(request).await;
    }
    AppCommandError::permission_denied(
        "Next-Hephaestus in Heph Work Web requires single-owner token authentication",
    )
    .into_response()
}

#[derive(Deserialize)]
pub struct ConfigParams {
    config: HephaestusConfig,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoInjectMcpParams {
    auto_inject_mcp: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginParams {
    callback_url: String,
}

#[derive(Deserialize)]
pub struct ResourceParams {
    name: String,
}

pub async fn get_config(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<ConfigState>, AppCommandError> {
    hephaestus::get_config_core(&state.db.conn).await.map(Json)
}

pub async fn set_config(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConfigParams>,
) -> Result<Json<ConfigState>, AppCommandError> {
    hephaestus::set_config_core(&state.db.conn, params.config)
        .await
        .map(Json)
}

pub async fn set_auto_inject_mcp(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AutoInjectMcpParams>,
) -> Result<Json<bool>, AppCommandError> {
    hephaestus::set_auto_inject_mcp_core(&state.db.conn, params.auto_inject_mcp)
        .await
        .map(Json)
}

pub async fn login(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<LoginParams>,
) -> Result<Json<LoginStart>, AppCommandError> {
    hephaestus::login_core(&state.db.conn, Some(params.callback_url))
        .await
        .map(Json)
}

pub async fn callback(
    Extension(state): Extension<Arc<AppState>>,
    query: Result<Query<LoginCallback>, axum::extract::rejection::QueryRejection>,
) -> impl IntoResponse {
    let result = match query {
        Ok(Query(query)) => hephaestus::finish_login_core(&state.db.conn, query, true).await,
        Err(_) => Err(AppCommandError::invalid_input("Invalid compute callback")),
    };
    hephaestus::callback_response(result)
}

pub async fn logout() -> Result<Json<()>, AppCommandError> {
    hephaestus::logout_core().await.map(Json)
}

pub async fn get_quota(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Value>, AppCommandError> {
    hephaestus::get_quota_core(&state.db.conn).await.map(Json)
}

pub async fn list_jobs(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, AppCommandError> {
    hephaestus::list_jobs_core(&state.db.conn).await.map(Json)
}

pub async fn list_devpods(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, AppCommandError> {
    hephaestus::list_devpods_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn list_workflows(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, AppCommandError> {
    hephaestus::list_workflows_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn list_volumes(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Option<Vec<Value>>>, AppCommandError> {
    hephaestus::list_volumes_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn list_secrets(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Option<Vec<SecretMetadata>>>, AppCommandError> {
    hephaestus::list_secrets_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn list_flavors(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Option<Vec<Value>>>, AppCommandError> {
    hephaestus::list_flavors_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn get_overview(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Overview>, AppCommandError> {
    hephaestus::get_overview_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn get_job_logs(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<String>, AppCommandError> {
    hephaestus::get_logs_core(&state.db.conn, Resource::Job, &params.name)
        .await
        .map(Json)
}

pub async fn get_workflow_logs(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<String>, AppCommandError> {
    hephaestus::get_logs_core(&state.db.conn, Resource::Workflow, &params.name)
        .await
        .map(Json)
}

pub async fn cancel_job(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::delete_resource_core(&state.db.conn, Resource::Job, &params.name)
        .await
        .map(Json)
}

pub async fn delete_devpod(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::delete_resource_core(&state.db.conn, Resource::Devpod, &params.name)
        .await
        .map(Json)
}

pub async fn delete_workflow(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::delete_resource_core(&state.db.conn, Resource::Workflow, &params.name)
        .await
        .map(Json)
}

pub async fn stop_devpod(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::update_devpod_core(&state.db.conn, &params.name, DevpodAction::Stop)
        .await
        .map(Json)
}

pub async fn start_devpod(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::update_devpod_core(&state.db.conn, &params.name, DevpodAction::Start)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevpodTerminalParams {
    name: String,
    terminal_id: String,
}

pub async fn open_devpod_terminal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DevpodTerminalParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::open_devpod_terminal_core(
        &state.db.conn,
        &state.terminal_manager,
        state.emitter.clone(),
        "web".to_string(),
        &params.name,
        params.terminal_id,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
pub struct ResizeParams {
    name: String,
    flavor: String,
}

pub async fn resize_devpod(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResizeParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::update_devpod_core(
        &state.db.conn,
        &params.name,
        DevpodAction::Resize {
            flavor: params.flavor,
        },
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
pub struct VolumeParams {
    volume: CreateVolume,
}

pub async fn create_volume(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<VolumeParams>,
) -> Result<Json<serde_json::Value>, AppCommandError> {
    hephaestus::create_volume_core(&state.db.conn, params.volume)
        .await
        .map(Json)
}

pub async fn delete_volume(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResourceParams>,
) -> Result<Json<()>, AppCommandError> {
    hephaestus::delete_resource_core(&state.db.conn, Resource::Volume, &params.name)
        .await
        .map(Json)
}
