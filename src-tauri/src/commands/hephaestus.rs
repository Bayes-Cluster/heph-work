use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use reqwest::{Client, Method, Response, StatusCode};
use sea_orm::DatabaseConnection;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::service::app_metadata_service;

const SETTINGS_KEY: &str = "next_hephaestus";
const WEB_CALLBACK: &str = "/api/hephaestus/callback";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
type HephaestusError = AppCommandError;

#[derive(Clone, Deserialize, Serialize)]
pub struct HephaestusConfig {
    pub server_url: String,
    pub heph_bin: String,
    pub auto_inject_mcp: bool,
    pub enabled: bool,
}

impl Default for HephaestusConfig {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            heph_bin: "heph".into(),
            auto_inject_mcp: false,
            enabled: false,
        }
    }
}

#[derive(Serialize)]
pub struct ConfigState {
    config: HephaestusConfig,
    signed_in: bool,
}

#[derive(Deserialize, Serialize)]
struct Credentials {
    #[serde(rename = "server", alias = "server_url")]
    server_url: String,
    #[serde(rename = "issuer", alias = "issuer_url")]
    issuer_url: String,
    client_id: String,
    id_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_expiry: Option<DateTime<Utc>>,
    token: OAuthToken,
}

#[derive(Deserialize, Serialize)]
struct OAuthToken {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expiry: Option<DateTime<Utc>>,
    #[serde(default)]
    token_type: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(flatten)]
    token: OAuthToken,
    id_token: String,
    #[serde(default)]
    expires_in: u32,
}

#[derive(Deserialize)]
struct AuthConfig {
    issuer_url: String,
    client_id: String,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
}

#[derive(Serialize)]
pub struct LoginStart {
    authorization_url: String,
}

#[derive(Deserialize)]
pub struct LoginCallback {
    state: String,
    code: Option<String>,
    error: Option<String>,
}

struct PendingLogin {
    server: Url,
    auth: AuthConfig,
    token_endpoint: Url,
    redirect: Url,
    state: String,
    verifier: String,
    deadline: Instant,
}

static AUTH: Mutex<Option<PendingLogin>> = Mutex::const_new(None);

pub(crate) async fn load_config(
    db: &DatabaseConnection,
) -> Result<HephaestusConfig, HephaestusError> {
    app_metadata_service::get_value(db, SETTINGS_KEY)
        .await?
        .map(|value| {
            serde_json::from_str(&value).map_err(|_| {
                AppCommandError::new(
                    AppErrorCode::ConfigurationInvalid,
                    "Invalid compute settings",
                )
            })
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(crate) fn resolve_heph(config: &HephaestusConfig) -> Option<PathBuf> {
    which::which(&config.heph_bin).ok()
}

fn http_url(value: &str) -> Result<Url, HephaestusError> {
    Url::parse(value.trim())
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or_else(|| AppCommandError::invalid_input("Expected an HTTP or HTTPS URL"))
}

fn server_url(config: &HephaestusConfig) -> Result<Url, HephaestusError> {
    if !config.enabled {
        return Err(AppCommandError::new(
            AppErrorCode::ConfigurationMissing,
            "Connect to Next-Hephaestus first",
        ));
    }
    http_url(&config.server_url)
}

fn base_url(url: &Url) -> &str {
    url.as_str().trim_end_matches('/')
}

fn endpoint(base: &Url, path: &str) -> Result<Url, HephaestusError> {
    http_url(&format!("{}{path}", base_url(base)))
}

fn client() -> Result<Client, HephaestusError> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| AppCommandError::network("Could not initialize compute connection"))
}

fn check(response: Response) -> Result<Response, HephaestusError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let code = match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => AppErrorCode::PermissionDenied,
        StatusCode::NOT_FOUND => AppErrorCode::NotFound,
        _ => AppErrorCode::NetworkError,
    };
    Err(AppCommandError::new(
        code,
        format!("Next-Hephaestus returned HTTP {status}"),
    ))
}

fn request_error(_: reqwest::Error) -> HephaestusError {
    AppCommandError::network("Next-Hephaestus request failed")
}

async fn json<T: DeserializeOwned>(response: Response) -> Result<T, HephaestusError> {
    check(response)?.json().await.map_err(request_error)
}

fn credentials_path() -> Result<PathBuf, HephaestusError> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .map(|config| config.join("next-hephaestus").join("credentials.json"))
        .ok_or_else(|| {
            AppCommandError::new(
                AppErrorCode::ConfigurationMissing,
                "No configuration directory",
            )
        })
}

async fn read_credentials() -> Result<Option<Credentials>, HephaestusError> {
    let bytes = match tokio::fs::read(credentials_path()?).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AppCommandError::io(error)),
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|_| {
        AppCommandError::new(
            AppErrorCode::ConfigurationInvalid,
            "Invalid Next-Hephaestus credentials",
        )
    })
}

impl Credentials {
    fn matches(&self, server: &Url) -> bool {
        !self.id_token.is_empty()
            && http_url(&self.server_url).is_ok_and(|saved| base_url(&saved) == base_url(server))
    }

    fn expired(&self) -> bool {
        self.id_expiry
            .or_else(|| jwt_expiry(&self.id_token))
            .or(self.token.expiry)
            .is_some_and(|expiry| expiry <= Utc::now())
    }
}

async fn save_credentials(credentials: Credentials) -> Result<(), HephaestusError> {
    let path = credentials_path()?;
    let parent = path
        .parent()
        .expect("credentials path has a parent")
        .to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&parent).map_err(AppCommandError::io)?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(AppCommandError::io)?;
        serde_json::to_writer(&mut file, &credentials).map_err(|_| {
            AppCommandError::new(AppErrorCode::IoError, "Could not write compute credentials")
        })?;
        file.persist(path)
            .map_err(|error| AppCommandError::io(error.error))?;
        Ok(())
    })
    .await
    .map_err(|_| {
        AppCommandError::new(AppErrorCode::IoError, "Could not save compute credentials")
    })?
}

pub async fn get_config_core(db: &DatabaseConnection) -> Result<ConfigState, HephaestusError> {
    let config = load_config(db).await?;
    let signed_in = if let Ok(server) = server_url(&config) {
        read_credentials()
            .await
            .ok()
            .flatten()
            .is_some_and(|creds| {
                creds.matches(&server)
                    && (!creds.expired() || !creds.token.refresh_token.is_empty())
            })
    } else {
        false
    };
    Ok(ConfigState { config, signed_in })
}

pub async fn set_config_core(
    db: &DatabaseConnection,
    mut config: HephaestusConfig,
) -> Result<ConfigState, HephaestusError> {
    if config.enabled || !config.server_url.trim().is_empty() {
        config.server_url = base_url(&http_url(&config.server_url)?).to_owned();
    } else {
        config.server_url.clear();
    }
    config.heph_bin = config.heph_bin.trim().to_owned();
    if config.heph_bin.is_empty() {
        config.heph_bin = HephaestusConfig::default().heph_bin;
    }
    let mut pending = AUTH.lock().await;
    let previous = load_config(db).await?;
    if config.enabled && (!previous.enabled || previous.server_url != config.server_url) {
        let url = endpoint(&server_url(&config)?, "/healthz")?;
        check(client()?.get(url).send().await.map_err(request_error)?)?;
    }
    let value = serde_json::to_string(&config)
        .map_err(|_| AppCommandError::invalid_input("Invalid compute settings"))?;
    app_metadata_service::upsert_value(db, SETTINGS_KEY, &value).await?;
    if !config.enabled || previous.server_url != config.server_url {
        *pending = None;
    }
    get_config_core(db).await
}

async fn discover(client: &Client, issuer: &str) -> Result<Discovery, HephaestusError> {
    let url = http_url(issuer)?;
    let discovery: Discovery = json(
        client
            .get(endpoint(&url, "/.well-known/openid-configuration")?)
            .send()
            .await
            .map_err(request_error)?,
    )
    .await?;
    if discovery.issuer != issuer {
        return Err(AppCommandError::invalid_input(
            "OIDC discovery issuer does not match",
        ));
    }
    Ok(discovery)
}

pub async fn login_core(
    db: &DatabaseConnection,
    callback_url: Option<String>,
) -> Result<LoginStart, HephaestusError> {
    let mut pending = AUTH.lock().await;
    let server = server_url(&load_config(db).await?)?;
    let client = client()?;
    let auth: AuthConfig = json(
        client
            .get(endpoint(&server, "/api/v1/auth/config")?)
            .send()
            .await
            .map_err(request_error)?,
    )
    .await?;
    let discovery = discover(&client, &auth.issuer_url).await?;

    let listener = if callback_url.is_none() {
        Some(
            tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .map_err(AppCommandError::io)?,
        )
    } else {
        None
    };
    let redirect = if let Some(listener) = &listener {
        let addr = listener.local_addr().map_err(AppCommandError::io)?;
        http_url(&format!("http://{addr}/callback"))?
    } else {
        let url = http_url(callback_url.as_deref().unwrap_or_default())?;
        if url.path() != WEB_CALLBACK {
            return Err(AppCommandError::invalid_input(
                "Invalid compute callback URL",
            ));
        }
        url
    };

    let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut authorization_url = http_url(&discovery.authorization_endpoint)?;
    authorization_url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("scope", "openid profile groups"),
        ("client_id", &auth.client_id),
        ("redirect_uri", redirect.as_str()),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    *pending = Some(PendingLogin {
        server,
        auth,
        token_endpoint: http_url(&discovery.token_endpoint)?,
        redirect,
        state,
        verifier,
        deadline: Instant::now() + LOGIN_TIMEOUT,
    });

    if let Some(listener) = listener {
        let db = db.clone();
        let router = axum::Router::new().route(
            "/callback",
            axum::routing::get(move |axum::extract::Query(query)| async move {
                callback_response(finish_login_core(&db, query).await)
            }),
        );
        tokio::spawn(async move {
            let _ =
                tokio::time::timeout(LOGIN_TIMEOUT, async { axum::serve(listener, router).await })
                    .await;
        });
    }
    Ok(LoginStart {
        authorization_url: authorization_url.into(),
    })
}

pub fn callback_response(result: Result<(), HephaestusError>) -> impl axum::response::IntoResponse {
    let (status, text) = match result {
        Ok(()) => (StatusCode::OK, "Signed in. Return to Codeg."),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            "Sign-in failed. Return to Codeg and try again.",
        ),
    };
    (
        status,
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        text,
    )
}

pub async fn finish_login_core(
    db: &DatabaseConnection,
    query: LoginCallback,
) -> Result<(), HephaestusError> {
    let mut pending = AUTH.lock().await;
    let login = pending
        .take_if(|login| login.deadline > Instant::now() && login.state == query.state)
        .ok_or_else(|| AppCommandError::invalid_input("Invalid or expired compute login"))?;
    let server = server_url(&load_config(db).await?)?;
    if server != login.server || query.error.is_some() {
        return Err(AppCommandError::invalid_input(
            "Compute login was cancelled",
        ));
    }
    let code = query
        .code
        .filter(|code| !code.is_empty())
        .ok_or_else(|| AppCommandError::invalid_input("Missing authorization code"))?;
    let client = client()?;
    let token = exchange(
        &client,
        login.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &login.auth.client_id),
            ("redirect_uri", login.redirect.as_str()),
            ("code", &code),
            ("code_verifier", &login.verifier),
        ],
    )
    .await?;
    save_credentials(validated_credentials(&client, &server, login.auth, token).await?).await
}

async fn exchange(
    client: &Client,
    url: Url,
    form: &[(&str, &str)],
) -> Result<TokenResponse, HephaestusError> {
    json(
        client
            .post(url)
            .form(form)
            .send()
            .await
            .map_err(request_error)?,
    )
    .await
}

async fn validated_credentials(
    client: &Client,
    server: &Url,
    auth: AuthConfig,
    mut reply: TokenResponse,
) -> Result<Credentials, HephaestusError> {
    // The control plane validates the ID token before credentials are persisted.
    let response = client
        .get(endpoint(server, "/api/v1/me")?)
        .bearer_auth(&reply.id_token)
        .send()
        .await
        .map_err(request_error)?;
    check(response)?;
    if reply.expires_in > 0 {
        reply.token.expiry =
            Some(Utc::now() + chrono::Duration::seconds(i64::from(reply.expires_in)));
    }
    Ok(Credentials {
        server_url: base_url(server).into(),
        issuer_url: auth.issuer_url,
        client_id: auth.client_id,
        id_expiry: jwt_expiry(&reply.id_token),
        id_token: reply.id_token,
        token: reply.token,
    })
}

fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    let bytes = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    let payload: Value = serde_json::from_slice(&bytes).ok()?;
    DateTime::from_timestamp(payload.get("exp")?.as_i64()?, 0)
}

pub async fn logout_core() -> Result<(), HephaestusError> {
    let mut pending = AUTH.lock().await;
    *pending = None;
    match tokio::fs::remove_file(credentials_path()?).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppCommandError::io(error)),
    }
}

struct ComputeClient {
    client: Client,
    server: Url,
    token: String,
}

impl ComputeClient {
    async fn connect(db: &DatabaseConnection) -> Result<Self, HephaestusError> {
        let _auth = AUTH.lock().await;
        let server = server_url(&load_config(db).await?)?;
        let client = client()?;
        let login_required = || {
            AppCommandError::new(
                AppErrorCode::ConfigurationMissing,
                "Sign in to Next-Hephaestus",
            )
        };
        let creds = read_credentials()
            .await?
            .filter(|creds| creds.matches(&server))
            .ok_or_else(login_required)?;
        let token = if creds.expired() {
            if creds.token.refresh_token.is_empty() {
                return Err(login_required());
            }
            let discovery = discover(&client, &creds.issuer_url).await?;
            let mut token = exchange(
                &client,
                http_url(&discovery.token_endpoint)?,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", &creds.client_id),
                    ("refresh_token", &creds.token.refresh_token),
                ],
            )
            .await?;
            if token.token.refresh_token.is_empty() {
                token.token.refresh_token = creds.token.refresh_token;
            }
            let auth = AuthConfig {
                client_id: creds.client_id,
                issuer_url: creds.issuer_url,
            };
            let credentials = validated_credentials(&client, &server, auth, token).await?;
            let id_token = credentials.id_token.clone();
            save_credentials(credentials).await?;
            id_token
        } else {
            creds.id_token
        };
        Ok(Self {
            client,
            server,
            token,
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        tail: bool,
    ) -> Result<Response, HephaestusError> {
        let url = endpoint(&self.server, path)?;
        let mut request = self.client.request(method, url).bearer_auth(&self.token);
        if tail {
            request = request.query(&[("tail_lines", 200)]);
        }
        request.send().await.map_err(request_error)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, HephaestusError> {
        json(self.request(Method::GET, path, false).await?).await
    }

    async fn list(&self, path: &str, optional: bool) -> Result<Vec<Value>, HephaestusError> {
        let response = self.request(Method::GET, path, false).await?;
        if optional && response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(json::<Option<Vec<Value>>>(response)
            .await?
            .unwrap_or_default())
    }
}

#[derive(Serialize)]
pub struct Overview {
    me: Value,
    quota: Value,
    jobs: Vec<Value>,
    devpods: Vec<Value>,
    workflows: Vec<Value>,
}

pub async fn get_overview_core(db: &DatabaseConnection) -> Result<Overview, HephaestusError> {
    let api = ComputeClient::connect(db).await?;
    overview(&api).await
}

async fn overview(api: &ComputeClient) -> Result<Overview, HephaestusError> {
    let (me, quota, jobs, devpods, workflows) = tokio::try_join!(
        api.get("/api/v1/me"),
        api.get("/api/v1/quota"),
        api.list("/api/v1/jobs", false),
        api.list("/api/v1/devpods", true),
        api.list("/api/v1/workflows", true),
    )?;
    Ok(Overview {
        me,
        quota,
        jobs,
        devpods,
        workflows,
    })
}

#[derive(Clone, Copy)]
pub enum Resource {
    Job,
    Devpod,
    Workflow,
}

fn resource_path(resource: Resource, name: &str) -> Result<String, HephaestusError> {
    // Kubernetes resource names are DNS labels or subdomains.
    if name.is_empty()
        || name.len() > 253
        || !name.split('.').all(|label| {
            label.starts_with(|c: char| c.is_ascii_alphanumeric())
                && label.ends_with(|c: char| c.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
    {
        return Err(AppCommandError::invalid_input(
            "Invalid compute resource name",
        ));
    }
    let collection = match resource {
        Resource::Job => "jobs",
        Resource::Devpod => "devpods",
        Resource::Workflow => "workflows",
    };
    Ok(format!("/api/v1/{collection}/{name}"))
}

pub async fn get_logs_core(
    db: &DatabaseConnection,
    resource: Resource,
    name: &str,
) -> Result<String, HephaestusError> {
    let path = format!("{}/logs", resource_path(resource, name)?);
    let api = ComputeClient::connect(db).await?;
    check(
        api.request(Method::GET, &path, matches!(resource, Resource::Job))
            .await?,
    )?
    .text()
    .await
    .map_err(request_error)
}

pub async fn delete_resource_core(
    db: &DatabaseConnection,
    resource: Resource,
    name: &str,
) -> Result<(), HephaestusError> {
    let path = resource_path(resource, name)?;
    let api = ComputeClient::connect(db).await?;
    check(api.request(Method::DELETE, &path, false).await?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::get, Json, Router};
    use serde_json::json;

    #[tokio::test]
    async fn overview_handles_missing_phase_two_endpoints() {
        let routes = Router::new()
            .route("/api/v1/me", get(|headers: HeaderMap| async move {
                if headers.get("authorization").and_then(|value| value.to_str().ok())
                    != Some("Bearer fixture-id-token")
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Ok(Json(json!({"username": "fixture", "namespace": "tenant", "groups": []})))
            }))
            .route("/api/v1/quota", get(|| async {
                Json(json!({"local_queue": {"name": "local"}, "cluster_queue": {"name": "cluster"}}))
            }))
            .route("/api/v1/jobs", get(|| async {
                Json(json!([{"name": "example-job", "status": "Running"}]))
            }))
            .route("/api/v1/denied", get(|| async { StatusCode::FORBIDDEN }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let server = http_url(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, routes).await });
        let api = ComputeClient {
            client: client().unwrap(),
            server,
            token: "fixture-id-token".into(),
        };

        let result = overview(&api).await.unwrap();
        assert_eq!(result.me["username"], "fixture");
        assert_eq!(result.quota["cluster_queue"]["name"], "cluster");
        assert_eq!(result.jobs[0]["name"], "example-job");
        assert!(result.devpods.is_empty());
        assert!(result.workflows.is_empty());
        let error = api.list("/api/v1/denied", true).await.unwrap_err();
        assert!(matches!(error.code, AppErrorCode::PermissionDenied));
        task.abort();
    }

    #[test]
    fn credentials_match_only_the_configured_server() {
        let creds: Credentials = serde_json::from_value(json!({
            "server_url": "https://compute.example.test/cluster/",
            "issuer_url": "https://login.example.test",
            "client_id": "heph",
            "id_token": "fixture-id-token",
            "token": { "access_token": "fixture-access-token" }
        }))
        .unwrap();
        assert!(creds.matches(&http_url("https://compute.example.test/cluster").unwrap()));
        assert!(!creds.matches(&http_url("https://compute.example.test").unwrap()));
        assert!(!creds.matches(&http_url("http://compute.example.test/cluster").unwrap()));
        let saved = serde_json::to_value(creds).unwrap();
        assert_eq!(saved["server"], "https://compute.example.test/cluster/");
        assert_eq!(saved["issuer"], "https://login.example.test");
    }

    #[test]
    fn resource_paths_reject_traversal() {
        for name in ["..", "other/logs", "job?follow=true", "jobs%2Fother"] {
            assert!(resource_path(Resource::Job, name).is_err());
        }
        assert_eq!(
            resource_path(Resource::Job, "worker.0").unwrap(),
            "/api/v1/jobs/worker.0"
        );
    }
}

#[cfg(feature = "tauri-runtime")]
pub mod desktop {
    use super::*;
    use crate::db::AppDatabase;
    use tauri::State;

    #[tauri::command]
    pub async fn hephaestus_get_config(
        db: State<'_, AppDatabase>,
    ) -> Result<ConfigState, HephaestusError> {
        get_config_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_set_config(
        db: State<'_, AppDatabase>,
        config: HephaestusConfig,
    ) -> Result<ConfigState, HephaestusError> {
        set_config_core(&db.conn, config).await
    }

    #[tauri::command]
    pub async fn hephaestus_login(
        db: State<'_, AppDatabase>,
    ) -> Result<LoginStart, HephaestusError> {
        login_core(&db.conn, None).await
    }

    #[tauri::command]
    pub async fn hephaestus_logout() -> Result<(), HephaestusError> {
        logout_core().await
    }

    #[tauri::command]
    pub async fn hephaestus_get_overview(
        db: State<'_, AppDatabase>,
    ) -> Result<Overview, HephaestusError> {
        get_overview_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_get_job_logs(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<String, HephaestusError> {
        get_logs_core(&db.conn, Resource::Job, &name).await
    }

    #[tauri::command]
    pub async fn hephaestus_get_workflow_logs(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<String, HephaestusError> {
        get_logs_core(&db.conn, Resource::Workflow, &name).await
    }

    #[tauri::command]
    pub async fn hephaestus_cancel_job(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        delete_resource_core(&db.conn, Resource::Job, &name).await
    }

    #[tauri::command]
    pub async fn hephaestus_delete_devpod(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        delete_resource_core(&db.conn, Resource::Devpod, &name).await
    }

    #[tauri::command]
    pub async fn hephaestus_delete_workflow(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        delete_resource_core(&db.conn, Resource::Workflow, &name).await
    }
}
