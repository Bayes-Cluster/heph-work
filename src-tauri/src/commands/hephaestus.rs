use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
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
use crate::terminal::manager::{SpawnOptions, TerminalManager};
use crate::web::event_bridge::EventEmitter;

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
    username: Option<String>,
    avatar_url: Option<String>,
    avatar_seed: Option<String>,
    avatar_source: Option<String>,
    avatar_data_url: Option<String>,
    billing: Option<BillingSummary>,
}

#[derive(Deserialize, PartialEq, Serialize)]
struct Credentials {
    #[serde(rename = "server")]
    server_url: String,
    #[serde(rename = "issuer")]
    issuer_url: String,
    client_id: String,
    id_token: String,
    id_expiry: DateTime<Utc>,
    token: OAuthToken,
}

#[derive(Deserialize, PartialEq, Serialize)]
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
    #[serde(default)]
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
    web: bool,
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

fn validate_devpod_name(name: &str) -> Result<(), HephaestusError> {
    let label_char = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let bytes = name.as_bytes();
    if bytes.len() > 63
        || !bytes.first().copied().is_some_and(label_char)
        || !bytes.last().copied().is_some_and(label_char)
        || !bytes.iter().all(|&byte| label_char(byte) || byte == b'-')
    {
        return Err(AppCommandError::invalid_input("Invalid DevPod name"));
    }
    Ok(())
}

fn devpod_terminal_args(
    config: &HephaestusConfig,
    name: &str,
) -> Result<Vec<String>, HephaestusError> {
    let mut args = vec!["dev".into(), "shell".into(), name.into()];
    if !config.server_url.trim().is_empty() {
        args.extend(["--server".into(), http_url(&config.server_url)?.into()]);
    }
    Ok(args)
}

pub async fn open_devpod_terminal_core(
    db: &DatabaseConnection,
    manager: &TerminalManager,
    emitter: EventEmitter,
    owner_window_label: String,
    name: &str,
    terminal_id: String,
) -> Result<(), HephaestusError> {
    validate_devpod_name(name)?;
    if terminal_id.is_empty() || terminal_id.len() > 256 || terminal_id.contains('\0') {
        return Err(AppCommandError::invalid_input("Invalid terminal ID"));
    }
    let config = load_config(db).await?;
    let binary = resolve_heph(&config).ok_or_else(|| {
        AppCommandError::new(
            AppErrorCode::ConfigurationMissing,
            "Next-Hephaestus CLI not found",
        )
    })?;
    let mut command = portable_pty::CommandBuilder::new(binary);
    command.args(devpod_terminal_args(&config, name)?);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "heph-work");
    let working_dir = std::env::current_dir()
        .map_err(AppCommandError::io)?
        .to_string_lossy()
        .into_owned();
    manager
        .spawn_with_id(
            SpawnOptions {
                terminal_id,
                working_dir,
                owner_window_label,
                shell: None,
                initial_command: None,
                command: Some(command),
                extra_env: None,
                temp_files: vec![],
            },
            emitter,
        )
        .map_err(|err| AppCommandError::task_execution_failed(err.to_string()))?;
    Ok(())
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

fn compute_request_error(endpoint: &str, error: reqwest::Error) -> HephaestusError {
    let kind = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_decode() {
        "json_decode"
    } else if error.is_body() {
        "response_body"
    } else {
        "transport"
    };
    tracing::warn!(endpoint, kind, "Next-Hephaestus request failed");
    AppCommandError::network(format!(
        "Next-Hephaestus request failed ({endpoint}, {kind})"
    ))
}

fn compute_check(endpoint: &str, response: Response) -> Result<Response, HephaestusError> {
    let status = response.status();
    if !status.is_success() {
        tracing::warn!(
            endpoint,
            kind = "http_status",
            status = status.as_u16(),
            "Next-Hephaestus request failed"
        );
    }
    check(response)
}

async fn compute_json<T: DeserializeOwned>(
    endpoint: &str,
    response: Response,
) -> Result<T, HephaestusError> {
    compute_check(endpoint, response)?
        .json()
        .await
        .map_err(|error| compute_request_error(endpoint, error))
}

async fn json<T: DeserializeOwned>(response: Response) -> Result<T, HephaestusError> {
    check(response)?.json().await.map_err(request_error)
}

fn credentials_path() -> Result<PathBuf, HephaestusError> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .map(|config| config.join("next-hephaestus").join("credentials.json"))
        .ok_or_else(|| {
            AppCommandError::new(
                AppErrorCode::ConfigurationMissing,
                "No configuration directory",
            )
        })
}

async fn read_credentials(path: &Path) -> Result<Option<Credentials>, HephaestusError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let invalid = || {
            AppCommandError::new(
                AppErrorCode::ConfigurationInvalid,
                "Invalid Next-Hephaestus credentials",
            )
        };
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(AppCommandError::io(error)),
        };
        let metadata = file.metadata().map_err(AppCommandError::io)?;
        if !metadata.is_file() {
            return Err(invalid());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o777 != 0o600 {
                return Err(invalid());
            }
        }
        let credentials: Credentials =
            serde_json::from_reader(std::io::BufReader::new(file)).map_err(|_| invalid())?;
        if credentials.id_token.is_empty()
            || credentials.server_url.is_empty()
            || credentials.issuer_url.is_empty()
            || credentials.client_id.is_empty()
        {
            return Err(invalid());
        }
        Ok(Some(credentials))
    })
    .await
    .map_err(|_| {
        AppCommandError::new(AppErrorCode::IoError, "Could not read compute credentials")
    })?
}

impl Credentials {
    fn matches(&self, server: &Url) -> bool {
        !self.id_token.is_empty()
            && http_url(&self.server_url).is_ok_and(|saved| base_url(&saved) == base_url(server))
    }

    fn needs_refresh(&self, now: DateTime<Utc>) -> bool {
        let refresh_after = now + chrono::Duration::seconds(30);
        self.id_expiry <= refresh_after
            || self.token.access_token.is_empty()
            || self
                .token
                .expiry
                .is_some_and(|expiry| expiry <= refresh_after)
    }

    fn current(&self, now: DateTime<Utc>) -> bool {
        self.id_expiry > now
            && !self.token.access_token.is_empty()
            && self
                .token
                .expiry
                .is_none_or(|expiry| expiry > now + chrono::Duration::seconds(10))
    }
}

async fn save_credentials(path: PathBuf, credentials: Credentials) -> Result<(), HephaestusError> {
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().expect("credentials path has a parent");
        let mut dir = std::fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(parent).map_err(AppCommandError::io)?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(AppCommandError::io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(AppCommandError::io)?;
        }
        serde_json::to_writer(&mut file, &credentials).map_err(|_| {
            AppCommandError::new(AppErrorCode::IoError, "Could not write compute credentials")
        })?;
        file.as_file().sync_all().map_err(AppCommandError::io)?;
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
    if let Ok(api) = ComputeClient::connect(db).await {
        return Ok(api.config_state(config).await);
    }
    Ok(ConfigState::from_account(config, false, None, None))
}

impl ConfigState {
    fn from_account(
        config: HephaestusConfig,
        signed_in: bool,
        account: Option<Account>,
        billing: Option<BillingSummary>,
    ) -> Self {
        let mut state = Self {
            config,
            signed_in,
            username: None,
            avatar_url: None,
            avatar_seed: None,
            avatar_source: None,
            avatar_data_url: None,
            billing,
        };
        if let Some(account) = account {
            state.username = Some(account.username);
            state.avatar_url = account.avatar_url.filter(|value| !value.trim().is_empty());
            state.avatar_seed = account.avatar_seed.filter(|value| !value.trim().is_empty());
            state.avatar_source = account
                .avatar_source
                .filter(|value| !value.trim().is_empty());
        }
        state
    }
}

#[derive(Deserialize)]
struct Account {
    id: Option<String>,
    username: String,
    avatar_url: Option<String>,
    avatar_seed: Option<String>,
    avatar_source: Option<String>,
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
        let response = client()?
            .get(url)
            .send()
            .await
            .map_err(|error| compute_request_error("/healthz", error))?;
        compute_check("/healthz", response)?;
    }
    let value = serde_json::to_string(&config)
        .map_err(|_| AppCommandError::invalid_input("Invalid compute settings"))?;
    app_metadata_service::upsert_value(db, SETTINGS_KEY, &value).await?;
    if !config.enabled || previous.server_url != config.server_url {
        *pending = None;
    }
    drop(pending);
    get_config_core(db).await
}

pub async fn set_auto_inject_mcp_core(
    db: &DatabaseConnection,
    auto_inject_mcp: bool,
) -> Result<bool, HephaestusError> {
    let _auth = AUTH.lock().await;
    let mut config = load_config(db).await?;
    config.auto_inject_mcp = auto_inject_mcp;
    let value = serde_json::to_string(&config)
        .map_err(|_| AppCommandError::invalid_input("Invalid compute settings"))?;
    app_metadata_service::upsert_value(db, SETTINGS_KEY, &value).await?;
    Ok(config.auto_inject_mcp)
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
        ("scope", "openid profile email groups"),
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
        web: listener.is_none(),
    });

    if let Some(listener) = listener {
        let db = db.clone();
        let router = axum::Router::new().route(
            "/callback",
            axum::routing::get(move |axum::extract::Query(query)| async move {
                callback_response(finish_login_core(&db, query, false).await)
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
        Ok(()) => (StatusCode::OK, "Signed in. Return to Heph Work."),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            "Sign-in failed. Return to Heph Work and try again.",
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
    web: bool,
) -> Result<(), HephaestusError> {
    let mut pending = AUTH.lock().await;
    let login = pending
        .take_if(|login| {
            login.web == web && login.deadline > Instant::now() && login.state == query.state
        })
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
    let credentials = validated_credentials(&client, &server, login.auth, token).await?;
    save_credentials(credentials_path()?, credentials).await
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
    let id_expiry = jwt_expiry(&reply.id_token)
        .filter(|expiry| *expiry > Utc::now())
        .ok_or_else(|| {
            AppCommandError::permission_denied("OIDC provider did not return a current ID token")
        })?;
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
        id_expiry,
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
    async fn config_state(&self, config: HephaestusConfig) -> ConfigState {
        let (me, billing) = tokio::join!(
            async {
                let me = self.get::<Account>("/api/v1/me").await;
                let avatar = match &me {
                    Ok(account) => self.avatar_data_url(account).await,
                    Err(_) => None,
                };
                (me, avatar)
            },
            self.get_optional("/api/v1/billing/summary"),
        );
        let (me, avatar_data_url) = me;
        let signed_in =
            !matches!(&me, Err(error) if matches!(error.code, AppErrorCode::PermissionDenied));
        let mut state =
            ConfigState::from_account(config, signed_in, me.ok(), billing.ok().flatten());
        state.avatar_data_url = avatar_data_url;
        state
    }

    async fn avatar_data_url(&self, account: &Account) -> Option<String> {
        const MAX_BYTES: usize = 256 * 1024;
        let id = account.id.as_deref()?;
        if account.avatar_source.as_deref() != Some("gravatar")
            || id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return None;
        }
        let path = format!("/api/v1/tenants/{id}/avatar");
        let raw_url = account.avatar_url.as_deref()?;
        let url = self.server.join(raw_url).ok()?;
        if url.origin() != self.server.origin()
            || url.path() != path
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || (raw_url != path && raw_url != url.as_str())
        {
            return None;
        }
        let mut response = self
            .client
            .get(url)
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK
            || response
                .content_length()
                .is_some_and(|length| length > MAX_BYTES as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > MAX_BYTES - bytes.len() {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(512);
        limits.max_image_height = Some(512);
        limits.max_alloc = Some(4 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().ok()?;
        Some(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
    }

    async fn connect(db: &DatabaseConnection) -> Result<Self, HephaestusError> {
        let _auth = AUTH.lock().await;
        let server = server_url(&load_config(db).await?)?;
        let client = client()?;
        let path = credentials_path()?;
        let login_required = || {
            AppCommandError::new(
                AppErrorCode::ConfigurationMissing,
                "Sign in to Next-Hephaestus",
            )
        };
        let creds = read_credentials(&path)
            .await?
            .filter(|creds| creds.matches(&server))
            .ok_or_else(login_required)?;
        let now = Utc::now();
        let token = if !creds.needs_refresh(now) {
            creds.id_token
        } else if creds.token.refresh_token.is_empty() {
            if !creds.current(now) {
                return Err(login_required());
            }
            creds.id_token
        } else {
            let refreshed = refresh_credentials(&client, &server, &creds).await;
            // heph may rotate the shared file while the request is in flight.
            let latest = read_credentials(&path)
                .await?
                .filter(|latest| latest.matches(&server))
                .ok_or_else(login_required)?;
            if latest != creds {
                if !latest.current(Utc::now()) {
                    return Err(login_required());
                }
                latest.id_token
            } else {
                let credentials = refreshed?;
                let id_token = credentials.id_token.clone();
                save_credentials(path, credentials).await?;
                id_token
            }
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
        request.send().await.map_err(|error| {
            // Resource operations may contain user-chosen names. Only
            // collection and account requests supply a diagnostic label.
            match path {
                "/api/v1/me"
                | "/api/v1/quota"
                | "/api/v1/jobs"
                | "/api/v1/devpods"
                | "/api/v1/workflows"
                | "/api/v1/billing/summary"
                | "/api/v1/volumes"
                | "/api/v1/secrets"
                | "/api/v1/flavors" => compute_request_error(path, error),
                _ => request_error(error),
            }
        })
    }

    async fn get_quota(&self) -> Result<Value, HephaestusError> {
        self.get("/api/v1/quota").await
    }

    async fn list_jobs(&self) -> Result<Vec<Value>, HephaestusError> {
        self.list("/api/v1/jobs", false).await
    }

    async fn list_devpods(&self) -> Result<Vec<Value>, HephaestusError> {
        self.list("/api/v1/devpods", true).await
    }

    async fn list_workflows(&self) -> Result<Vec<Value>, HephaestusError> {
        self.list("/api/v1/workflows", true).await
    }

    async fn list_volumes(&self) -> Result<Option<Vec<Value>>, HephaestusError> {
        self.get_optional("/api/v1/volumes").await
    }

    async fn list_secrets(&self) -> Result<Option<Vec<SecretMetadata>>, HephaestusError> {
        self.get_optional("/api/v1/secrets").await
    }

    async fn list_flavors(&self) -> Result<Option<Vec<Value>>, HephaestusError> {
        self.get_optional("/api/v1/flavors").await
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, HephaestusError> {
        compute_json(path, self.request(Method::GET, path, false).await?).await
    }

    async fn get_optional<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<T>, HephaestusError> {
        let response = self.request(Method::GET, path, false).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        compute_json(path, response).await
    }

    async fn list(&self, path: &str, optional: bool) -> Result<Vec<Value>, HephaestusError> {
        let response = self.request(Method::GET, path, false).await?;
        if optional && response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(compute_json::<Option<Vec<Value>>>(path, response)
            .await?
            .unwrap_or_default())
    }
}

async fn refresh_credentials(
    client: &Client,
    server: &Url,
    credentials: &Credentials,
) -> Result<Credentials, HephaestusError> {
    let discovery = discover(client, &credentials.issuer_url).await?;
    let mut reply = exchange(
        client,
        http_url(&discovery.token_endpoint)?,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &credentials.client_id),
            ("refresh_token", &credentials.token.refresh_token),
        ],
    )
    .await?;
    if reply.token.refresh_token.is_empty() {
        reply
            .token
            .refresh_token
            .clone_from(&credentials.token.refresh_token);
    }
    if reply.id_token.is_empty() && credentials.id_expiry > Utc::now() {
        reply.id_token.clone_from(&credentials.id_token);
    }
    let auth = AuthConfig {
        client_id: credentials.client_id.clone(),
        issuer_url: credentials.issuer_url.clone(),
    };
    validated_credentials(client, server, auth, reply).await
}

pub(crate) async fn stream_credentials(
    db: &DatabaseConnection,
) -> Result<(Url, String), HephaestusError> {
    let api = ComputeClient::connect(db).await?;
    Ok((api.server, api.token))
}

#[derive(Deserialize, Serialize)]
struct BillingSummary {
    balance_micros: i64,
    currency: String,
    billing_state: String,
    #[serde(
        rename(deserialize = "mode", serialize = "billing_mode"),
        alias = "billing_mode"
    )]
    billing_mode: String,
}

#[derive(Deserialize, Serialize)]
pub struct SecretMetadata {
    name: String,
    keys: Option<Vec<String>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize)]
pub struct Overview {
    me: Value,
    quota: Value,
    jobs: Vec<Value>,
    devpods: Vec<Value>,
    workflows: Vec<Value>,
    billing: Option<BillingSummary>,
    volumes: Option<Vec<Value>>,
    secrets: Option<Vec<SecretMetadata>>,
    flavors: Option<Vec<Value>>,
}

pub async fn get_quota_core(db: &DatabaseConnection) -> Result<Value, HephaestusError> {
    ComputeClient::connect(db).await?.get_quota().await
}

pub async fn list_jobs_core(db: &DatabaseConnection) -> Result<Vec<Value>, HephaestusError> {
    ComputeClient::connect(db).await?.list_jobs().await
}

pub async fn list_devpods_core(db: &DatabaseConnection) -> Result<Vec<Value>, HephaestusError> {
    ComputeClient::connect(db).await?.list_devpods().await
}

pub async fn list_workflows_core(db: &DatabaseConnection) -> Result<Vec<Value>, HephaestusError> {
    ComputeClient::connect(db).await?.list_workflows().await
}

pub async fn list_volumes_core(
    db: &DatabaseConnection,
) -> Result<Option<Vec<Value>>, HephaestusError> {
    ComputeClient::connect(db).await?.list_volumes().await
}

pub async fn list_secrets_core(
    db: &DatabaseConnection,
) -> Result<Option<Vec<SecretMetadata>>, HephaestusError> {
    ComputeClient::connect(db).await?.list_secrets().await
}

pub async fn list_flavors_core(
    db: &DatabaseConnection,
) -> Result<Option<Vec<Value>>, HephaestusError> {
    ComputeClient::connect(db).await?.list_flavors().await
}

pub async fn get_overview_core(db: &DatabaseConnection) -> Result<Overview, HephaestusError> {
    let api = ComputeClient::connect(db).await?;
    overview(&api).await
}

async fn overview(api: &ComputeClient) -> Result<Overview, HephaestusError> {
    let (me, quota, jobs, devpods, workflows, billing, volumes, secrets, flavors) = tokio::try_join!(
        api.get("/api/v1/me"),
        api.get_quota(),
        api.list_jobs(),
        api.list_devpods(),
        api.list_workflows(),
        api.get_optional("/api/v1/billing/summary"),
        api.list_volumes(),
        api.list_secrets(),
        api.list_flavors(),
    )?;
    Ok(Overview {
        me,
        quota,
        jobs,
        devpods,
        workflows,
        billing,
        volumes,
        secrets,
        flavors,
    })
}

#[derive(Clone, Copy)]
pub enum Resource {
    Job,
    Devpod,
    Workflow,
    Volume,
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
        Resource::Volume => "volumes",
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

pub enum DevpodAction {
    Stop,
    Start,
    Resize { flavor: String },
}

pub async fn update_devpod_core(
    db: &DatabaseConnection,
    name: &str,
    action: DevpodAction,
) -> Result<(), HephaestusError> {
    let path = resource_path(Resource::Devpod, name)?;
    let api = ComputeClient::connect(db).await?;
    let response = match action {
        DevpodAction::Stop => {
            api.request(Method::POST, &format!("{path}/stop"), false)
                .await?
        }
        DevpodAction::Start => {
            api.request(Method::POST, &format!("{path}/start"), false)
                .await?
        }
        DevpodAction::Resize { flavor } => api
            .client
            .patch(endpoint(&api.server, &path)?)
            .bearer_auth(&api.token)
            .json(&serde_json::json!({ "flavor": flavor }))
            .send()
            .await
            .map_err(request_error)?,
    };
    check(response)?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub struct CreateVolume {
    name: String,
    size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    access_mode: Option<String>,
}

pub async fn create_volume_core(
    db: &DatabaseConnection,
    volume: CreateVolume,
) -> Result<Value, HephaestusError> {
    let api = ComputeClient::connect(db).await?;
    json(
        api.client
            .post(endpoint(&api.server, "/api/v1/volumes")?)
            .bearer_auth(&api.token)
            .json(&volume)
            .send()
            .await
            .map_err(request_error)?,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::get, Json, Router};
    use serde_json::json;

    #[test]
    fn account_avatar_fields_are_forwarded_to_config_state() {
        let fields = ["avatar_url", "avatar_seed", "avatar_source"];
        for (avatar, expected) in [
            (
                json!({
                    "avatar_url": "https://compute.example.test/avatar.svg",
                    "avatar_seed": "alice",
                    "avatar_source": "generated"
                }),
                [
                    json!("https://compute.example.test/avatar.svg"),
                    json!("alice"),
                    json!("generated"),
                ],
            ),
            (
                json!({"avatar_seed": "saved-seed", "avatar_source": "notionists"}),
                [json!(null), json!("saved-seed"), json!("notionists")],
            ),
            (json!({}), [json!(null), json!(null), json!(null)]),
            (
                json!({"avatar_url": "", "avatar_seed": null, "avatar_source": ""}),
                [json!(null), json!(null), json!(null)],
            ),
        ] {
            let mut payload = avatar;
            payload["username"] = json!("alice");
            let account: Account = serde_json::from_value(payload).unwrap();
            let state = serde_json::to_value(ConfigState::from_account(
                HephaestusConfig::default(),
                true,
                Some(account),
                None,
            ))
            .unwrap();
            assert_eq!(state["signed_in"], true);
            assert_eq!(state["username"], "alice");
            for (field, value) in fields.into_iter().zip(expected) {
                assert_eq!(state[field], value, "{field}");
            }
        }
    }

    #[tokio::test]
    async fn config_fetches_stored_avatar_with_bearer() {
        use axum::{http::HeaderMap, response::IntoResponse, routing::get, Json, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let mut png = Vec::new();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut png),
            &[0, 0, 0, 255],
            1,
            1,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        let expected = format!("data:image/png;base64,{}", STANDARD.encode(&png));
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        for case in [
            "ok",
            "external",
            "wrong-path",
            "notionists",
            "uninitialized",
            "missing",
            "unauthorized",
            "not-found",
            "invalid",
            "oversized",
            "redirect",
            "timeout",
        ] {
            let avatar_path = "/api/v1/tenants/42/avatar";
            let mut account = json!({"id": "42", "username": "alice", "avatar_source": "gravatar",
                                "avatar_url": avatar_path});
            match case {
                "external" => {
                    account["avatar_url"] = json!(format!("http://127.0.0.1:1{avatar_path}"))
                }
                "wrong-path" => account["avatar_url"] = json!("/api/v1/tenants/43/avatar"),
                "notionists" => account["avatar_source"] = json!("notionists"),
                "uninitialized" => account["avatar_source"] = Value::Null,
                "missing" => account["avatar_url"] = Value::Null,
                _ => {}
            }
            let requests = Arc::new(AtomicUsize::new(0));
            let seen = Arc::clone(&requests);
            let png = png.clone();
            let routes = Router::new()
                .route("/api/v1/me", get(move || async { Json(account) }))
                .route(
                    "/api/v1/billing/summary",
                    get(|| async {
                        Json(json!({"balance_micros": 42, "currency": "USD",
                    "billing_state": "active", "mode": "prepaid"}))
                    }),
                )
                .route(
                    avatar_path,
                    get(move |headers: HeaderMap| {
                        seen.fetch_add(1, Ordering::Relaxed);
                        let png = png.clone();
                        async move {
                            if headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok())
                                == Some("Bearer fixture-token")
                            {
                                match case {
                                    "not-found" => StatusCode::NOT_FOUND.into_response(),
                                    "invalid" => {
                                        ([("content-type", "image/png")], png[..16].to_vec())
                                            .into_response()
                                    }
                                    "oversized" => {
                                        axum::body::Body::from_stream(futures_util::stream::iter([
                                            Ok::<_, std::io::Error>(vec![0; 256 * 1024]),
                                            Ok(vec![0; 1]),
                                        ]))
                                        .into_response()
                                    }
                                    "redirect" => (StatusCode::FOUND, [("location", avatar_path)])
                                        .into_response(),
                                    "timeout" => {
                                        tokio::time::sleep(Duration::from_secs(3)).await;
                                        StatusCode::OK.into_response()
                                    }
                                    _ => ([("content-type", "image/png")], png).into_response(),
                                }
                            } else {
                                StatusCode::UNAUTHORIZED.into_response()
                            }
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, routes).await });
            let api = ComputeClient {
                client: client().unwrap(),
                server,
                token: if case == "unauthorized" {
                    "wrong"
                } else {
                    "fixture-token"
                }
                .into(),
            };
            let state =
                serde_json::to_value(api.config_state(load_config(&db.conn).await.unwrap()).await)
                    .unwrap();
            assert_eq!(
                state["avatar_data_url"],
                if case == "ok" {
                    json!(expected)
                } else {
                    Value::Null
                },
                "{case}"
            );
            assert_eq!(state["username"], "alice");
            assert_eq!(state["signed_in"], true);
            assert_eq!(state["billing"]["balance_micros"], 42);
            assert_eq!(
                requests.load(Ordering::Relaxed),
                usize::from(!matches!(
                    case,
                    "external" | "wrong-path" | "notionists" | "uninitialized" | "missing"
                )),
                "{case}"
            );
            task.abort();
        }
    }

    #[tokio::test]
    async fn signed_out_config_has_no_account_avatar() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = serde_json::to_value(get_config_core(&db.conn).await.unwrap()).unwrap();
        assert_eq!(state["signed_in"], false);
        for field in ["username", "avatar_url", "avatar_seed", "avatar_source"] {
            assert!(state[field].is_null(), "{field}");
        }
    }

    #[tokio::test]
    async fn desktop_login_uses_registered_redirect_and_pkce() {
        use axum::{routing::post, Form};
        use std::collections::HashMap;
        use std::sync::{Arc, OnceLock};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let discovery_issuer = issuer.clone();
        let config_issuer = issuer.clone();
        let expected = Arc::new(OnceLock::<(String, String)>::new());
        let token_request = expected.clone();
        let routes = Router::new()
            .route(
                "/api/v1/auth/config",
                get(move || async move {
                    Json(json!({"issuer_url": config_issuer, "client_id": "heph"}))
                }),
            )
            .route(
                "/.well-known/openid-configuration",
                get(move || async move {
                    Json(json!({
                        "issuer": discovery_issuer,
                        "authorization_endpoint": format!("{discovery_issuer}/authorize"),
                        "token_endpoint": format!("{discovery_issuer}/token"),
                    }))
                }),
            )
            .route(
                "/token",
                post(
                    move |Form(form): Form<HashMap<String, String>>| async move {
                        assert_eq!(form["grant_type"], "authorization_code");
                        assert_eq!(form["code"], "code+/=");
                        assert_eq!(form["client_id"], "heph");
                        let (redirect, challenge) = token_request.get().unwrap();
                        assert_eq!(&form["redirect_uri"], redirect);
                        assert_eq!(
                            &URL_SAFE_NO_PAD
                                .encode(Sha256::digest(form["code_verifier"].as_bytes())),
                            challenge
                        );
                        StatusCode::FORBIDDEN
                    },
                ),
            );
        let server = tokio::spawn(async move { axum::serve(listener, routes).await });
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        app_metadata_service::upsert_value(
            &db.conn,
            SETTINGS_KEY,
            &json!({"server_url": issuer, "heph_bin": "heph", "auto_inject_mcp": false, "enabled": true}).to_string(),
        )
        .await
        .unwrap();

        let login = login_core(&db.conn, None).await.unwrap();
        let auth_url = Url::parse(&login.authorization_url).unwrap();
        let params: HashMap<_, _> = auth_url.query_pairs().into_owned().collect();
        let redirect = Url::parse(&params["redirect_uri"]).unwrap();
        assert_eq!(redirect.scheme(), "http");
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert!(redirect.port().is_some());
        assert_eq!(redirect.path(), "/callback");
        assert!(redirect.query().is_none());
        assert_eq!(params["code_challenge_method"], "S256");
        expected
            .set((redirect.to_string(), params["code_challenge"].clone()))
            .unwrap();

        let callback = |state: &str| LoginCallback {
            state: state.to_owned(),
            code: Some("code+/=".into()),
            error: None,
        };
        for (state, web) in [("wrong-state", false), (&params["state"], true)] {
            let error = finish_login_core(&db.conn, callback(state), web)
                .await
                .unwrap_err();
            assert!(matches!(error.code, AppErrorCode::InvalidInput));
        }
        let error = finish_login_core(&db.conn, callback(&params["state"]), false)
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::PermissionDenied));
        let error = finish_login_core(&db.conn, callback(&params["state"]), false)
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        server.abort();
    }

    #[test]
    fn devpod_terminal_rejects_invalid_names() {
        for name in [
            "",
            "-pod",
            "pod-",
            "--server",
            "POD",
            "pod.name",
            "pod_name",
            "pod/sub",
            "pod;cmd",
            "pod\n",
            " pod",
            "pod ",
            "pöd",
            &"a".repeat(64),
        ] {
            let error = validate_devpod_name(name).unwrap_err();
            assert!(matches!(error.code, AppErrorCode::InvalidInput), "{name:?}");
        }
        for name in ["a", "42", "train-02", &"a".repeat(63)] {
            validate_devpod_name(name).unwrap();
        }
    }

    #[test]
    fn devpod_terminal_constructs_cli_arguments() {
        let mut config = HephaestusConfig::default();
        assert_eq!(
            devpod_terminal_args(&config, "train-02").unwrap(),
            ["dev", "shell", "train-02"]
        );
        config.server_url = "https://compute.example.test/api".into();
        assert_eq!(
            devpod_terminal_args(&config, "train-02").unwrap(),
            [
                "dev",
                "shell",
                "train-02",
                "--server",
                "https://compute.example.test/api"
            ]
        );
        config.server_url = "--some-other-flag".into();
        assert!(devpod_terminal_args(&config, "train-02").is_err());
    }

    #[tokio::test]
    async fn saves_injection_toggle_without_rechecking_unchanged_server() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let config = HephaestusConfig {
            enabled: true,
            server_url: format!("http://{}", listener.local_addr().unwrap()),
            ..HephaestusConfig::default()
        };
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/healthz", get(|| async { StatusCode::BAD_GATEWAY })),
            )
            .await
        });
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        app_metadata_service::upsert_value(
            &db.conn,
            SETTINGS_KEY,
            &serde_json::to_string(&config).unwrap(),
        )
        .await
        .unwrap();

        let state = set_config_core(
            &db.conn,
            HephaestusConfig {
                auto_inject_mcp: true,
                ..config
            },
        )
        .await
        .unwrap();
        assert!(state.config.auto_inject_mcp);
        assert!(load_config(&db.conn).await.unwrap().auto_inject_mcp);
        task.abort();
    }

    #[tokio::test]
    async fn independent_resources_preserve_shapes_and_isolate_errors() {
        let routes = Router::new()
            .route(
                "/api/v1/quota",
                get(|| async { Json(json!({"local_queue": {}, "cluster_queue": {}})) }),
            )
            .route("/api/v1/jobs", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/api/v1/devpods",
                get(|| async { Json(json!([{"name": "studio"}])) }),
            )
            .route("/api/v1/workflows", get(|| async { Json(json!(null)) }))
            .route("/api/v1/volumes", get(|| async { Json(json!([])) }))
            .route(
                "/api/v1/flavors",
                get(|| async { Json(json!([{"name": "cpu"}])) }),
            );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let mut api = ComputeClient {
            client: client().unwrap(),
            server: http_url(&format!("http://{}", listener.local_addr().unwrap())).unwrap(),
            token: "fixture".into(),
        };
        let task = tokio::spawn(async move { axum::serve(listener, routes).await });

        assert!(matches!(
            api.list_jobs().await.unwrap_err().code,
            AppErrorCode::PermissionDenied
        ));
        assert_eq!(
            api.get_quota().await.unwrap(),
            json!({"local_queue": {}, "cluster_queue": {}})
        );
        assert_eq!(
            api.list_devpods().await.unwrap(),
            vec![json!({"name": "studio"})]
        );
        assert!(api.list_workflows().await.unwrap().is_empty());
        assert_eq!(api.list_volumes().await.unwrap(), Some(vec![]));
        assert!(api.list_secrets().await.unwrap().is_none());
        assert_eq!(
            api.list_flavors().await.unwrap(),
            Some(vec![json!({"name": "cpu"})])
        );
        task.abort();

        let routes = Router::new().route("/api/v1/secrets", get(|| async { Json(json!([])) }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        api.server = http_url(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, routes).await });
        assert!(api.list_volumes().await.unwrap().is_none());
        assert!(api.list_secrets().await.unwrap().unwrap().is_empty());
        task.abort();
    }

    #[tokio::test]
    async fn overview_identifies_invalid_jobs_response() {
        let routes = Router::new()
            .route("/api/v1/me", get(|| async { Json(json!({})) }))
            .route("/api/v1/quota", get(|| async { Json(json!({})) }))
            .route("/api/v1/jobs", get(|| async { "invalid JSON" }));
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

        let error = overview(&api).await.err().expect("invalid jobs payload");
        assert!(error.to_string().contains("/api/v1/jobs"));
        assert!(error.to_string().contains("json_decode"));
        task.abort();
    }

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
        assert!(result.billing.is_none());
        assert!(result.volumes.is_none());
        assert!(result.secrets.is_none());
        let error = api.list("/api/v1/denied", true).await.unwrap_err();
        assert!(matches!(error.code, AppErrorCode::PermissionDenied));
        task.abort();
    }

    #[tokio::test]
    async fn overview_returns_phase_six_metadata_without_secret_values() {
        let routes = Router::new()
            .route("/api/v1/me", get(|| async { Json(json!({"username":"alice"})) }))
            .route("/api/v1/quota", get(|| async { Json(json!({})) }))
            .route("/api/v1/jobs", get(|| async { Json(json!([])) }))
            .route("/api/v1/devpods", get(|| async {
                Json(json!([{"name":"studio","stop_reason":"idle","ports":[8888]}]))
            }))
            .route("/api/v1/billing/summary", get(|| async {
                Json(json!({"mode":"prepaid","currency":"USD","billing_state":"warning","balance_micros":25}))
            }))
            .route("/api/v1/volumes", get(|| async { Json(json!([{"name":"work","size":"10Gi"}])) }))
            .route("/api/v1/secrets", get(|| async {
                Json(json!([{"name":"git","keys":["token"],"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","values":{"token":"must-not-escape"}}]))
            }));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let server = http_url(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, routes).await });
        let api = ComputeClient {
            client: client().unwrap(),
            server,
            token: "fixture".into(),
        };
        let result = serde_json::to_value(overview(&api).await.unwrap()).unwrap();
        assert_eq!(
            result["billing"],
            json!({
                "billing_mode":"prepaid", "currency":"USD", "billing_state":"warning", "balance_micros":25
            })
        );
        assert_eq!(result["volumes"][0]["size"], "10Gi");
        assert_eq!(result["devpods"][0]["stop_reason"], "idle");
        assert_eq!(result["devpods"][0]["ports"], json!([8888]));
        assert_eq!(result["secrets"][0]["keys"], json!(["token"]));
        assert!(!result.to_string().contains("must-not-escape"));
        task.abort();
    }

    #[test]
    fn refresh_window_checks_both_expirations() {
        let now = Utc::now();
        let mut credentials: Credentials = serde_json::from_value(json!({
            "server": "https://compute.example.test",
            "issuer": "https://login.example.test",
            "client_id": "heph",
            "id_token": "id",
            "id_expiry": now + chrono::Duration::minutes(5),
            "token": {"access_token": "access", "refresh_token":"refresh"}
        }))
        .unwrap();
        assert!(!credentials.needs_refresh(now));
        credentials.token.expiry = Some(now + chrono::Duration::seconds(20));
        assert!(credentials.needs_refresh(now));
        credentials.token.expiry = None;
        credentials.id_expiry = now + chrono::Duration::seconds(20);
        assert!(credentials.needs_refresh(now));
    }

    #[tokio::test]
    async fn refresh_updates_the_shared_file_and_retains_an_omitted_refresh_token() {
        use axum::{routing::post, Form};
        use std::collections::HashMap;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let discovery_issuer = issuer.clone();
        let expiry = Utc::now() + chrono::Duration::minutes(10);
        let payload = URL_SAFE_NO_PAD.encode(json!({"exp": expiry.timestamp()}).to_string());
        let id_token = format!("fixture.{payload}.signature");
        let fresh_token = id_token.clone();
        let expected_bearer = format!("Bearer {id_token}");
        let routes = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move {
                    Json(json!({
                        "issuer": discovery_issuer,
                        "authorization_endpoint": format!("{discovery_issuer}/authorize"),
                        "token_endpoint": format!("{discovery_issuer}/token"),
                    }))
                }),
            )
            .route(
                "/token",
                post(
                    move |Form(form): Form<HashMap<String, String>>| async move {
                        assert_eq!(form["grant_type"], "refresh_token");
                        assert_eq!(form["client_id"], "heph");
                        assert_eq!(form["refresh_token"], "old-refresh");
                        Json(json!({
                            "token_type": "Bearer",
                            "access_token": "fresh-access",
                            "expires_in": 600,
                            "id_token": fresh_token,
                        }))
                    },
                ),
            )
            .route(
                "/api/v1/me",
                get(move |headers: HeaderMap| async move {
                    assert_eq!(headers["authorization"].to_str().unwrap(), expected_bearer);
                    Json(json!({"username": "alice"}))
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, routes).await });
        let server = http_url(&issuer).unwrap();
        let credentials: Credentials = serde_json::from_value(json!({
            "server": issuer,
            "issuer": issuer,
            "client_id": "heph",
            "id_token": "expired",
            "id_expiry": "2020-01-01T00:00:00Z",
            "token": {"access_token": "expired", "refresh_token": "old-refresh"}
        }))
        .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("next-hephaestus/credentials.json");
        save_credentials(path.clone(), credentials).await.unwrap();
        let before = read_credentials(&path).await.unwrap().unwrap();
        let refreshed = refresh_credentials(&client().unwrap(), &server, &before)
            .await
            .unwrap();
        save_credentials(path.clone(), refreshed).await.unwrap();
        let persisted = read_credentials(&path).await.unwrap().unwrap();
        assert_eq!(persisted.id_token, id_token);
        assert_eq!(persisted.id_expiry.timestamp(), expiry.timestamp());
        assert_eq!(persisted.token.access_token, "fresh-access");
        assert_eq!(persisted.token.refresh_token, "old-refresh");
        assert!(!persisted.needs_refresh(Utc::now()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        task.abort();
    }

    #[test]
    fn credentials_match_only_the_configured_server() {
        let creds: Credentials = serde_json::from_value(json!({
            "server": "https://compute.example.test/cluster/",
            "issuer": "https://login.example.test",
            "client_id": "heph",
            "id_token": "fixture-id-token",
            "id_expiry": "2026-01-01T00:00:00Z",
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
    pub async fn hephaestus_set_auto_inject_mcp(
        db: State<'_, AppDatabase>,
        auto_inject_mcp: bool,
    ) -> Result<bool, HephaestusError> {
        set_auto_inject_mcp_core(&db.conn, auto_inject_mcp).await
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
    pub async fn hephaestus_get_quota(
        db: State<'_, AppDatabase>,
    ) -> Result<Value, HephaestusError> {
        get_quota_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_jobs(
        db: State<'_, AppDatabase>,
    ) -> Result<Vec<Value>, HephaestusError> {
        list_jobs_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_devpods(
        db: State<'_, AppDatabase>,
    ) -> Result<Vec<Value>, HephaestusError> {
        list_devpods_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_workflows(
        db: State<'_, AppDatabase>,
    ) -> Result<Vec<Value>, HephaestusError> {
        list_workflows_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_volumes(
        db: State<'_, AppDatabase>,
    ) -> Result<Option<Vec<Value>>, HephaestusError> {
        list_volumes_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_secrets(
        db: State<'_, AppDatabase>,
    ) -> Result<Option<Vec<SecretMetadata>>, HephaestusError> {
        list_secrets_core(&db.conn).await
    }

    #[tauri::command]
    pub async fn hephaestus_list_flavors(
        db: State<'_, AppDatabase>,
    ) -> Result<Option<Vec<Value>>, HephaestusError> {
        list_flavors_core(&db.conn).await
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

    #[tauri::command]
    pub async fn hephaestus_stop_devpod(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        update_devpod_core(&db.conn, &name, DevpodAction::Stop).await
    }

    #[tauri::command]
    pub async fn hephaestus_start_devpod(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        update_devpod_core(&db.conn, &name, DevpodAction::Start).await
    }

    #[tauri::command]
    pub async fn hephaestus_open_devpod_terminal(
        db: State<'_, AppDatabase>,
        manager: State<'_, TerminalManager>,
        app_handle: tauri::AppHandle,
        window: tauri::WebviewWindow,
        name: String,
        terminal_id: String,
    ) -> Result<(), HephaestusError> {
        open_devpod_terminal_core(
            &db.conn,
            &manager,
            EventEmitter::from_app(&app_handle),
            window.label().to_string(),
            &name,
            terminal_id,
        )
        .await
    }

    #[tauri::command]
    pub async fn hephaestus_resize_devpod(
        db: State<'_, AppDatabase>,
        name: String,
        flavor: String,
    ) -> Result<(), HephaestusError> {
        update_devpod_core(&db.conn, &name, DevpodAction::Resize { flavor }).await
    }

    #[tauri::command]
    pub async fn hephaestus_create_volume(
        db: State<'_, AppDatabase>,
        volume: CreateVolume,
    ) -> Result<Value, HephaestusError> {
        create_volume_core(&db.conn, volume).await
    }

    #[tauri::command]
    pub async fn hephaestus_delete_volume(
        db: State<'_, AppDatabase>,
        name: String,
    ) -> Result<(), HephaestusError> {
        delete_resource_core(&db.conn, Resource::Volume, &name).await
    }
}
