use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::StreamExt;
use reqwest::{header, Client};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;
use url::Url;

use crate::chat_channel::{
    manager::ChatChannelManager,
    types::{MessageLevel, RichMessage},
};
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::hephaestus::stream_credentials;

const CREDENTIAL_POLL: Duration = Duration::from_secs(5);
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const MAX_EVENT_BYTES: usize = 128 * 1024;
const EVENT_NAME: &str = "hephaestus://event";

pub struct HephaestusEventBridge;

impl HephaestusEventBridge {
    /// Run once per app process. Standalone web callers must use single-owner authentication.
    pub async fn run(
        db: DatabaseConnection,
        data_dir: PathBuf,
        emitter: EventEmitter,
        channels: ChatChannelManager,
    ) {
        let client = match Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(45))
            .build()
        {
            Ok(client) => client,
            Err(err) => {
                tracing::warn!(%err, "Cannot initialize Hephaestus event client");
                return;
            }
        };
        let (credentials_tx, mut credentials_rx) = watch::channel(None);
        tokio::spawn(async move {
            while !credentials_tx.is_closed() {
                // Let an in-flight refresh finish even if the stream disconnects.
                let credentials = stream_credentials(&db).await.ok();
                credentials_tx.send_if_modified(|current| {
                    if *current == credentials {
                        return false;
                    }
                    *current = credentials;
                    true
                });
                tokio::select! {
                    () = credentials_tx.closed() => return,
                    () = tokio::time::sleep(CREDENTIAL_POLL) => {}
                }
            }
        });

        let mut backoff = MIN_BACKOFF;
        loop {
            let credentials = credentials_rx.borrow_and_update().clone();
            let Some((server, token)) = credentials else {
                backoff = MIN_BACKOFF;
                if credentials_rx.changed().await.is_err() {
                    break;
                }
                continue;
            };
            let started = Instant::now();
            let mut stream_change = credentials_rx.clone();
            let result = async {
                let mut cursor = Cursor::load(cursor_path(&data_dir, &server, &token)?).await?;
                consume(
                    &client,
                    &server,
                    &token,
                    &mut cursor,
                    async {
                        let _ = stream_change.changed().await;
                    },
                    |alert| forward(&emitter, &channels, alert),
                )
                .await
            }
            .await;
            if let Err(err) = result {
                tracing::debug!(%err, "Hephaestus event stream disconnected");
            }
            if started.elapsed() >= Duration::from_secs(15) {
                backoff = MIN_BACKOFF;
            }
            tokio::select! {
                biased;
                changed = credentials_rx.changed() => {
                    if changed.is_err() { break; }
                    backoff = MIN_BACKOFF;
                }
                () = tokio::time::sleep(backoff) => backoff = (backoff * 2).min(MAX_BACKOFF),
            }
        }
    }
}

#[derive(Deserialize)]
struct Identity {
    iss: String,
    sub: String,
}

fn cursor_path(data_dir: &Path, server: &Url, token: &str) -> io::Result<PathBuf> {
    // These claims scope local cursor storage. Authentication is performed by the server.
    let payload = token
        .split('.')
        .nth(1)
        .and_then(|value| URL_SAFE_NO_PAD.decode(value).ok());
    let identity: Identity = payload
        .as_deref()
        .and_then(|value| serde_json::from_slice(value).ok())
        .filter(|identity: &Identity| !identity.iss.is_empty() && !identity.sub.is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Missing Hephaestus account identity",
            )
        })?;
    let mut key = Sha256::new();
    for part in [
        server.as_str().trim_end_matches('/'),
        &identity.iss,
        &identity.sub,
    ] {
        key.update((part.len() as u64).to_be_bytes());
        key.update(part.as_bytes());
    }
    Ok(data_dir.join(format!("hephaestus-events-{:x}.cursor", key.finalize())))
}

struct Cursor {
    path: PathBuf,
    id: u64,
}

impl Cursor {
    async fn load(path: PathBuf) -> io::Result<Self> {
        let id = match tokio::fs::read_to_string(&path).await {
            Ok(value) => value.trim().parse().map_err(io::Error::other)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
            Err(err) => return Err(err),
        };
        Ok(Self { path, id })
    }

    async fn advance(&mut self, id: u64) -> io::Result<()> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let parent = path.parent().expect("cursor path has a parent");
            std::fs::create_dir_all(parent)?;
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            write!(file, "{id}")?;
            file.as_file().sync_all()?;
            file.persist(path).map_err(|err| err.error)?;
            Ok::<(), io::Error>(())
        })
        .await??;
        self.id = id;
        Ok(())
    }
}

#[derive(Deserialize)]
struct PlatformEvent {
    id: u64,
    kind: String,
    #[serde(default)]
    resource_name: String,
    #[serde(default)]
    message: String,
}

#[derive(Serialize)]
struct Alert {
    id: u64,
    kind: String,
    title: String,
    body: String,
    level: MessageLevel,
}

impl PlatformEvent {
    fn into_alert(self) -> Option<Alert> {
        use MessageLevel::{Error, Info, Warning};
        let (title, level) = match self.kind.as_str() {
            "job.succeeded" => ("Job succeeded", Info),
            "job.failed" => ("Job failed", Error),
            "workflow.failed" => ("Workflow failed", Error),
            "devpod.idle_stopped" => ("Idle DevPod stopped", Info),
            "devpod.billing_hold" => ("DevPod on billing hold", Warning),
            "billing.warning" => ("Balance below zero", Warning),
            "billing.suspended" => ("Compute suspended", Error),
            "billing.recovered" => ("Balance recovered", Info),
            _ => return None,
        };
        let title = if self.resource_name.is_empty() {
            title.to_owned()
        } else {
            format!("{title}: {}", self.resource_name)
        };
        Some(Alert {
            id: self.id,
            kind: self.kind,
            title,
            body: self.message,
            level,
        })
    }
}

async fn consume<F, Fut>(
    client: &Client,
    server: &Url,
    token: &str,
    cursor: &mut Cursor,
    credentials_changed: impl Future<Output = ()>,
    forward_alert: F,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
where
    F: Fn(Alert) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut request = client
        .get(format!(
            "{}/api/v1/events/stream",
            server.as_str().trim_end_matches('/')
        ))
        .header(header::ACCEPT, "text/event-stream")
        .bearer_auth(token)
        .query(&[("after", cursor.id)]);
    if cursor.id > 0 {
        request = request.header("Last-Event-ID", cursor.id.to_string());
    }
    tokio::pin!(credentials_changed);
    let response = tokio::select! {
        biased;
        () = &mut credentials_changed => return Ok(()),
        response = request.send() => response?.error_for_status()?,
    };
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if content_type.split(';').next().map(str::trim) != Some("text/event-stream") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a Hephaestus SSE stream",
        )
        .into());
    }
    let reader = StreamReader::new(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(io::Error::other)),
    );
    let mut lines = FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_EVENT_BYTES));
    let mut data = String::new();
    let mut frame_id: Option<u64> = None;
    while let Some(line) = tokio::select! {
        biased;
        () = &mut credentials_changed => return Ok(()),
        line = lines.next() => line,
    } {
        let line = line?;
        if line.is_empty() {
            let id = frame_id.take();
            let event = serde_json::from_str::<PlatformEvent>(&data).ok();
            data.clear();
            if let Some(event) =
                event.filter(|event| event.id > cursor.id && id.is_none_or(|id| id == event.id))
            {
                // Checkpoint before best-effort delivery so replay does not resend an alert.
                cursor.advance(event.id).await?;
                if let Some(alert) = event.into_alert() {
                    forward_alert(alert).await;
                }
            }
        } else if let Some(id) = line.strip_prefix("id:") {
            frame_id = id.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("data:") {
            if data.len() + value.len() + 1 > MAX_EVENT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Hephaestus SSE event too large",
                )
                .into());
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        }
    }
    Ok(())
}

async fn forward(emitter: &EventEmitter, channels: &ChatChannelManager, alert: Alert) {
    #[cfg(feature = "tauri-runtime")]
    if let EventEmitter::Tauri(app) = emitter {
        use tauri::Emitter;
        // Account alerts stay on the owning desktop when an embedded web server is running.
        let _ = app.emit(EVENT_NAME, &alert);
        if let Err(err) = super::notification::post_system_notification(
            app,
            format!("Hephaestus: {}", alert.title),
            alert.body.clone(),
            None,
        )
        .await
        {
            tracing::debug!(%err, "Could not post Hephaestus desktop notification");
        }
    } else {
        emit_event(emitter, EVENT_NAME, &alert);
    }
    #[cfg(not(feature = "tauri-runtime"))]
    emit_event(emitter, EVENT_NAME, &alert);

    channels
        .send_to_all(&RichMessage {
            title: Some(format!("Hephaestus: {}", alert.title)),
            body: alert.body,
            fields: Vec::new(),
            level: alert.level,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body, extract::State, http::Request, response::IntoResponse, routing::get, Router,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MockStream {
        requests: Mutex<Vec<(String, Option<String>)>>,
    }

    async fn stream(
        State(state): State<Arc<MockStream>>,
        request: Request<Body>,
    ) -> impl IntoResponse {
        assert_eq!(
            request.headers()[reqwest::header::AUTHORIZATION],
            "Bearer test-token"
        );
        let mut requests = state.requests.lock().unwrap();
        requests.push((
            request.uri().query().unwrap_or_default().to_owned(),
            request
                .headers()
                .get("last-event-id")
                .map(|v| v.to_str().unwrap().to_owned()),
        ));
        let frames: Vec<&'static str> = if requests.len() == 1 {
            vec![
                ": keepalive\r\n\r\nid: 2\r\nevent: job.succeeded\r\nda",
                "ta: {\"id\":2,\"kind\":\"job.succeeded\",\r\ndata: \"resource_name\":\"train\",\"message\":\"Training completed\"}\r\n\r\n",
                "id: 3\nevent: job.started\ndata: {\"id\":3,\"kind\":\"job.started\"}\n\n",
            ]
        } else {
            vec![
                "id: 2\nevent: job.succeeded\ndata: {\"id\":2,\"kind\":\"job.succeeded\",\"resource_name\":\"train\"}\n\n",
                "id: 4\nevent: billing.suspended\ndata: {\"id\":4,\"kind\":\"billing.suspended\",\"message\":\"Grace period expired\"}\n\n",
            ]
        };
        (
            [(
                reqwest::header::CONTENT_TYPE,
                "text/event-stream; charset=utf-8",
            )],
            Body::from_stream(futures::stream::iter(
                frames.into_iter().map(Ok::<_, std::io::Error>),
            )),
        )
    }

    #[tokio::test]
    async fn resumes_from_disk_and_only_forwards_new_supported_events() {
        let server = Arc::new(MockStream::default());
        let app = Router::new()
            .route("/api/v1/events/stream", get(stream))
            .with_state(server.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("test.cursor");
        let client = Client::new();
        let delivered = Mutex::new(Vec::new());
        let forward = |alert: Alert| {
            delivered
                .lock()
                .unwrap()
                .push((alert.id, alert.title, alert.body));
            std::future::ready(())
        };

        let mut cursor = Cursor::load(path.clone()).await.unwrap();
        consume(
            &client,
            &url,
            "test-token",
            &mut cursor,
            std::future::pending(),
            forward,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "3");

        let mut restarted = Cursor::load(path.clone()).await.unwrap();
        consume(
            &client,
            &url,
            "test-token",
            &mut restarted,
            std::future::pending(),
            forward,
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), "4");
        assert_eq!(
            *server.requests.lock().unwrap(),
            [
                ("after=0".into(), None),
                ("after=3".into(), Some("3".into())),
            ]
        );
        assert_eq!(
            delivered.into_inner().unwrap(),
            [
                (
                    2,
                    "Job succeeded: train".into(),
                    "Training completed".into()
                ),
                (4, "Compute suspended".into(), "Grace period expired".into()),
            ]
        );
        task.abort();
    }

    #[test]
    fn cursor_scope_survives_token_rotation_and_isolates_accounts() {
        let token = |sub: &str, exp: u64| {
            let claims =
                serde_json::json!({"iss": "https://login.example", "sub": sub, "exp": exp});
            format!(
                "header.{}.signature",
                URL_SAFE_NO_PAD.encode(claims.to_string())
            )
        };
        let data_dir = Path::new("data");
        let server = Url::parse("https://compute.example").unwrap();
        let alice = cursor_path(data_dir, &server, &token("alice", 100)).unwrap();

        assert_eq!(
            alice,
            cursor_path(data_dir, &server, &token("alice", 200)).unwrap()
        );
        assert_ne!(
            alice,
            cursor_path(data_dir, &server, &token("bob", 100)).unwrap()
        );
        assert_ne!(
            alice,
            cursor_path(
                data_dir,
                &Url::parse("https://other.example").unwrap(),
                &token("alice", 100)
            )
            .unwrap()
        );
    }
}
