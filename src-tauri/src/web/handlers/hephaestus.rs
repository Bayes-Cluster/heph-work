use std::sync::Arc;

use axum::extract::{Extension, Query};
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::hephaestus::{
    self, ConfigState, HephaestusConfig, LoginCallback, LoginStart, Overview, Resource,
};

#[derive(Deserialize)]
pub struct ConfigParams {
    config: HephaestusConfig,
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
        Ok(Query(query)) => hephaestus::finish_login_core(&state.db.conn, query).await,
        Err(_) => Err(AppCommandError::invalid_input("Invalid compute callback")),
    };
    hephaestus::callback_response(result)
}

pub async fn logout() -> Result<Json<()>, AppCommandError> {
    hephaestus::logout_core().await.map(Json)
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
