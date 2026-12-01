use std::{sync::Arc, time::Duration};

use axum::http::{header, StatusCode};
use axum_test::{TestServer, TestWebSocket};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Value};

use crate::app_state::AppState;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::models::AgentType;

use super::{router::build_router, shutdown::ShutdownSignal};

const TOKEN: &str = "mobile-protocol-test-token";

fn app_router(state: Arc<AppState>) -> axum::Router {
    build_router(
        state.clone(),
        TOKEN.into(),
        state.data_dir.clone(),
        Arc::new(ShutdownSignal::new()),
    )
}

#[tokio::test]
async fn mobile_http_auth_health_workspaces_and_saved_sessions() {
    let data_dir = tempfile::tempdir().unwrap();
    let workspace = data_dir.path().join("mobile-workspace");
    let workspace = workspace.to_str().unwrap();
    let db = fresh_in_memory_db().await;
    let folder_id = seed_folder(&db, workspace).await;
    let conversation_id = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
    let server = TestServer::new(app_router(Arc::new(AppState::new_for_test(
        db,
        data_dir.path().into(),
    ))))
    .unwrap();

    let denied = server.post("/api/health").json(&json!({})).await;
    assert_eq!(denied.status_code(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        denied.header(header::WWW_AUTHENTICATE),
        r#"Bearer realm="codeg""#
    );

    let auth = format!("Bearer {TOKEN}");
    let health = server
        .post("/api/health")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .await;
    assert_eq!(health.status_code(), StatusCode::OK);
    let health: Value = health.json();
    assert_eq!(health["status"], "ok");
    assert!(health["version"].is_string());

    let folders = server
        .post("/api/list_open_folder_details")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .await;
    assert_eq!(folders.status_code(), StatusCode::OK);
    let folders: Vec<Value> = folders.json();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0]["id"], folder_id);
    assert_eq!(folders[0]["path"], workspace);
    assert_eq!(folders[0]["name"], "mobile-workspace");

    let session = server
        .post("/api/get_folder_conversation")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({"conversationId": conversation_id}))
        .await;
    assert_eq!(session.status_code(), StatusCode::OK);
    let session: Value = session.json();
    assert_eq!(session["summary"]["id"], conversation_id);
    assert_eq!(session["summary"]["folder_id"], folder_id);
    assert_eq!(session["summary"]["agent_type"], "claude_code");
    assert_eq!(session["turns"], json!([]));
    assert!(session.get("turns_offset").is_none());
}

#[tokio::test]
async fn mobile_hephaestus_routes_keep_their_http_methods_and_auth() {
    let data_dir = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new_for_test(
        fresh_in_memory_db().await,
        data_dir.path().into(),
    ));
    let server = TestServer::new(app_router(state)).unwrap();

    let auth = format!("Bearer {TOKEN}");
    for command in [
        "get_config",
        "set_config",
        "set_auto_inject_mcp",
        "login",
        "logout",
        "get_overview",
        "get_job_logs",
        "get_workflow_logs",
        "cancel_job",
        "delete_devpod",
        "open_devpod_terminal",
        "delete_workflow",
    ] {
        let path = format!("/api/hephaestus/{command}");
        let denied = server.post(&path).json(&json!({})).await;
        assert_eq!(denied.status_code(), StatusCode::UNAUTHORIZED, "{path}");

        let get = server
            .get(&path)
            .add_header(header::AUTHORIZATION, &auth)
            .await;
        assert_eq!(get.status_code(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
        assert_eq!(get.header(header::ALLOW), "POST", "{path}");
    }

    let config = server
        .post("/api/hephaestus/get_config")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .await;
    assert_eq!(config.status_code(), StatusCode::OK);
    let config: Value = config.json();
    assert!(config["signed_in"].is_boolean());
    assert!(config["config"]["server_url"].is_string());
    assert_eq!(config["config"]["heph_bin"], "heph");
    assert_eq!(config["config"]["auto_inject_mcp"], false);
    assert_eq!(config["config"]["enabled"], false);

    let terminal = server
        .post("/api/hephaestus/open_devpod_terminal")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({"name": "--server", "terminalId": "devpod-terminal"}))
        .await;
    assert_eq!(terminal.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(terminal.json::<Value>()["code"], "invalid_input");

    let callback = server.get("/api/hephaestus/callback").await;
    assert_eq!(callback.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(callback.header(header::CACHE_CONTROL), "no-store");
    assert!(callback
        .header(header::CONTENT_TYPE)
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
}

#[tokio::test]
async fn hephaestus_injection_toggle_only_writes_the_local_flag() {
    let upstream = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let mut config = json!({
        "enabled": true,
        "server_url": format!("http://{}", upstream.local_addr().unwrap()),
        "heph_bin": "/custom/heph",
        "auto_inject_mcp": false,
    });
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let upstream_calls = calls.clone();
    let upstream_task = tokio::spawn(async move {
        axum::serve(
            upstream,
            axum::Router::new().fallback(move || {
                let upstream_calls = upstream_calls.clone();
                async move {
                    upstream_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    StatusCode::BAD_GATEWAY
                }
            }),
        )
        .await
        .unwrap();
    });
    let data_dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let conn = db.conn.clone();
    use crate::db::service::app_metadata_service::{get_value, upsert_value};
    upsert_value(&conn, "next_hephaestus", &config.to_string())
        .await
        .unwrap();
    let server = TestServer::new(app_router(Arc::new(AppState::new_for_test(
        db,
        data_dir.path().into(),
    ))))
    .unwrap();

    let xdg = tempfile::tempdir().unwrap();
    let credential_dir = xdg.path().join("next-hephaestus");
    std::fs::create_dir(&credential_dir).unwrap();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    serde_json::to_writer(
        options
            .open(credential_dir.join("credentials.json"))
            .unwrap(),
        &json!({
            "server": config["server_url"],
            "issuer": config["server_url"],
            "client_id": "heph",
            "id_token": "test-id-token",
            "id_expiry": chrono::Utc::now() + chrono::Duration::hours(1),
            "token": {"access_token": "test-access-token"},
        }),
    )
    .unwrap();

    use std::sync::atomic::Ordering::Relaxed;
    let auth = format!("Bearer {TOKEN}");
    temp_env::async_with_vars([("XDG_CONFIG_HOME", Some(xdg.path()))], async {
        let account = server
            .post("/api/hephaestus/get_config")
            .add_header(header::AUTHORIZATION, &auth)
            .json(&json!({}))
            .await;
        assert_eq!(account.status_code(), StatusCode::OK);
        assert_eq!(calls.swap(0, Relaxed), 2);

        let saved = server
            .post("/api/hephaestus/set_auto_inject_mcp")
            .add_header(header::AUTHORIZATION, &auth)
            .json(&json!({"autoInjectMcp": true}))
            .await;
        assert_eq!(saved.status_code(), StatusCode::OK);
        assert!(saved.json::<bool>());
        assert_eq!(calls.load(Relaxed), 0);
    })
    .await;

    config["auto_inject_mcp"] = json!(true);
    let stored = get_value(&conn, "next_hephaestus").await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), config);
    upstream_task.abort();
}

#[tokio::test]
async fn hephaestus_resource_routes_require_auth_and_post() {
    let data_dir = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new_for_test(
        fresh_in_memory_db().await,
        data_dir.path().into(),
    ));
    let server = TestServer::new(app_router(state)).unwrap();
    let auth = format!("Bearer {TOKEN}");

    for command in [
        "get_quota",
        "list_jobs",
        "list_devpods",
        "list_workflows",
        "list_volumes",
        "list_secrets",
        "list_flavors",
    ] {
        let path = format!("/api/hephaestus/{command}");
        let denied = server.post(&path).json(&json!({})).await;
        assert_eq!(denied.status_code(), StatusCode::UNAUTHORIZED, "{path}");

        let get = server
            .get(&path)
            .add_header(header::AUTHORIZATION, &auth)
            .await;
        assert_eq!(get.status_code(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
        assert_eq!(get.header(header::ALLOW), "POST", "{path}");

        let post = server
            .post(&path)
            .add_header(header::AUTHORIZATION, &auth)
            .json(&json!({}))
            .await;
        assert_eq!(
            post.json::<Value>()["code"],
            "configuration_missing",
            "{path}"
        );
    }
}

#[tokio::test]
async fn mobile_websocket_negotiates_protocol_and_sends_legacy_event_envelopes() {
    let data_dir = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new_for_test(
        fresh_in_memory_db().await,
        data_dir.path().into(),
    ));
    let server = TestServer::builder()
        .http_transport()
        .build(app_router(state))
        .unwrap();

    let denied = server.get_websocket("/ws/events").await;
    assert_eq!(denied.status_code(), StatusCode::UNAUTHORIZED);

    let response = server
        .get_websocket("/ws/events")
        .add_header(
            header::SEC_WEBSOCKET_PROTOCOL,
            format!(
                "codeg-events, codeg-token.{}",
                URL_SAFE_NO_PAD.encode(TOKEN)
            ),
        )
        .await;
    assert_eq!(response.status_code(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        response.header(header::SEC_WEBSOCKET_PROTOCOL),
        "codeg-events"
    );
    let mut socket = response.into_websocket().await;
    assert_eq!(
        next_frame(&mut socket).await,
        json!({"channel": "__ready__", "payload": null})
    );

    let auth = format!("Bearer {TOKEN}");
    let tabs = server
        .post("/api/list_opened_tabs")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({}))
        .await;
    assert_eq!(tabs.status_code(), StatusCode::OK);
    let tabs: Value = tabs.json();
    assert_eq!(tabs["items"], json!([]));
    let version = tabs["version"].as_i64().expect("tab version");

    let save = server
        .post("/api/save_opened_tabs")
        .add_header(header::AUTHORIZATION, &auth)
        .json(&json!({"items": [], "expectedVersion": version, "origin": "mobile"}))
        .await;
    assert_eq!(save.status_code(), StatusCode::OK);
    assert_eq!(
        save.json::<Value>(),
        json!({"accepted": true, "version": version + 1, "tabs": []})
    );
    assert_eq!(
        next_frame(&mut socket).await,
        json!({"channel": "tabs://changed", "payload": {
            "version": version + 1, "origin": "mobile", "tabs": []
        }})
    );
}

async fn next_frame(socket: &mut TestWebSocket) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(3), socket.receive_text())
        .await
        .expect("mobile event frame");
    serde_json::from_str(&frame).expect("JSON event envelope")
}
