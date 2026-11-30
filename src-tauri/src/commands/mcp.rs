use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::mcp_engine;
use crate::app_error::AppCommandError;
use crate::web::event_bridge::EventEmitter;

const MARKETPLACE_OFFICIAL: &str = "official_registry";
const MARKETPLACE_SMITHERY: &str = "smithery";
static MARKETPLACE_HTTP_CLIENT: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent("heph-work-mcp-market/1.0")
        .build()
        .map_err(|e| format!("failed to initialize marketplace HTTP client: {e}"))
});

fn mcp_invalid_input(message: impl Into<String>) -> AppCommandError {
    AppCommandError::invalid_input(message)
}

fn mcp_not_found(message: impl Into<String>) -> AppCommandError {
    AppCommandError::not_found(message)
}

fn mcp_configuration_invalid(message: impl Into<String>) -> AppCommandError {
    AppCommandError::configuration_invalid(message)
}

fn mcp_network(message: impl Into<String>) -> AppCommandError {
    AppCommandError::network(message)
}

/// Build the parameter map for an i18n-tagged MCP error.
fn mcp_i18n_params<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAppType {
    ClaudeCode,
    Codex,
    OpenCode,
    KimiCode,
    Grok,
    Cursor,
    /// `rename_all = "snake_case"` would spell this `deep_seek`, which is NOT
    /// what the rest of the product calls this agent: `AgentType::as_wire`
    /// returns `deepseek`, and that single spelling is what the settings page
    /// sends for every other DeepSeek-shaped request. Two spellings for one
    /// agent means the MCP page rejects an app the agents page accepts.
    #[serde(rename = "deepseek")]
    DeepSeek,
    /// Serializes as `antigravity`, matching `AgentType::as_wire`.
    Antigravity,
    #[serde(rename = "zcode")]
    ZCode,
    #[serde(rename = "minimax_code")]
    MiniMaxCode,
}

/// Every app the local-MCP write paths walk, in the order they walk it.
///
/// `mcp_upsert_local_server` means "these agents and NO others": it upserts into
/// each targeted app and REMOVES the server from each of the rest, so an app
/// missing here silently keeps a stale entry that the next scan reports as a
/// live assignment. `mcp_remove_server`'s "remove from everywhere" branch has
/// the same requirement, and missing an app there is what makes an uninstalled
/// server come back on the next refresh. Both used to keep their own hand-typed
/// copy of this list; one shared constant plus [`tests::all_mcp_apps_is_exhaustive`]
/// (which fails to compile when a variant is added) is what keeps them honest.
pub(crate) const ALL_MCP_APPS: [McpAppType; 10] = [
    McpAppType::ClaudeCode,
    McpAppType::Codex,
    McpAppType::OpenCode,
    McpAppType::KimiCode,
    McpAppType::Grok,
    McpAppType::Cursor,
    McpAppType::DeepSeek,
    McpAppType::Antigravity,
    McpAppType::ZCode,
    McpAppType::MiniMaxCode,
];

#[derive(Debug, Clone, Serialize)]
pub struct LocalMcpServer {
    pub id: String,
    pub spec: Value,
    pub apps: Vec<McpAppType>,
}

/// One agent whose config the scan could not read.
///
/// Carries the reader's own message so the user can go fix the file — the
/// alternative (swallowing it) would leave that agent's servers missing from
/// the list with nothing to explain why.
#[derive(Debug, Clone, Serialize)]
pub struct LocalMcpSourceWarning {
    pub app: McpAppType,
    pub message: String,
}

/// A local scan: every server Heph Work could read, plus a warning per source it
/// could not.
///
/// Deliberately not a bare `Vec<LocalMcpServer>` with a fail-fast error. These
/// config files are owned by other agents and by the user, so any one of them
/// can be half-written at any moment; letting a single unreadable file abort
/// the scan hid EVERY agent's servers behind one error banner (issue #632).
#[derive(Debug, Clone, Serialize)]
pub struct LocalMcpScan {
    pub servers: Vec<LocalMcpServer>,
    pub warnings: Vec<LocalMcpSourceWarning>,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpMarketplaceProvider {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpMarketplaceItem {
    pub provider_id: String,
    pub server_id: String,
    pub name: String,
    pub description: String,
    pub homepage: Option<String>,
    pub remote: bool,
    pub verified: bool,
    pub icon_url: Option<String>,
    pub latest_version: Option<String>,
    pub protocols: Vec<String>,
    pub owner: Option<String>,
    pub namespace: Option<String>,
    pub downloads: Option<u64>,
    pub score: Option<f64>,
    pub is_deployed: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpMarketplaceInstallParameter {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub required: bool,
    pub secret: bool,
    pub kind: String,
    pub default_value: Option<Value>,
    pub placeholder: Option<String>,
    pub enum_values: Vec<String>,
    pub location: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpMarketplaceInstallOption {
    pub id: String,
    pub protocol: String,
    pub label: String,
    pub description: Option<String>,
    pub spec: Value,
    pub parameters: Vec<McpMarketplaceInstallParameter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpMarketplaceServerDetail {
    pub provider_id: String,
    pub server_id: String,
    pub name: String,
    pub description: String,
    pub homepage: Option<String>,
    pub remote: bool,
    pub verified: bool,
    pub icon_url: Option<String>,
    pub latest_version: Option<String>,
    pub protocols: Vec<String>,
    pub owner: Option<String>,
    pub namespace: Option<String>,
    pub downloads: Option<u64>,
    pub score: Option<f64>,
    pub is_deployed: Option<bool>,
    pub default_option_id: Option<String>,
    pub install_options: Vec<McpMarketplaceInstallOption>,
    pub spec: Value,
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn mcp_scan_local() -> LocalMcpScan {
    scan_local_servers()
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn mcp_list_marketplaces() -> Result<Vec<McpMarketplaceProvider>, AppCommandError> {
    Ok(vec![
        McpMarketplaceProvider {
            id: MARKETPLACE_OFFICIAL.to_string(),
            name: "Official MCP Registry".to_string(),
            description: "registry.modelcontextprotocol.io official MCP server registry"
                .to_string(),
        },
        McpMarketplaceProvider {
            id: MARKETPLACE_SMITHERY.to_string(),
            name: "Smithery".to_string(),
            description: "smithery.ai MCP server marketplace".to_string(),
        },
    ])
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn mcp_search_marketplace(
    provider_id: String,
    query: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<McpMarketplaceItem>, AppCommandError> {
    let q = query.unwrap_or_default();
    let max = limit.unwrap_or(30).clamp(1, 100);

    match provider_id.as_str() {
        MARKETPLACE_OFFICIAL => search_official_registry(&q, max).await,
        MARKETPLACE_SMITHERY => search_smithery(&q, max).await,
        _ => Err(mcp_invalid_input(format!(
            "unsupported marketplace provider: {provider_id}"
        ))),
    }
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn mcp_get_marketplace_server_detail(
    provider_id: String,
    server_id: String,
) -> Result<McpMarketplaceServerDetail, AppCommandError> {
    match provider_id.as_str() {
        MARKETPLACE_OFFICIAL => {
            let detail = fetch_official_server_detail(&server_id).await?;
            let item = official_entry_to_item(&detail);
            let install_options = build_official_install_options(&detail.server)?;
            let default_option = select_default_install_option(&install_options);
            let spec = default_option
                .map(|item| item.spec.clone())
                .ok_or_else(|| {
                    mcp_not_found(format!(
                        "official MCP server '{}' does not expose an installable transport",
                        item.server_id
                    ))
                })?;
            Ok(McpMarketplaceServerDetail {
                provider_id: MARKETPLACE_OFFICIAL.to_string(),
                server_id: item.server_id,
                name: item.name,
                description: item.description,
                homepage: item.homepage,
                remote: item.remote,
                verified: item.verified,
                icon_url: item.icon_url,
                latest_version: item.latest_version,
                protocols: item.protocols,
                owner: item.owner,
                namespace: item.namespace,
                downloads: item.downloads,
                score: item.score,
                is_deployed: item.is_deployed,
                default_option_id: default_option.map(|item| item.id.clone()),
                install_options,
                spec,
            })
        }
        MARKETPLACE_SMITHERY => {
            let detail = fetch_smithery_server_detail(&server_id).await?;
            let summary = fetch_smithery_server_summary(&server_id).await.ok();
            let install_options = build_smithery_install_options(&detail)?;
            let default_option = select_default_install_option(&install_options);
            let spec = default_option
                .map(|item| item.spec.clone())
                .ok_or_else(|| {
                    mcp_not_found(format!(
                        "smithery server '{}' does not provide installable connection info",
                        detail.qualified_name
                    ))
                })?;
            Ok(McpMarketplaceServerDetail {
                provider_id: MARKETPLACE_SMITHERY.to_string(),
                server_id: detail.qualified_name.clone(),
                name: detail.display_name.clone(),
                description: detail
                    .description
                    .as_deref()
                    .or_else(|| {
                        summary
                            .as_ref()
                            .and_then(|item| item.description.as_deref())
                    })
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "No description".to_string()),
                homepage: detail
                    .homepage
                    .as_deref()
                    .or_else(|| summary.as_ref().and_then(|item| item.homepage.as_deref()))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                remote: detail.remote,
                verified: detail.verified
                    || summary.as_ref().map(|item| item.verified).unwrap_or(false),
                icon_url: detail
                    .icon_url
                    .as_deref()
                    .or_else(|| summary.as_ref().and_then(|item| item.icon_url.as_deref()))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                latest_version: None,
                protocols: collect_protocols_from_options(&install_options),
                owner: detail
                    .owner
                    .as_deref()
                    .or_else(|| summary.as_ref().and_then(|item| item.owner.as_deref()))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                namespace: detail
                    .namespace
                    .as_deref()
                    .or_else(|| summary.as_ref().and_then(|item| item.namespace.as_deref()))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                downloads: detail
                    .use_count
                    .or_else(|| summary.as_ref().and_then(|item| item.use_count)),
                score: detail
                    .score
                    .or_else(|| summary.as_ref().and_then(|item| item.score)),
                is_deployed: detail
                    .is_deployed
                    .or_else(|| summary.as_ref().and_then(|item| item.is_deployed)),
                default_option_id: default_option.map(|item| item.id.clone()),
                install_options,
                spec,
            })
        }
        _ => Err(mcp_invalid_input(format!(
            "unsupported marketplace provider: {provider_id}"
        ))),
    }
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn mcp_install_from_marketplace(
    provider_id: String,
    server_id: String,
    apps: Vec<McpAppType>,
    spec_override: Option<Value>,
    option_id: Option<String>,
    protocol: Option<String>,
    parameter_values: Option<Value>,
    app: tauri::AppHandle,
) -> Result<LocalMcpServer, AppCommandError> {
    mcp_install_from_marketplace_core(
        &EventEmitter::from_app(&app),
        provider_id,
        server_id,
        apps,
        spec_override,
        option_id,
        protocol,
        parameter_values,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn mcp_install_from_marketplace_core(
    emitter: &EventEmitter,
    provider_id: String,
    server_id: String,
    apps: Vec<McpAppType>,
    spec_override: Option<Value>,
    option_id: Option<String>,
    protocol: Option<String>,
    parameter_values: Option<Value>,
) -> Result<LocalMcpServer, AppCommandError> {
    let normalized_apps = normalize_apps(apps);
    if normalized_apps.is_empty() {
        return Err(mcp_invalid_input("at least one target app is required")
            .with_i18n("errors.appsRequired", BTreeMap::new()));
    }

    let selection = InstallSelection::new(option_id, protocol, parameter_values)?;

    let canonical_spec = if let Some(raw_spec) = spec_override.as_ref() {
        canonicalize_spec(raw_spec, "marketplace install override")?
    } else {
        match provider_id.as_str() {
            MARKETPLACE_OFFICIAL => {
                let detail = fetch_official_server_detail(&server_id).await?;
                resolve_official_install_spec_with_selection(&detail.server, &selection)?
            }
            MARKETPLACE_SMITHERY => {
                let detail = fetch_smithery_server_detail(&server_id).await?;
                resolve_smithery_install_spec_with_selection(&detail, &selection)?
            }
            _ => {
                return Err(mcp_invalid_input(format!(
                    "unsupported marketplace provider: {provider_id}"
                )));
            }
        }
    };

    let (hostable, excluded): (Vec<McpAppType>, Vec<McpAppType>) = normalized_apps
        .iter()
        .copied()
        .partition(|app| app_can_host_spec(*app, &canonical_spec));
    if hostable.is_empty() {
        // Every selected agent was excluded (e.g. only Codex for an SSE server);
        // fail instead of reporting success while writing nothing (and possibly
        // returning a pre-existing server with the same id). See issue #325.
        return Err(no_hostable_app_error(&normalized_apps, &canonical_spec));
    }
    // After the network round trip, and for the writes only: one writer of
    // the agents' config files at a time (see `mcp_engine::lock`).
    let written = {
        let _lock = mcp_engine::lock::acquire().await?;
        (|| {
            // A selected-but-excluded app can't host this transport; remove any stale
            // entry for this id there so it can't win scan precedence and reclassify
            // the spec.
            for app in excluded {
                tracing::warn!(
                    "[MCP] {app:?} cannot host server '{server_id}' (transport unsupported); removing any stale entry"
                );
                let _ = remove_server_for_app(app, &server_id)?;
            }
            for app in hostable {
                upsert_server_for_app(app, &server_id, &canonical_spec)?;
            }
            Ok::<(), AppCommandError>(())
        })()
    };
    // Announced even when the walk stopped part-way: the agents before the
    // failure were written.
    mcp_engine::announce_changed(emitter, &normalized_apps);
    written?;

    find_local_server(&server_id).ok_or_else(|| {
        mcp_configuration_invalid(format!(
            "installed server '{server_id}', but failed to load it from local configuration"
        ))
    })
}

/// Save `spec` for `server_id` to exactly the agents in `apps`.
///
/// `shown_spec` is the spec the editor loaded for this server before the user
/// edited it: Cursor keeps their own value for every field the save
/// left as shown (see `upsert_kiro_server_at` and `upsert_cursor_server_at`).
/// It comes from the editor because a scan taken now could already reflect a
/// change another agent made while the editor was open, and then misread
/// which fields the user touched. A client that sends none (a new server, or
/// an older build) gets the scan's spec for the id as the closest stand-in,
/// and a new server has none.
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_upsert_local_server(
    server_id: String,
    spec: Value,
    apps: Vec<McpAppType>,
    shown_spec: Option<Value>,
    app: tauri::AppHandle,
) -> Result<LocalMcpServer, AppCommandError> {
    mcp_upsert_local_server_core(&EventEmitter::from_app(&app), server_id, spec, apps, shown_spec)
        .await
}

pub async fn mcp_upsert_local_server_core(
    emitter: &EventEmitter,
    server_id: String,
    spec: Value,
    apps: Vec<McpAppType>,
    shown_spec: Option<Value>,
) -> Result<LocalMcpServer, AppCommandError> {
    let canonical_spec = canonicalize_spec(&spec, "local MCP save")?;
    let target_apps = normalize_apps(apps);
    if target_apps.is_empty() {
        return Err(mcp_invalid_input("at least one target app is required")
            .with_i18n("errors.appsRequired", BTreeMap::new()));
    }

    // Preflight-exclude apps whose config can't host this transport (e.g. Codex +
    // SSE) so a multi-agent save neither writes a misrepresented entry nor aborts
    // the whole operation on the fail-fast `?` below. See issue #325.
    let target_set = target_apps
        .iter()
        .copied()
        .filter(|app| app_can_host_spec(*app, &canonical_spec))
        .collect::<BTreeSet<_>>();
    if target_set.is_empty() {
        // Every selected agent was excluded (e.g. only Codex chosen for an SSE
        // server). Surface a clear error rather than silently write nothing and then
        // fail the reload below.
        return Err(no_hostable_app_error(&target_apps, &canonical_spec));
    }

    // One writer of the agents' config files at a time, from the scan the
    // walk is planned on to its last write (see `mcp_engine::lock`).
    let lock = mcp_engine::lock::acquire().await?;
    // Nothing below is reversible, and the walk REMOVES the server from every
    // non-target agent, so a target whose config cannot take it has to be
    // caught before the first write rather than halfway through.
    let scan = scan_local_servers();
    require_complete_scan(&scan)?;
    // Canonicalized like the saved spec, so a field left alone compares equal.
    let shown = match shown_spec {
        Some(shown) => canonicalize_spec(&shown, "local MCP save").ok(),
        None => scan
            .servers
            .iter()
            .find(|server| server.id == server_id)
            .map(|server| server.spec.clone()),
    };
    let mut walked = false;
    let written = with_upsert_preflight(&target_set, || {
        walked = true;
        for app in ALL_MCP_APPS {
            if target_set.contains(&app) {
                match (app, shown.as_ref()) {
                    (McpAppType::Cursor, Some(shown)) => {
                        upsert_cursor_server_edited(&server_id, &canonical_spec, shown)?
                    }
                    _ => upsert_server_for_app(app, &server_id, &canonical_spec)?,
                }
            } else {
                let _ = remove_server_for_app(app, &server_id)?;
            }
        }
        Ok(())
    });
    drop(lock);
    if walked {
        // Past the preflight every agent is walked, so every agent is
        // announced — whether or not the walk finished.
        mcp_engine::announce_changed(emitter, &ALL_MCP_APPS);
    }
    written?;

    find_local_server(&server_id).ok_or_else(|| {
        mcp_configuration_invalid(format!(
            "saved local MCP server '{server_id}', but failed to reload it"
        ))
    })
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_set_server_apps(
    server_id: String,
    apps: Vec<McpAppType>,
    app: tauri::AppHandle,
) -> Result<Option<LocalMcpServer>, AppCommandError> {
    mcp_set_server_apps_core(&EventEmitter::from_app(&app), server_id, apps).await
}

pub async fn mcp_set_server_apps_core(
    emitter: &EventEmitter,
    server_id: String,
    apps: Vec<McpAppType>,
) -> Result<Option<LocalMcpServer>, AppCommandError> {
    let target_apps = normalize_apps(apps);
    // One writer of the agents' config files at a time (see
    // `mcp_engine::lock`).
    let lock = mcp_engine::lock::acquire().await?;
    let scan = scan_local_servers();
    require_complete_scan(&scan)?;
    let current = scan
        .servers
        .into_iter()
        .find(|item| item.id == server_id)
        .ok_or_else(|| mcp_not_found(format!("local MCP server not found: {server_id}")))?;

    // Preflight-exclude apps whose config can't host this transport (e.g. Codex +
    // SSE); such an app is treated as "not targeted" so any stale entry is removed
    // rather than rewritten as a misrepresented one. See issue #325.
    let target_set = target_apps
        .iter()
        .copied()
        .filter(|app| app_can_host_spec(*app, &current.spec))
        .collect::<BTreeSet<_>>();
    if !target_apps.is_empty() && target_set.is_empty() {
        // Every explicitly selected agent was excluded (e.g. only Codex chosen for
        // an SSE server). Fail before mutating rather than silently delete the
        // server; an explicit empty `apps` still means "remove from all" and is
        // allowed to fall through.
        return Err(no_hostable_app_error(&target_apps, &current.spec));
    }
    let current_set = current.apps.iter().copied().collect::<BTreeSet<_>>();

    // The removals land before the additions, so a newly-targeted agent whose
    // config cannot take the server must stop the whole reassignment first —
    // otherwise it is dropped from its old agents and added to none.
    let added: BTreeSet<McpAppType> = target_set.difference(&current_set).copied().collect();
    let mut walked = false;
    let written = with_upsert_preflight(&added, || {
        walked = true;
        for app in current_set.difference(&target_set) {
            remove_server_for_app(*app, &server_id)?;
        }
        for app in &added {
            upsert_server_for_app(*app, &server_id, &current.spec)?;
        }
        Ok(())
    });
    drop(lock);
    if walked {
        let touched: Vec<McpAppType> = current_set
            .symmetric_difference(&target_set)
            .copied()
            .collect();
        mcp_engine::announce_changed(emitter, &touched);
    }
    written?;

    Ok(find_local_server(&server_id))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn mcp_remove_server(
    server_id: String,
    apps: Option<Vec<McpAppType>>,
    app: tauri::AppHandle,
) -> Result<bool, AppCommandError> {
    mcp_remove_server_core(&EventEmitter::from_app(&app), server_id, apps).await
}

pub async fn mcp_remove_server_core(
    emitter: &EventEmitter,
    server_id: String,
    apps: Option<Vec<McpAppType>>,
) -> Result<bool, AppCommandError> {
    let target_apps = match apps {
        Some(selected) => normalize_apps(selected),
        None => ALL_MCP_APPS.to_vec(),
    };

    if target_apps.is_empty() {
        return Ok(false);
    }

    // One writer of the agents' config files at a time (see
    // `mcp_engine::lock`).
    let _lock = mcp_engine::lock::acquire().await?;
    let mut removed = false;
    let mut failure = None;
    for app in &target_apps {
        match remove_server_for_app(*app, &server_id) {
            Ok(here) => removed |= here,
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    if removed {
        mcp_engine::announce_changed(emitter, &target_apps);
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(removed),
    }
}

fn normalize_apps(apps: Vec<McpAppType>) -> Vec<McpAppType> {
    let mut seen = BTreeSet::new();
    for app in apps {
        seen.insert(app);
    }
    seen.into_iter().collect()
}

/// Whether `app`'s on-disk config can faithfully host `canonical_spec`. Codex's
/// config.toml has only stdio and streamable-HTTP transports, so it cannot host an
/// SSE server — writing one would persist a url-only entry that Codex loads as HTTP
/// and Heph Work then reads back as `http`, silently reclassifying the shared canonical
/// spec. Kiro is the same case (its config knows `stdio`/`http`/`registry` and its
/// client speaks only streamable HTTP), and so is TRAE CLI, whose `traecli.toml`
/// is Codex's schema, and Command Code, whose `mcp.json` knows only `stdio` and
/// `http`. OpenCode 2 is the same again: its remote client speaks streamable
/// HTTP only, with no SSE fallback. Write paths preflight-exclude such (app,
/// spec) pairs instead of writing a misrepresented entry or aborting the whole
/// multi-agent operation. See issue #325.
fn app_can_host_spec(app: McpAppType, canonical_spec: &Value) -> bool {
    // ZCode's first integration validates stdio only. Do not offer remote
    // transports merely because the bridge advertises them.
    if app == McpAppType::ZCode {
        return canonical_spec.get("type").and_then(Value::as_str) == Some("stdio");
    }
    !(matches!(
        app,
        McpAppType::Codex
            | McpAppType::DeepSeek



            | McpAppType::OpenCode
    ) && spec_is_sse(canonical_spec))
}

fn spec_is_sse(canonical_spec: &Value) -> bool {
    canonical_spec.get("type").and_then(Value::as_str) == Some("sse")
}

/// The error for a save none of whose selected agents can host the server's
/// transport. When OpenCode was the only one picked for an SSE server, say so
/// and what to do about it; the general message names Codex, the usual case.
fn no_hostable_app_error(selected: &[McpAppType], canonical_spec: &Value) -> AppCommandError {
    if matches!(selected, [McpAppType::OpenCode]) && spec_is_sse(canonical_spec) {
        return opencode_sse_unsupported();
    }
    mcp_invalid_input(
        "none of the selected agents can host this MCP server's transport (e.g. Codex does not support SSE)",
    )
}

/// OpenCode 2 has no SSE client: `core/src/mcp/client.ts` connects remote
/// servers through `StreamableHTTPClientTransport` alone, where 1.x fell back
/// to SSE. An SSE server written into its config would be dialed over
/// streamable HTTP and fail, so Heph Work refuses to write one.
fn opencode_sse_unsupported() -> AppCommandError {
    mcp_invalid_input(
        "OpenCode 2 has no SSE client, so it cannot run SSE MCP servers. Switch the server to streamable HTTP (type \"http\") if it supports it, or leave OpenCode unselected.",
    )
    .with_i18n("errors.opencodeSseUnsupported", BTreeMap::new())
}

#[derive(Debug, Clone)]
struct InstallSelection {
    option_id: Option<String>,
    protocol: Option<String>,
    parameter_values: Map<String, Value>,
}

impl InstallSelection {
    fn new(
        option_id: Option<String>,
        protocol: Option<String>,
        parameter_values: Option<Value>,
    ) -> Result<Self, AppCommandError> {
        let parsed = if let Some(raw) = parameter_values {
            let obj = raw
                .as_object()
                .ok_or_else(|| mcp_invalid_input("parameter_values must be a JSON object"))?;
            obj.clone()
        } else {
            Map::new()
        };

        Ok(Self {
            option_id: option_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            protocol: protocol
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(normalize_protocol_value),
            parameter_values: parsed,
        })
    }
}

/// Normalize a user-supplied MCP transport type string into one of the
/// canonical values understood by `canonicalize_spec`.
///
/// Stage 1 (precise): trimmed lowercase exact match against the ACP/MCP-spec
/// canonical names (`stdio` / `http` / `sse`) plus the OpenCode-native markers
/// (`local` / `remote`). The latter two are NOT ACP types — they appear only
/// as a redirect signal so `canonicalize_spec` can hand off to
/// `canonicalize_opencode_spec` when a user pastes OpenCode-format JSON
/// (`type: "local" | "remote"`, command-as-array, `environment` instead of
/// `env`). After translation, the canonical output's type is always one of
/// `stdio` / `http` / `sse`.
///
/// Stage 2 (alias collapse, http only): strip non-ASCII-alphanumeric characters
/// and lowercase, then match `streamablehttp` -> `http`. Catches
/// `streamable-http`, `streamableHttp`, `streamable_http`, `Streamable HTTP`,
/// etc. Inputs containing non-ASCII separators (e.g. U+2010 hyphen, full-width
/// letters from CJK IME) are intentionally rejected and fall through to the
/// caller's unsupported-type error — that path echoes the raw value, so users
/// can spot the encoding issue.
///
/// Returns `None` for unknown values so callers can decide between strict
/// rejection and permissive fallback.
fn normalize_mcp_type(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "stdio" => return Some("stdio"),
        "http" => return Some("http"),
        "sse" => return Some("sse"),
        "local" => return Some("local"),
        "remote" => return Some("remote"),
        _ => {}
    }

    let collapsed: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if collapsed == "streamablehttp" {
        return Some("http");
    }

    None
}

fn normalize_protocol_value(raw: &str) -> String {
    normalize_mcp_type(raw)
        .map(str::to_string)
        .unwrap_or_else(|| raw.trim().to_string())
}

fn protocol_priority(protocol: &str) -> i32 {
    match normalize_protocol_value(protocol).as_str() {
        "stdio" => 0,
        "http" => 1,
        "sse" => 2,
        _ => 10,
    }
}

fn select_default_install_option(
    options: &[McpMarketplaceInstallOption],
) -> Option<&McpMarketplaceInstallOption> {
    options
        .iter()
        .min_by_key(|item| protocol_priority(&item.protocol))
}

fn collect_protocols_from_options(options: &[McpMarketplaceInstallOption]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    for option in options {
        seen.insert(normalize_protocol_value(&option.protocol));
    }
    seen.into_iter().collect()
}

fn home_dir_or_default() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn codex_home_dir() -> PathBuf {
    let configured = std::env::var("CODEX_HOME").ok().and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    match configured {
        Some(value) => {
            if value == "~" {
                home_dir_or_default()
            } else if let Some(remain) = value.strip_prefix("~/") {
                home_dir_or_default().join(remain)
            } else {
                PathBuf::from(value)
            }
        }
        None => home_dir_or_default().join(".codex"),
    }
}

fn claude_config_path() -> PathBuf {
    home_dir_or_default().join(".claude.json")
}

fn claude_settings_path() -> PathBuf {
    home_dir_or_default().join(".claude").join("settings.json")
}

/// The marketplace suffix Heph Work uses when toggling user-scope Claude Code
/// MCP servers via `enabledPlugins`. Empirically validated: `figma@local`
/// activates a user-scope MCP, `figma@user` does not. The suffix is treated
/// by Claude Code CLI as a free-form tag identifying the source — `local`
/// is the conventional value for user-managed entries.
const CLAUDE_LOCAL_PLUGIN_MARKETPLACE: &str = "local";

fn claude_local_plugin_key(id: &str) -> String {
    format!("{id}@{CLAUDE_LOCAL_PLUGIN_MARKETPLACE}")
}

fn codex_config_toml_path() -> PathBuf {
    codex_home_dir().join("config.toml")
}

/// OpenCode 2's global config file: the `opencode.jsonc` or `opencode.json`
/// that wins in `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else
/// `~/.config/opencode` (see `acp::opencode_config`).
fn opencode_config_path() -> PathBuf {
    crate::acp::opencode_config::config_file().unwrap_or_else(|| {
        home_dir_or_default()
            .join(".config")
            .join("opencode")
            .join(crate::acp::opencode_config::CONFIG_FILE_NAMES[0])
    })
}

/// Read a file that is absent for most users, distinguishing "nobody has
/// configured this agent" from "this agent's config exists and Heph Work could not
/// read it".
///
/// The absence test is the read itself, not `Path::exists()`: `exists()`
/// answers `false` for ANY failed stat — a permission wall on a parent
/// directory, a symlink loop — so it would report a file Heph Work simply could not
/// open as an empty config. `scan_local_servers` would then leave that agent
/// out with no warning, and `require_complete_scan` would wave through a
/// reassignment that strips the server from the agents it COULD read and then
/// fails on the write to this one.
fn read_config_to_string(path: &Path) -> Result<Option<String>, AppCommandError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => {
            // `AppCommandError::io` flattens the kind to "Permission denied" /
            // "I/O operation failed" and keeps only the OS text, neither of
            // which names the file. The scan warning built from this is the
            // user's only pointer to what to go fix, so put the path in.
            let detail = format!("{}: {err}", path.display());
            Err(AppCommandError::io(err).with_detail(detail))
        }
    }
}

fn read_json_file(path: &Path) -> Result<Value, AppCommandError> {
    let Some(raw) = read_config_to_string(path)? else {
        return Ok(json!({}));
    };
    // A 0-byte (or whitespace-only) config means "nothing configured", exactly
    // like an absent one: several of these agents touch the file into existence
    // before they ever write a server into it. serde has no such notion and
    // reports `EOF while parsing a value at line 1 column 0`, which used to be
    // raised as a hard configuration error (issue #632). The Hermes writer
    // already applies this rule to its own config; it belongs here for every
    // JSON-backed source.
    //
    // The writers share this reader, so an agent that truncates its config
    // before rewriting it can be caught mid-write and have Heph Work start from
    // `{}` — and unlike the ordinary stale read this subsystem already lives
    // with (nothing locks these files), that one loses settings even when the
    // agent's rewrite changed nothing. It is accepted deliberately: the window
    // is one non-atomic rewrite wide, while REFUSING empty files would leave a
    // user whose config is PERSISTENTLY 0 bytes — the reported case — unable to
    // assign a server to that agent at all, and Heph Work cannot tell the two
    // apart from a single read.
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str::<Value>(&raw)
        .map_err(|e| mcp_configuration_invalid(format!("invalid JSON at {}: {e}", path.display())))
}

fn write_json_file(path: &Path, value: &Value) -> Result<(), AppCommandError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(AppCommandError::io)?;
    }
    let serialized = serde_json::to_string_pretty(value).map_err(|e| {
        mcp_configuration_invalid(format!(
            "failed to serialize JSON for {}: {e}",
            path.display()
        ))
    })?;
    fs::write(path, format!("{serialized}\n")).map_err(AppCommandError::io)
}

fn read_codex_root_toml() -> Result<toml::Value, AppCommandError> {
    let path = codex_config_toml_path();
    let Some(raw) = read_config_to_string(&path)? else {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    };
    let parsed = raw.parse::<toml::Value>().map_err(|e| {
        mcp_configuration_invalid(format!("invalid TOML at {}: {e}", path.display()))
    })?;

    if !parsed.is_table() {
        return Err(mcp_configuration_invalid(format!(
            "invalid TOML root at {}: expected table",
            path.display()
        )));
    }

    Ok(parsed)
}

fn obj_as_string_map(value: Option<&Value>) -> Option<Map<String, Value>> {
    let obj = value.and_then(Value::as_object)?;

    let mut output = Map::with_capacity(obj.len());
    for (key, item) in obj {
        let Some(s) = item.as_str() else {
            continue;
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        output.insert(key.to_string(), Value::String(trimmed.to_string()));
    }

    if output.is_empty() {
        None
    } else {
        Some(output)
    }
}

fn contains_unresolved_placeholder(value: &str) -> bool {
    value.contains('{') && value.contains('}')
}

fn marketplace_http_client() -> Result<reqwest::Client, AppCommandError> {
    match &*MARKETPLACE_HTTP_CLIENT {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(mcp_network(err.clone())),
    }
}

fn should_retry_http_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn format_market_network_error(context: &str, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return format!(
            "{context}: request timed out. Please check network/proxy settings and retry: {err}"
        );
    }
    if err.is_connect() {
        return format!(
            "{context}: network connection failed. Please check network/proxy settings and retry: {err}"
        );
    }
    format!("{context}: {err}")
}

async fn send_request_with_retry<F>(
    context: &str,
    mut build: F,
) -> Result<reqwest::Response, AppCommandError>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    const MAX_ATTEMPTS: usize = 3;
    let mut last_error: Option<String> = None;

    for attempt in 1..=MAX_ATTEMPTS {
        match build().send().await {
            Ok(response) => {
                if should_retry_http_status(response.status()) && attempt < MAX_ATTEMPTS {
                    tokio::time::sleep(Duration::from_millis((attempt as u64) * 350)).await;
                    continue;
                }
                return Ok(response);
            }
            Err(err) => {
                last_error = Some(format_market_network_error(context, &err));
                if attempt < MAX_ATTEMPTS {
                    tokio::time::sleep(Duration::from_millis((attempt as u64) * 350)).await;
                }
            }
        }
    }

    Err(mcp_network(
        last_error.unwrap_or_else(|| format!("{context}: request failed")),
    ))
}

async fn parse_json_response<T: DeserializeOwned>(
    response: reqwest::Response,
    context: &str,
) -> Result<T, AppCommandError> {
    let raw = response
        .text()
        .await
        .map_err(|e| mcp_network(format!("{context}: failed to read response body: {e}")))?;
    serde_json::from_str::<T>(&raw)
        .map_err(|e| mcp_network(format!("{context}: invalid JSON response: {e}")))
}

async fn parse_json_value_response(
    response: reqwest::Response,
    context: &str,
) -> Result<Value, AppCommandError> {
    let raw = response
        .text()
        .await
        .map_err(|e| mcp_network(format!("{context}: failed to read response body: {e}")))?;
    serde_json::from_str::<Value>(&raw)
        .map_err(|e| mcp_network(format!("{context}: invalid JSON response: {e}")))
}

fn canonicalize_spec(spec: &Value, source: &str) -> Result<Value, AppCommandError> {
    let obj = spec.as_object().ok_or_else(|| {
        mcp_invalid_input(format!("{source}: MCP spec must be a JSON object"))
            .with_i18n("errors.specMustBeObject", BTreeMap::new())
    })?;

    let raw_type = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    let resolved_type: &'static str = if raw_type.is_empty() {
        if obj.get("command").is_some() {
            "stdio"
        } else if obj.get("url").is_some() {
            "http"
        } else {
            return Err(mcp_invalid_input(format!(
                "{source}: MCP spec missing 'type'; provide one of stdio, http (aliases: streamable-http, streamableHttp), sse"
            ))
            .with_i18n("errors.missingType", BTreeMap::new()));
        }
    } else {
        match normalize_mcp_type(&raw_type) {
            Some(value) => value,
            None => {
                return Err(mcp_invalid_input(format!(
                    "{source}: unsupported MCP server type '{raw_type}'; supported: stdio, http (aliases: streamable-http, streamableHttp), sse"
                ))
                .with_i18n(
                    "errors.unsupportedType",
                    mcp_i18n_params([("type", raw_type.as_str())]),
                ));
            }
        }
    };

    let mut normalized = Map::new();

    match resolved_type {
        "stdio" => {
            let command = obj
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    mcp_invalid_input(format!(
                        "{source}: stdio MCP spec requires a non-empty command"
                    ))
                    .with_i18n("errors.stdioCommandRequired", BTreeMap::new())
                })?;

            normalized.insert("type".to_string(), Value::String("stdio".to_string()));
            normalized.insert("command".to_string(), Value::String(command.to_string()));

            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                let values = args
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| Value::String(value.to_string()))
                    .collect::<Vec<_>>();
                if !values.is_empty() {
                    normalized.insert("args".to_string(), Value::Array(values));
                }
            }

            if let Some(env) = obj_as_string_map(obj.get("env")) {
                normalized.insert("env".to_string(), Value::Object(env));
            }

            if let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                normalized.insert("cwd".to_string(), Value::String(cwd.to_string()));
            }
        }
        "http" | "sse" => {
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    mcp_invalid_input(format!(
                        "{source}: remote MCP spec requires a non-empty url"
                    ))
                    .with_i18n("errors.remoteUrlRequired", BTreeMap::new())
                })?;

            normalized.insert("type".to_string(), Value::String(resolved_type.to_string()));
            normalized.insert("url".to_string(), Value::String(url.to_string()));

            if let Some(headers) = obj_as_string_map(obj.get("headers")) {
                normalized.insert("headers".to_string(), Value::Object(headers));
            }
        }
        "local" | "remote" => {
            return canonicalize_opencode_spec(spec, source);
        }
        _ => unreachable!("normalize_mcp_type returns one of stdio/http/sse/local/remote"),
    }

    for (key, value) in obj {
        if normalized.contains_key(key) {
            continue;
        }
        if key == "type"
            || key == "command"
            || key == "args"
            || key == "env"
            || key == "cwd"
            || key == "url"
            || key == "headers"
        {
            continue;
        }
        if !value.is_null() {
            normalized.insert(key.clone(), value.clone());
        }
    }

    Ok(Value::Object(normalized))
}

fn canonicalize_opencode_spec(spec: &Value, source: &str) -> Result<Value, AppCommandError> {
    let obj = spec.as_object().ok_or_else(|| {
        mcp_invalid_input(format!("{source}: OpenCode MCP spec must be a JSON object"))
    })?;

    let typ = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("local");

    match typ {
        "local" => {
            let mut converted = Map::new();
            converted.insert("type".to_string(), Value::String("stdio".to_string()));

            if let Some(command) = obj.get("command") {
                if let Some(arr) = command.as_array() {
                    let first = arr
                        .first()
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                        .ok_or_else(|| {
                            mcp_invalid_input(format!(
                                "{source}: local MCP command array must include executable"
                            ))
                        })?;
                    converted.insert("command".to_string(), Value::String(first.to_string()));

                    if arr.len() > 1 {
                        let args = arr[1..]
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|item| !item.is_empty())
                            .map(|item| Value::String(item.to_string()))
                            .collect::<Vec<_>>();
                        if !args.is_empty() {
                            converted.insert("args".to_string(), Value::Array(args));
                        }
                    }
                } else if let Some(raw) = command.as_str() {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(mcp_invalid_input(format!(
                            "{source}: local MCP command must be non-empty"
                        )));
                    }
                    converted.insert("command".to_string(), Value::String(trimmed.to_string()));
                }
            }

            if let Some(env) = obj_as_string_map(obj.get("environment")) {
                converted.insert("env".to_string(), Value::Object(env));
            }

            if let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                converted.insert("cwd".to_string(), Value::String(cwd.to_string()));
            }

            canonicalize_spec(&Value::Object(converted), source)
        }
        "remote" => {
            let mut converted = Map::new();
            let remote_type = obj
                .get("transport")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| *value == "sse")
                .map(|_| "sse")
                .unwrap_or("http");
            converted.insert("type".to_string(), Value::String(remote_type.to_string()));

            if let Some(url) = obj
                .get("url")
                .or_else(|| obj.get("deploymentUrl"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                converted.insert("url".to_string(), Value::String(url.to_string()));
            }

            if let Some(headers) = obj_as_string_map(obj.get("headers")) {
                converted.insert("headers".to_string(), Value::Object(headers));
            }

            canonicalize_spec(&Value::Object(converted), source)
        }
        _ => canonicalize_spec(spec, source),
    }
}

/// The keys of an OpenCode 2 `mcp.servers.<id>` entry for `spec` that Heph Work
/// writes: `type`, `command` (the executable and its arguments, one array),
/// `environment` and `cwd` for a local server, `url` and `headers` for a
/// remote one (`packages/schema/src/mcp.ts`). Never `enabled` — 2.x's flag is
/// `disabled`, and a server Heph Work writes is one it wants on — and never SSE,
/// which OpenCode 2 cannot run.
fn canonical_to_opencode_spec(spec: &Value) -> Result<Map<String, Value>, AppCommandError> {
    let canonical = canonicalize_spec(spec, "OpenCode conversion")?;
    let obj = canonical.as_object().ok_or_else(|| {
        mcp_invalid_input("OpenCode conversion: canonical spec must be an object")
    })?;

    let typ = obj.get("type").and_then(Value::as_str).unwrap_or("stdio");

    let mut out = Map::new();

    match typ {
        "stdio" => {
            let cmd = obj.get("command").and_then(Value::as_str).ok_or_else(|| {
                mcp_invalid_input("OpenCode conversion: stdio MCP spec missing command")
            })?;
            out.insert("type".to_string(), Value::String("local".to_string()));

            let mut command = vec![Value::String(cmd.to_string())];
            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                for arg in args {
                    if let Some(raw) = arg.as_str() {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() {
                            command.push(Value::String(trimmed.to_string()));
                        }
                    }
                }
            }
            out.insert("command".to_string(), Value::Array(command));

            if let Some(env) = obj_as_string_map(obj.get("env")) {
                out.insert("environment".to_string(), Value::Object(env));
            }

            if let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                out.insert("cwd".to_string(), Value::String(cwd.to_string()));
            }
        }
        "http" => {
            let url = obj.get("url").and_then(Value::as_str).ok_or_else(|| {
                mcp_invalid_input("OpenCode conversion: remote MCP spec missing url")
            })?;
            out.insert("type".to_string(), Value::String("remote".to_string()));
            out.insert("url".to_string(), Value::String(url.to_string()));
            if let Some(headers) = obj_as_string_map(obj.get("headers")) {
                out.insert("headers".to_string(), Value::Object(headers));
            }
        }
        "sse" => return Err(opencode_sse_unsupported()),
        _ => {
            return Err(mcp_invalid_input(format!(
                "OpenCode conversion: unsupported MCP type '{typ}'"
            )));
        }
    }

    Ok(out)
}

fn json_to_toml_value(value: &Value) -> Option<toml::Value> {
    match value {
        Value::Null => None,
        Value::Bool(v) => Some(toml::Value::Boolean(*v)),
        Value::Number(v) => {
            if let Some(i) = v.as_i64() {
                Some(toml::Value::Integer(i))
            } else {
                v.as_f64().map(toml::Value::Float)
            }
        }
        Value::String(v) => Some(toml::Value::String(v.clone())),
        Value::Array(values) => {
            let mut converted = Vec::with_capacity(values.len());
            for item in values {
                let next = json_to_toml_value(item)?;
                converted.push(next);
            }
            Some(toml::Value::Array(converted))
        }
        Value::Object(map) => {
            let mut table = toml::map::Map::new();
            for (key, val) in map {
                let Some(next) = json_to_toml_value(val) else {
                    continue;
                };
                table.insert(key.clone(), next);
            }
            Some(toml::Value::Table(table))
        }
    }
}

fn toml_to_json_value(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(v) => Value::String(v.clone()),
        toml::Value::Integer(v) => Value::Number((*v).into()),
        toml::Value::Float(v) => serde_json::Number::from_f64(*v)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        toml::Value::Boolean(v) => Value::Bool(*v),
        toml::Value::Datetime(v) => Value::String(v.to_string()),
        toml::Value::Array(values) => Value::Array(values.iter().map(toml_to_json_value).collect()),
        toml::Value::Table(table) => {
            let mut out = Map::new();
            for (key, item) in table {
                out.insert(key.to_string(), toml_to_json_value(item));
            }
            Value::Object(out)
        }
    }
}

fn codex_entry_to_canonical(id: &str, value: &toml::Value) -> Result<Value, AppCommandError> {
    let table = value
        .as_table()
        .ok_or_else(|| mcp_invalid_input(format!("Codex MCP entry '{id}' must be a table")))?;

    // Codex's native `[mcp_servers.*]` tables carry no `type` key — the transport
    // is implied by the keys present (`command` = stdio, `url` = streamable HTTP).
    // Honor an explicit `type` when present (older Heph Work output or hand-written
    // configs), but when it is absent infer the transport from the keys rather
    // than blindly assuming stdio, which would drop every url-only HTTP server
    // (including the ones Heph Work now writes). See issue #325.
    let raw_type = table
        .get("type")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let has_key = |key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
    };
    // Codex hard-errors on an entry that carries BOTH `command` and `url` (mixed
    // transports). Reject it here rather than silently classifying it as stdio and
    // dropping `url` — which would both misrepresent the entry and let a later save
    // erase the conflicting field. Presence (not just non-empty) mirrors Codex's
    // own `throw_if_set` check. See issue #325.
    if table.contains_key("command") && table.contains_key("url") {
        return Err(mcp_invalid_input(format!(
            "Codex MCP entry '{id}' sets both 'command' and 'url'; Codex accepts exactly one transport"
        )));
    }
    let canonical_type = match raw_type.as_deref() {
        Some(raw) => normalize_mcp_type(raw).ok_or_else(|| {
            mcp_invalid_input(format!(
                "Codex MCP entry '{id}' has unsupported type '{raw}'"
            ))
            .with_i18n(
                "errors.codexEntryUnsupportedType",
                mcp_i18n_params([("id", id), ("type", raw)]),
            )
        })?,
        // No `command` and no `url` falls back to stdio so the downstream
        // canonicalize surfaces a clear "missing command" error.
        None if has_key("url") && !has_key("command") => "http",
        None => "stdio",
    };

    let mut spec = Map::new();
    spec.insert(
        "type".to_string(),
        Value::String(canonical_type.to_string()),
    );

    match canonical_type {
        "stdio" => {
            if let Some(command) = table
                .get("command")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                spec.insert("command".to_string(), Value::String(command.to_string()));
            }

            if let Some(args) = table.get("args").and_then(toml::Value::as_array) {
                let values = args
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| Value::String(value.to_string()))
                    .collect::<Vec<_>>();
                if !values.is_empty() {
                    spec.insert("args".to_string(), Value::Array(values));
                }
            }

            if let Some(env) = table.get("env").and_then(toml::Value::as_table) {
                let mut env_map = Map::new();
                for (key, value) in env {
                    let Some(text) = value.as_str() else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env_map.insert(key.to_string(), Value::String(trimmed.to_string()));
                }
                if !env_map.is_empty() {
                    spec.insert("env".to_string(), Value::Object(env_map));
                }
            }

            if let Some(cwd) = table
                .get("cwd")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                spec.insert("cwd".to_string(), Value::String(cwd.to_string()));
            }
        }
        "http" | "sse" => {
            if let Some(url) = table
                .get("url")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                spec.insert("url".to_string(), Value::String(url.to_string()));
            }

            let headers_table = table
                .get("http_headers")
                .and_then(toml::Value::as_table)
                .or_else(|| table.get("headers").and_then(toml::Value::as_table));

            if let Some(headers) = headers_table {
                let mut mapped = Map::new();
                for (key, value) in headers {
                    let Some(text) = value.as_str() else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    mapped.insert(key.to_string(), Value::String(trimmed.to_string()));
                }
                if !mapped.is_empty() {
                    spec.insert("headers".to_string(), Value::Object(mapped));
                }
            }
        }
        _ => {
            // Reachable only when an explicit `type` normalized to an OpenCode-only
            // alias (`local`/`remote`), which Codex TOML does not accept.
            let raw = raw_type.as_deref().unwrap_or(canonical_type);
            return Err(mcp_invalid_input(format!(
                "Codex MCP entry '{id}' has unsupported type '{raw}'"
            ))
            .with_i18n(
                "errors.codexEntryUnsupportedType",
                mcp_i18n_params([("id", id), ("type", raw)]),
            ));
        }
    }

    for (key, value) in table {
        if key == "type"
            || key == "command"
            || key == "args"
            || key == "env"
            || key == "cwd"
            || key == "url"
            || key == "headers"
            || key == "http_headers"
        {
            continue;
        }
        spec.insert(key.to_string(), toml_to_json_value(value));
    }

    canonicalize_spec(&Value::Object(spec), "Codex config")
}

fn canonical_to_codex_entry(spec: &Value) -> Result<toml::Value, AppCommandError> {
    let canonical = canonicalize_spec(spec, "Codex conversion")?;
    let obj = canonical
        .as_object()
        .ok_or_else(|| mcp_invalid_input("Codex conversion: canonical spec must be an object"))?;

    let typ = obj.get("type").and_then(Value::as_str).unwrap_or("stdio");

    // Codex's config.toml has NO `type` field under `[mcp_servers.*]`: it infers
    // the transport from the keys present — `command` = stdio, `url` = streamable
    // HTTP. An emitted `type` is silently ignored on Codex's default read path but
    // is schema-invalid (Codex's generated JSON-Schema rejects it) and FATAL under
    // `codex --strict-config`, so the `type` discriminator is used only to branch
    // here and is never written out. Same hazard for any other foreign key (see the
    // allowlist below). See issue #325.
    let mut table = toml::map::Map::new();

    match typ {
        "stdio" => {
            let command = obj.get("command").and_then(Value::as_str).ok_or_else(|| {
                mcp_invalid_input("Codex conversion: stdio MCP spec missing command")
            })?;
            table.insert(
                "command".to_string(),
                toml::Value::String(command.to_string()),
            );

            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                let values = args
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| toml::Value::String(value.to_string()))
                    .collect::<Vec<_>>();
                if !values.is_empty() {
                    table.insert("args".to_string(), toml::Value::Array(values));
                }
            }

            if let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                table.insert("cwd".to_string(), toml::Value::String(cwd.to_string()));
            }

            if let Some(env) = obj.get("env").and_then(Value::as_object) {
                let mut env_table = toml::map::Map::new();
                for (key, value) in env {
                    let Some(text) = value.as_str() else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env_table.insert(key.to_string(), toml::Value::String(trimmed.to_string()));
                }
                if !env_table.is_empty() {
                    table.insert("env".to_string(), toml::Value::Table(env_table));
                }
            }
        }
        "http" => {
            // env intentionally not written for http: per ACP/MCP spec, env is
            // stdio-only; remote transports use headers. canonicalize_spec strips
            // env upstream too.
            let url = obj.get("url").and_then(Value::as_str).ok_or_else(|| {
                mcp_invalid_input("Codex conversion: remote MCP spec missing url")
            })?;
            table.insert("url".to_string(), toml::Value::String(url.to_string()));

            if let Some(headers) = obj.get("headers").and_then(Value::as_object) {
                let mut headers_table = toml::map::Map::new();
                for (key, value) in headers {
                    let Some(text) = value.as_str() else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    headers_table.insert(key.to_string(), toml::Value::String(trimmed.to_string()));
                }
                if !headers_table.is_empty() {
                    table.insert(
                        "http_headers".to_string(),
                        toml::Value::Table(headers_table),
                    );
                }
            }
        }
        "sse" => {
            // Codex's config.toml has only stdio and streamable-HTTP transports — it
            // cannot represent SSE. Reject rather than degrade to a bare `url`, which
            // Codex would load as HTTP and Heph Work would then read back as `http`,
            // silently reclassifying the shared canonical spec (and defeating the ACP
            // wire-path SSE capability gate). Batch callers preflight-exclude Codex
            // from an SSE server's targets (see `app_can_host_spec`); this is the
            // backstop for any direct caller. See issue #325.
            return Err(mcp_invalid_input(
                "Codex conversion: SSE MCP servers are not supported by Codex; use streamable HTTP",
            ));
        }
        _ => {
            return Err(mcp_invalid_input(format!(
                "Codex conversion: unsupported MCP type '{typ}'"
            )));
        }
    }

    // Pass through only Codex `RawMcpServerConfig` fields that are transport-agnostic
    // AND validated to have Codex's exact value type here. A field-name allowlist
    // alone is not enough: canonicalization preserves arbitrary values, so a
    // same-named foreign field of the wrong shape (e.g. `"enabled": "false"`, or a
    // number where Codex wants a bool) would be written to Codex TOML and fail strict
    // deserialization — the same class of bug as the `type` field. Transport-specific
    // or complex/uncertain fields (env_vars, auth, oauth, tools, bearer_token_env_var,
    // startup_timeout_*, name, …) are emitted by the transport arms where they belong
    // or intentionally NOT round-tripped — a rare, non-fatal loss versus a
    // `--strict-config` failure. See issue #325.
    for (key, value) in obj {
        let allowed = match key.as_str() {
            "enabled" | "required" => value.is_boolean(),
            _ => false,
        };
        if !allowed {
            continue;
        }
        if let Some(converted) = json_to_toml_value(value) {
            table.insert(key.to_string(), converted);
        }
    }

    Ok(toml::Value::Table(table))
}

fn read_claude_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    let path = claude_config_path();
    let root = read_json_file(&path)?;
    let mut out = BTreeMap::new();

    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(out);
    };

    for (id, spec) in servers {
        match canonicalize_spec(spec, "Claude config") {
            Ok(normalized) => {
                out.insert(id.to_string(), normalized);
            }
            Err(err) => {
                tracing::warn!("[MCP] skip invalid Claude MCP entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

fn upsert_claude_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    let path = claude_config_path();
    let mut root = read_json_file(&path)?;
    if !root.is_object() {
        root = json!({});
    }

    let canonical = canonicalize_spec(spec, "Claude write")?;

    let obj = root.as_object_mut().ok_or_else(|| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    if !obj.get("mcpServers").map(Value::is_object).unwrap_or(false) {
        obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }

    let map = obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            mcp_configuration_invalid(format!("invalid mcpServers in {}", path.display()))
        })?;
    map.insert(id.to_string(), canonical);

    write_json_file(&path, &root)?;
    enable_claude_local_plugin(id)
}

fn remove_claude_server(id: &str) -> Result<bool, AppCommandError> {
    let path = claude_config_path();
    if !path.exists() {
        // Even if `~/.claude.json` is missing, `enabledPlugins` could still
        // have a stale entry from a prior session — clean it up regardless
        // so the user doesn't end up with dangling activation markers.
        disable_claude_local_plugin(id)?;
        return Ok(false);
    }

    let mut root = read_json_file(&path)?;
    let Some(obj) = root.as_object_mut() else {
        disable_claude_local_plugin(id)?;
        return Ok(false);
    };
    let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        disable_claude_local_plugin(id)?;
        return Ok(false);
    };

    let removed = servers.remove(id).is_some();
    if removed {
        write_json_file(&path, &root)?;
    }
    disable_claude_local_plugin(id)?;
    Ok(removed)
}

/// Add `<id>@local: true` to `~/.claude/settings.json.enabledPlugins`. The
/// Claude Code CLI uses this map as a gate for activating user-scope MCP
/// servers from `~/.claude.json.mcpServers` (a server can be defined but
/// will not load until it appears in this list). Existing fields in the
/// settings file (env, model, other plugin entries) are preserved.
fn enable_claude_local_plugin(id: &str) -> Result<(), AppCommandError> {
    let path = claude_settings_path();
    let mut root = read_json_file(&path)?;
    if !root.is_object() {
        root = json!({});
    }
    let obj = root.as_object_mut().ok_or_else(|| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    if !obj
        .get("enabledPlugins")
        .map(Value::is_object)
        .unwrap_or(false)
    {
        obj.insert("enabledPlugins".to_string(), Value::Object(Map::new()));
    }
    let plugins = obj
        .get_mut("enabledPlugins")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            mcp_configuration_invalid(format!("invalid enabledPlugins in {}", path.display()))
        })?;
    let key = claude_local_plugin_key(id);
    let already_true = matches!(plugins.get(&key), Some(Value::Bool(true)));
    if already_true {
        // Avoid an unnecessary disk write that would needlessly trip the
        // settings-file watcher in claude-agent-acp's SettingsManager.
        return Ok(());
    }
    plugins.insert(key, Value::Bool(true));
    write_json_file(&path, &root)
}

/// Remove `<id>@local` from `~/.claude/settings.json.enabledPlugins` if
/// present. Other entries (including any `<id>@<other-marketplace>` that
/// the user manages manually) are intentionally left untouched.
fn disable_claude_local_plugin(id: &str) -> Result<(), AppCommandError> {
    let path = claude_settings_path();
    if !path.exists() {
        return Ok(());
    }
    let mut root = read_json_file(&path)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(());
    };
    let Some(plugins) = obj.get_mut("enabledPlugins").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let key = claude_local_plugin_key(id);
    if plugins.remove(&key).is_some() {
        write_json_file(&path, &root)?;
    }
    Ok(())
}

fn read_codex_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_codex_root_toml()?;
    let Some(table) = root.as_table() else {
        return Ok(BTreeMap::new());
    };

    let mut out = BTreeMap::new();

    if let Some(current) = table.get("mcp_servers").and_then(toml::Value::as_table) {
        for (id, spec) in current {
            match codex_entry_to_canonical(id, spec) {
                Ok(normalized) => {
                    out.insert(id.to_string(), normalized);
                }
                Err(err) => {
                    tracing::warn!("[MCP] skip invalid Codex mcp_servers entry id={id}: {err}");
                }
            }
        }
    }

    if let Some(legacy_mcp) = table.get("mcp").and_then(toml::Value::as_table) {
        if let Some(legacy_servers) = legacy_mcp.get("servers").and_then(toml::Value::as_table) {
            for (id, spec) in legacy_servers {
                if out.contains_key(id) {
                    continue;
                }
                match codex_entry_to_canonical(id, spec) {
                    Ok(normalized) => {
                        out.insert(id.to_string(), normalized);
                    }
                    Err(err) => {
                        tracing::warn!("[MCP] skip invalid Codex mcp.servers entry id={id}: {err}");
                    }
                }
            }
        }
    }

    Ok(out)
}

/// Write `id` into Codex's `[mcp_servers]`, the way this retired command
/// means it — the whole entry is the spec's — but through the one writer of
/// Codex's files (`acp::codex_catalog_commit`, under its lock), which keeps
/// the rest of config.toml as it is.
fn upsert_codex_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    let entry = canonical_to_codex_entry(spec)?;
    mcp_engine::legacy_codex_replace_entry(&codex_home_dir(), id, Some(&entry)).map(|_| ())
}

fn remove_codex_server(id: &str) -> Result<bool, AppCommandError> {
    mcp_engine::legacy_codex_replace_entry(&codex_home_dir(), id, None)
}

// ---------------------------------------------------------------------------
// OpenCode  (<config dir>/opencode.json(c)  →  `mcp.servers.<id>`)
// ---------------------------------------------------------------------------
//
// OpenCode 2 keeps MCP servers in `mcp.servers.<id>` and still loads 1.x's
// direct `mcp.<id>` entries — every key of `mcp` but `servers` and `timeout`
// names one — with a native entry winning over a 1.x entry of the same id
// (`core/src/config/normalize.ts`). Its switch is `disabled: true`, the inverse
// of 1.x's `enabled`; a 1.x entry that is only `{ "enabled": … }`, once the way
// to turn a server off from another file, is dropped with a warning and so
// configures nothing. `mcpServers` is no OpenCode key at all.
//
// Heph Work reads both shapes and writes only the native one, through the CST
// (`acp::opencode_config::edit_object`) so the rest of the file — comments
// included — is kept. It manages the servers OpenCode would run: a switched-off
// entry is not an assignment, and nothing but saving it ON touches it.

/// The keys of `mcp` that are never server ids.
pub(crate) const OPENCODE_MCP_RESERVED: [&str; 2] = ["servers", "timeout"];

/// A 1.x direct server entry: an object whose `type` is `local` or `remote`.
pub(crate) fn is_opencode_direct_entry(value: &Value) -> bool {
    matches!(
        value.get("type").and_then(Value::as_str),
        Some("local" | "remote")
    )
}

/// `mcp.servers` when it is the native server map rather than a 1.x server
/// that happens to be named `servers` (which OpenCode reads as such).
fn opencode_native_servers(mcp: &Map<String, Value>) -> Option<&Map<String, Value>> {
    mcp.get("servers")
        .filter(|value| !is_opencode_direct_entry(value))
        .and_then(Value::as_object)
}

fn is_switched_off(entry: &Value, flag: &str, off: bool) -> bool {
    entry.get(flag) == Some(&Value::Bool(off))
}

fn invalid_opencode_config(path: &Path, err: &str) -> AppCommandError {
    mcp_configuration_invalid(format!(
        "invalid OpenCode config at {}: {err}",
        path.display()
    ))
}

/// A server entry in the shape OpenCode 2 accepts, as a canonical spec: `type`
/// `local` with `command` as an array of strings, or `remote` with a `url`.
fn opencode_entry_spec(entry: &Value, source: &str) -> Result<Value, AppCommandError> {
    let obj = entry
        .as_object()
        .ok_or_else(|| mcp_invalid_input(format!("{source}: must be a JSON object")))?;
    match obj.get("type").and_then(Value::as_str) {
        Some("local") => {
            let command_ok = obj
                .get("command")
                .and_then(Value::as_array)
                .is_some_and(|parts| !parts.is_empty() && parts.iter().all(Value::is_string));
            if !command_ok {
                return Err(mcp_invalid_input(format!(
                    "{source}: a local server needs `command` as an array of strings"
                )));
            }
        }
        Some("remote") => {
            if obj.get("url").and_then(Value::as_str).is_none() {
                return Err(mcp_invalid_input(format!(
                    "{source}: a remote server needs a `url`"
                )));
            }
        }
        _ => {
            return Err(mcp_invalid_input(format!(
                "{source}: `type` must be \"local\" or \"remote\""
            )));
        }
    }
    canonicalize_opencode_spec(entry, source)
}

fn read_opencode_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_opencode_servers_at(&opencode_config_path())
}

/// The servers OpenCode would run from the config at `path`.
fn read_opencode_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let mut out = BTreeMap::new();
    let Some(text) = read_config_to_string(path)? else {
        return Ok(out);
    };
    let root = crate::acp::opencode_config::parse_object(&text)
        .map_err(|e| invalid_opencode_config(path, &e))?;
    let Some(mcp) = root.get("mcp").and_then(Value::as_object) else {
        return Ok(out);
    };

    // Ids a valid native entry holds, on or off: those 1.x entries lose.
    let mut native_ids = BTreeSet::new();
    if let Some(servers) = opencode_native_servers(mcp) {
        for (id, entry) in servers {
            match opencode_entry_spec(entry, &format!("OpenCode mcp.servers.{id}")) {
                Ok(spec) => {
                    native_ids.insert(id.as_str());
                    if !is_switched_off(entry, "disabled", true) {
                        out.insert(id.clone(), spec);
                    }
                }
                Err(err) => {
                    tracing::warn!("[MCP] skip invalid OpenCode mcp.servers entry id={id}: {err}");
                }
            }
        }
    }

    for (id, entry) in mcp {
        if OPENCODE_MCP_RESERVED.contains(&id.as_str())
            || native_ids.contains(id.as_str())
            || !is_opencode_direct_entry(entry)
            || is_switched_off(entry, "enabled", false)
        {
            continue;
        }
        match opencode_entry_spec(entry, &format!("OpenCode mcp.{id}")) {
            Ok(spec) => {
                out.insert(id.clone(), spec);
            }
            Err(err) => {
                tracing::warn!("[MCP] skip invalid OpenCode mcp entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

fn upsert_opencode_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_opencode_server_at(&opencode_config_path(), id, spec)
}

/// The config at `path`, parsed, when Heph Work can add an `mcp.servers` entry to
/// it: `mcp`, if present, is an object, and so is `mcp.servers` — OpenCode's
/// server map, not a 1.x server that happens to be named `servers`. Shared by
/// the writer and [`preflight_opencode_upsert_at`], so the two can never
/// disagree about what is editable.
fn editable_opencode_config(
    path: &Path,
    text: &str,
) -> Result<Map<String, Value>, AppCommandError> {
    let root = crate::acp::opencode_config::parse_object(text)
        .map_err(|e| invalid_opencode_config(path, &e))?;
    let mcp = match root.get("mcp") {
        None => None,
        Some(Value::Object(mcp)) => Some(mcp),
        Some(_) => {
            return Err(mcp_configuration_invalid(format!(
                "`mcp` in {} is not an object; fix it by hand first",
                path.display()
            )))
        }
    };
    if let Some(servers) = mcp.and_then(|mcp| mcp.get("servers")) {
        if !servers.is_object() || is_opencode_direct_entry(servers) {
            return Err(mcp_configuration_invalid(format!(
                "`mcp.servers` in {} is not OpenCode's server map; fix it by hand first",
                path.display()
            )));
        }
    }
    Ok(root)
}

/// [`preflight_antigravity_upsert`]'s OpenCode twin: the scan accepts a config
/// whose `mcp` or `mcp.servers` the writer then refuses (`{"mcp": {"servers":
/// null}}` reads as no servers), so without this, moving a server to OpenCode
/// could strip it from its other agents and then fail to add it here.
fn preflight_opencode_upsert(targets: &BTreeSet<McpAppType>) -> Result<(), AppCommandError> {
    if !targets.contains(&McpAppType::OpenCode) {
        return Ok(());
    }
    preflight_opencode_upsert_at(&opencode_config_path())
}

fn preflight_opencode_upsert_at(path: &Path) -> Result<(), AppCommandError> {
    match read_config_to_string(path)? {
        Some(text) => editable_opencode_config(path, &text).map(|_| ()),
        None => Ok(()),
    }
}

/// The transport-specific keys of a native entry, which go when the server
/// switches transport.
const OPENCODE_LOCAL_KEYS: [&str; 3] = ["command", "environment", "cwd"];
const OPENCODE_REMOTE_KEYS: [&str; 3] = ["url", "headers", "oauth"];

/// Write `id` as an `mcp.servers` entry that OpenCode runs.
///
/// Heph Work decides `type`, `command`/`environment` or `url`/`headers`, and `cwd`
/// when the spec names one; every other key of an existing entry — `codemode`,
/// `timeout`, `oauth`, `protocol`, a `cwd` the spec does not name — stays as
/// the user set it. Saving means "on", so `disabled` goes, and with it the 1.x
/// `enabled` and the `transport` older Heph Work releases wrote (neither is an
/// OpenCode 2 key). A 1.x `mcp.<id>` entry of the same id is removed in the
/// same edit; when the server is new to `mcp.servers`, the settings it carried
/// move over in OpenCode 2's shape.
fn upsert_opencode_server_at(path: &Path, id: &str, spec: &Value) -> Result<(), AppCommandError> {
    use crate::acp::opencode_config;

    let managed = canonical_to_opencode_spec(spec)?;
    let text = read_config_to_string(path)?.unwrap_or_default();
    let root = editable_opencode_config(path, &text)?;
    let mcp = root.get("mcp").and_then(Value::as_object);
    let has_native_object = mcp
        .and_then(opencode_native_servers)
        .and_then(|servers| servers.get(id))
        .is_some_and(Value::is_object);
    let legacy = mcp
        .filter(|_| !OPENCODE_MCP_RESERVED.contains(&id))
        .and_then(|mcp| mcp.get(id));

    let mut fresh = managed.clone();
    if !has_native_object {
        if let Some(legacy) = legacy {
            for (key, value) in opencode_legacy_extras(legacy, &managed) {
                fresh.entry(key).or_insert(value);
            }
        }
    }

    let mut applied = false;
    let updated = opencode_config::edit_object(&text, |root| {
        let Some(mcp) = root.object_value_or_create("mcp") else {
            return;
        };
        if legacy.is_some() {
            opencode_config::remove_property(&mcp, id);
        }
        let Some(servers) = mcp.object_value_or_create("servers") else {
            return;
        };
        match servers.object_value(id) {
            Some(entry) => apply_opencode_managed_keys(&entry, &managed),
            None => opencode_config::set_property(&servers, id, &Value::Object(fresh)),
        }
        applied = true;
    })
    .map_err(|e| invalid_opencode_config(path, &e))?;
    if !applied {
        return Err(mcp_configuration_invalid(format!(
            "could not edit `mcp.servers` in {}",
            path.display()
        )));
    }
    opencode_config::write_atomic(path, &updated).map_err(mcp_configuration_invalid)
}

/// Set Heph Work's keys on an existing native entry in place, keeping the rest
/// (and the comments around it).
fn apply_opencode_managed_keys(entry: &jsonc_parser::cst::CstObject, managed: &Map<String, Value>) {
    use crate::acp::opencode_config::{remove_property, set_property};

    let local = managed.get("type").and_then(Value::as_str) == Some("local");
    let (decided, other_transport): (&[&str], &[&str]) = if local {
        (&["type", "command", "environment"], &OPENCODE_REMOTE_KEYS)
    } else {
        (&["type", "url", "headers"], &OPENCODE_LOCAL_KEYS)
    };
    for key in other_transport
        .iter()
        .chain(&["disabled", "enabled", "transport"])
    {
        remove_property(entry, key);
    }
    for key in decided {
        match managed.get(*key) {
            Some(value) => set_property(entry, key, value),
            None => {
                remove_property(entry, key);
            }
        }
    }
    if let Some(cwd) = managed.get("cwd") {
        set_property(entry, "cwd", cwd);
    }
}

/// What a 1.x direct entry set beyond Heph Work's keys, in OpenCode 2's shape —
/// the conversion OpenCode applies when it loads one (`migrateMcp` in
/// `core/src/v1/config/migrate.ts`): a bare-number `timeout` bounds every
/// phase, and OAuth's camelCase fields become snake_case.
pub(crate) fn opencode_legacy_extras(
    legacy: &Value,
    managed: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = legacy
        .as_object()
        .filter(|_| is_opencode_direct_entry(legacy))
    else {
        return out;
    };
    let local = managed.get("type").and_then(Value::as_str) == Some("local");
    if let Some(codemode @ Value::Bool(_)) = obj.get("codemode") {
        out.insert("codemode".to_string(), codemode.clone());
    }
    match obj.get("timeout") {
        Some(Value::Number(ms)) if ms.as_u64().is_some_and(|ms| ms > 0) => {
            out.insert(
                "timeout".to_string(),
                json!({ "startup": ms, "catalog": ms, "execution": ms }),
            );
        }
        Some(timeout @ Value::Object(_)) => {
            out.insert("timeout".to_string(), timeout.clone());
        }
        _ => {}
    }
    if local {
        if let Some(cwd @ Value::String(_)) = obj.get("cwd") {
            out.insert("cwd".to_string(), cwd.clone());
        }
    } else {
        match obj.get("oauth") {
            Some(Value::Bool(false)) => {
                out.insert("oauth".to_string(), Value::Bool(false));
            }
            Some(Value::Object(oauth)) => {
                let renamed = oauth
                    .iter()
                    .map(|(key, value)| {
                        let key = match key.as_str() {
                            "clientId" => "client_id",
                            "clientSecret" => "client_secret",
                            "callbackPort" => "callback_port",
                            "redirectUri" => "redirect_uri",
                            other => other,
                        };
                        (key.to_string(), value.clone())
                    })
                    .collect();
                out.insert("oauth".to_string(), Value::Object(renamed));
            }
            _ => {}
        }
    }
    out
}

fn remove_opencode_server(id: &str) -> Result<bool, AppCommandError> {
    remove_opencode_server_at(&opencode_config_path(), id)
}

/// Stop OpenCode from running `id`: remove its native entry when that is on,
/// and a 1.x entry that runs — or would run once the native one is gone.
/// Entries that are switched off stay as the user left them.
fn remove_opencode_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    use crate::acp::opencode_config;

    let Some(text) = read_config_to_string(path)? else {
        return Ok(false);
    };
    let root =
        opencode_config::parse_object(&text).map_err(|e| invalid_opencode_config(path, &e))?;
    let Some(mcp) = root.get("mcp").and_then(Value::as_object) else {
        return Ok(false);
    };
    let native = opencode_native_servers(mcp).and_then(|servers| servers.get(id));
    let remove_native = native.is_some_and(|entry| !is_switched_off(entry, "disabled", true));
    let remove_legacy = !OPENCODE_MCP_RESERVED.contains(&id)
        && mcp.get(id).is_some_and(|entry| {
            is_opencode_direct_entry(entry) && !is_switched_off(entry, "enabled", false)
        })
        && (native.is_none() || remove_native);
    if !remove_native && !remove_legacy {
        return Ok(false);
    }

    let updated = opencode_config::edit_object(&text, |root| {
        let Some(mcp) = root.object_value("mcp") else {
            return;
        };
        if remove_native {
            if let Some(servers) = mcp.object_value("servers") {
                opencode_config::remove_property(&servers, id);
            }
        }
        if remove_legacy {
            opencode_config::remove_property(&mcp, id);
        }
    })
    .map_err(|e| invalid_opencode_config(path, &e))?;
    opencode_config::write_atomic(path, &updated).map_err(mcp_configuration_invalid)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// DeepSeek Harness  ($DSH_HOME/mcp.json  →  top-level `mcpServers`)
//
// Unlike every other agent above, this file is NOT read by the agent: the
// deepseek-acp bridge takes MCP servers exclusively as `session/new`'s
// `mcpServers` parameter and mounts them per session (that isolation is the
// whole point of its design). The store below is therefore Heph Work's own record
// of "which servers should DeepSeek get", and `load_mcp_servers_for_agent`
// forwards it over the ACP wire at every session birth — which is also why
// `DeepSeek` is deliberately NOT on the forward skip list in `connection.rs`.
//
// It lives under the harness home (relocatable via `DSH_HOME`) rather than in
// Heph Work's own data dir so it travels with the rest of the DeepSeek state a
// user backs up or moves, and it holds Heph Work's canonical spec shape verbatim
// (`type` + `command`/`args`/`env` | `url`/`headers`) — there is no foreign
// schema to translate to.
//
// Transport: the bridge mounts stdio and streamable HTTP only, and it
// EXPLICITLY rejects `sse` (upstream `dsh-mcp-client` has no such transport) —
// a rejected server fails `session/new` rather than being skipped, so an SSE
// entry here would break every DeepSeek session. `app_can_host_spec` excludes
// the pair, exactly as it does for Codex.
// ---------------------------------------------------------------------------

// ZCode client MCP configuration belongs to Heph Work, never to the official
// ZCode provider/credential documents. The canonical wire-store format is
// shared with DeepSeek; only the path and delivery agent differ.
fn zcode_mcp_json_path() -> PathBuf {
    crate::paths::heph_work_acp_transcripts_root()
        .with_file_name("mcp")
        .join("zcode.json")
}

fn read_zcode_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_deepseek_servers_at(&zcode_mcp_json_path())
}

fn deepseek_mcp_json_path() -> PathBuf {
    crate::parsers::deepseek::resolve_dsh_home_dir().join("mcp.json")
}

/// Write the DeepSeek MCP store with owner-only permissions.
///
/// Every other agent's store is created by the agent itself, with whatever
/// mode that agent chose; this one is created by HEPH_WORK, so its mode is Heph Work's
/// responsibility — and a stdio entry's `env` map routinely carries the token
/// the server authenticates with. Under the usual `022` umask a plain
/// `fs::write` would leave a fresh file `0644`, readable by every local user.
///
/// Same policy as [`crate::commands::acp::write_hermes_secret_file`]: create
/// fresh files `0600`, write EXISTING files through in place (preserving
/// inode, owner, ACLs and any symlink into a secret manager), and repair only
/// a WORLD-accessible mode — a deliberately group-shared `0640` is left alone.
/// The parent is created `0700` when it does not exist yet, matching what the
/// harness itself does with `$DSH_HOME`.
fn write_deepseek_json_file(path: &Path, value: &Value) -> Result<(), AppCommandError> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(AppCommandError::io)?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent).map_err(AppCommandError::io)?;
        }
    }

    let serialized = serde_json::to_string_pretty(value).map_err(|e| {
        mcp_configuration_invalid(format!(
            "failed to serialize JSON for {}: {e}",
            path.display()
        ))
    })?;
    let body = format!("{serialized}\n");

    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        // `metadata` follows symlinks, so this is "the resolved target does not
        // exist yet" — a fresh path, or a link whose target is missing.
        if fs::metadata(path).is_err() {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)
                .map_err(AppCommandError::io)?;
            return file.write_all(body.as_bytes()).map_err(AppCommandError::io);
        }
    }

    fs::write(path, &body).map_err(AppCommandError::io)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path)
            .map_err(AppCommandError::io)?
            .permissions()
            .mode();
        if mode & 0o007 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o770))
                .map_err(AppCommandError::io)?;
        }
    }

    Ok(())
}

// MiniMax Code client MCP assignments belong to Heph Work, not the native CLI
// profile. Forward this canonical stdio/http/sse store over ACP; the CLI also
// loads its own MCP config, and session entries win same-name conflicts.
fn read_minimax_code_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_deepseek_servers_at(&crate::acp::minimax_code::mcp_json_path())
}

fn read_deepseek_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_deepseek_servers_at(&deepseek_mcp_json_path())
}

fn read_deepseek_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_json_file(path)?;
    let mut out = BTreeMap::new();

    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(out);
    };

    for (id, spec) in servers {
        match canonicalize_spec(spec, "client MCP config") {
            Ok(normalized) => {
                out.insert(id.to_string(), normalized);
            }
            Err(err) => {
                eprintln!("[MCP] skip invalid client MCP entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

fn upsert_deepseek_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_deepseek_server_at(&deepseek_mcp_json_path(), id, spec)
}

fn upsert_deepseek_server_at(path: &Path, id: &str, spec: &Value) -> Result<(), AppCommandError> {
    let mut root = read_json_file(path)?;
    if !root.is_object() {
        root = json!({});
    }

    let canonical = canonicalize_spec(spec, "client MCP write")?;

    let obj = root.as_object_mut().ok_or_else(|| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    if !obj.get("mcpServers").map(Value::is_object).unwrap_or(false) {
        obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }

    let map = obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            mcp_configuration_invalid(format!("invalid mcpServers in {}", path.display()))
        })?;
    map.insert(id.to_string(), canonical);

    write_deepseek_json_file(path, &root)
}

fn remove_deepseek_server(id: &str) -> Result<bool, AppCommandError> {
    remove_deepseek_server_at(&deepseek_mcp_json_path(), id)
}

fn remove_deepseek_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    if !path.exists() {
        return Ok(false);
    }

    let mut root = read_json_file(path)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(false);
    };
    let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok(false);
    };

    let removed = servers.remove(id).is_some();
    if removed {
        write_deepseek_json_file(path, &root)?;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Google Antigravity  (<GEMINI_HOME>/config/mcp_config.json → `mcpServers`)
//
// The ACP server reads `<home>/config/mcp_config.json` at session setup
// (`acp_server/mcp_servers.py::load_global_mcp_configs`). That file is the
// CROSS-SURFACE one: Antigravity Desktop and the Antigravity CLI read the same
// path, which is why it lives under `config/` rather than the server's private
// `antigravity-acp/`. Entries are Claude-shaped — `command`/`args`/`env` for
// stdio, `url` for remote (the loader keys off which of the two is present) —
// and it tolerates both `{"mcpServers": {...}}` and a bare top-level map;
// Heph Work always writes the explicit `mcpServers` wrapper.
//
// Antigravity therefore sits ON the ACP forward skip list in `connection.rs`
// (with Hermes/Kimi/Grok/Cursor/Qoder). The server would in fact MERGE the two
// sources by name with the wire winning, so a double-mount is not possible —
// but defining the same server twice is still noise, and the built-in
// `heph-work-mcp` companion is injected separately by `inject_heph_work_mcp`, so
// delegation keeps working either way.
// ---------------------------------------------------------------------------

fn antigravity_mcp_config_path() -> PathBuf {
    crate::parsers::antigravity::resolve_antigravity_shared_config_dir().join("mcp_config.json")
}

/// Whether Antigravity's config holds an `mcpServers` value Heph Work refuses to
/// touch (see [`antigravity_servers_object`]). Pure, and shared by the writer
/// and the preflight below so the two can never disagree about what is
/// editable.
fn antigravity_config_blocks_edit(root: &Value) -> bool {
    matches!(root.get("mcpServers"), Some(value) if !value.is_object())
}

/// Refuse a multi-app save BEFORE it mutates anything, when Antigravity is one
/// of the targets and its config is not editable.
///
/// The multi-app commands walk the agents one at a time with a fail-fast `?`,
/// so an error partway through leaves the earlier agents already written — and
/// `mcp_upsert_local_server` REMOVES the server from every non-target agent in
/// that same walk. Antigravity is last in the list, so without this preflight
/// "assign this server to Antigravity only" could strip it from every other
/// agent, then fail, leaving it nowhere.
///
/// Only the upsert direction needs the guard: removing from Antigravity is a
/// no-op on an unreadable document, never an error, so an untargeted
/// Antigravity can't abort anyone else's save.
fn preflight_antigravity_upsert(targets: &BTreeSet<McpAppType>) -> Result<(), AppCommandError> {
    if !targets.contains(&McpAppType::Antigravity) {
        return Ok(());
    }
    let path = antigravity_mcp_config_path();
    let root = read_json_file(&path)?;
    if antigravity_config_blocks_edit(&root) {
        return Err(mcp_configuration_invalid(format!(
            "cannot edit {}: `mcpServers` is not an object. \
             Fix or remove that key before assigning MCP servers to Google Antigravity.",
            path.display()
        )));
    }
    Ok(())
}

/// Run a multi-app config mutation behind the upsert preflight.
///
/// The ordering ("check every target BEFORE writing any of them") is enforced
/// here by construction rather than left to each call site remembering it: the
/// mutations are only reachable through `mutate`, which this runs after the
/// preflight has passed. Adding another agent with a refusable config means
/// adding its check here, not auditing the callers again.
fn with_upsert_preflight<T>(
    upsert_targets: &BTreeSet<McpAppType>,
    mutate: impl FnOnce() -> Result<T, AppCommandError>,
) -> Result<T, AppCommandError> {
    with_preflight(
        || {
            preflight_antigravity_upsert(upsert_targets)?;
            preflight_opencode_upsert(upsert_targets)
        },
        mutate,
    )
}

/// The ordering itself, with the check injected so a test can force a refusal
/// (the real preflight's answer depends on the machine's own config, which
/// would make an ordering test pass for the wrong reason).
fn with_preflight<T>(
    preflight: impl FnOnce() -> Result<(), AppCommandError>,
    mutate: impl FnOnce() -> Result<T, AppCommandError>,
) -> Result<T, AppCommandError> {
    preflight()?;
    mutate()
}

fn read_antigravity_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_antigravity_servers_at(&antigravity_mcp_config_path())
}

/// Normalize a parsed `mcp_config.json` into the wrapped shape so a server can
/// be inserted or removed.
///
/// The loader accepts BOTH `{"mcpServers": {...}}` and a bare top-level map —
/// literally `data.get("mcpServers", data)`. That fallback is winner-take-all:
/// the moment an `mcpServers` key exists, every bare sibling stops being read.
/// So Heph Work cannot just add the wrapper to a bare document; doing that would
/// silently unmount every server the user already had. Bare entries are moved
/// INTO the wrapper instead, which is exactly the set the loader was returning
/// before, so the agent sees no change.
///
/// A present-but-not-an-object `mcpServers` is an `Err`, not something to
/// migrate around: the loader hands that value straight to its `isinstance`
/// check and rejects the WHOLE file, so Heph Work cannot know what the key means,
/// and dropping it to make room for a wrapper would destroy it. Refusing the
/// edit leaves the file exactly as the user wrote it — the same fail-closed
/// rule the Antigravity settings writer follows.
fn antigravity_servers_object(root: &mut Value) -> Result<&mut Map<String, Value>, ()> {
    if antigravity_config_blocks_edit(root) {
        return Err(());
    }
    let Some(obj) = root.as_object_mut() else {
        return Err(());
    };
    match obj.get("mcpServers") {
        Some(Value::Object(_)) => obj
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .ok_or(()),
        Some(_) => Err(()),
        None => {
            // Bare document: everything at the root is what the loader was
            // reading, so all of it moves into the wrapper.
            let migrated: Map<String, Value> = std::mem::take(obj).into_iter().collect();
            obj.insert("mcpServers".to_string(), Value::Object(migrated));
            obj.get_mut("mcpServers")
                .and_then(Value::as_object_mut)
                .ok_or(())
        }
    }
}

/// The servers a document declares, mirroring the loader exactly and without
/// mutating anything.
///
/// `None` means "this file contributes no servers", which is what the loader
/// reports both for a non-object root and for a malformed `mcpServers` —
/// `data.get("mcpServers", data)` returns that malformed value and the
/// `isinstance` check below it then rejects the file. It does NOT fall back to
/// the root in that case, so neither may Heph Work: reporting the root's siblings
/// as mounted servers would claim something the agent never sees.
fn antigravity_servers_view(root: &Value) -> Option<&Map<String, Value>> {
    match root.get("mcpServers") {
        Some(Value::Object(map)) => Some(map),
        Some(_) => None,
        // Bare top-level map — the loader's `data.get("mcpServers", data)`
        // fallback with the key absent.
        None => root.as_object(),
    }
}

fn read_antigravity_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_json_file(path)?;
    let mut out = BTreeMap::new();

    let Some(servers) = antigravity_servers_view(&root) else {
        return Ok(out);
    };

    for (id, spec) in servers {
        match canonicalize_spec(spec, "Antigravity config") {
            Ok(normalized) => {
                out.insert(id.to_string(), normalized);
            }
            Err(err) => {
                tracing::warn!("[MCP] skip invalid Antigravity MCP entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

fn upsert_antigravity_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_antigravity_server_at(&antigravity_mcp_config_path(), id, spec)
}

fn upsert_antigravity_server_at(
    path: &Path,
    id: &str,
    spec: &Value,
) -> Result<(), AppCommandError> {
    let mut root = read_json_file(path)?;
    if !root.is_object() {
        root = json!({});
    }

    let canonical = canonicalize_spec(spec, "Antigravity write")?;

    let map = antigravity_servers_object(&mut root).map_err(|()| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    map.insert(id.to_string(), canonical);

    write_json_file(path, &root)
}

fn remove_antigravity_server(id: &str) -> Result<bool, AppCommandError> {
    remove_antigravity_server_at(&antigravity_mcp_config_path(), id)
}

fn remove_antigravity_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    if !path.exists() {
        return Ok(false);
    }

    let mut root = read_json_file(path)?;
    // Reaches a bare entry too — removing it must work whichever shape the
    // document is in, and the migration keeps the remaining servers mounted.
    let Ok(servers) = antigravity_servers_object(&mut root) else {
        return Ok(false);
    };

    let removed = servers.remove(id).is_some();
    if removed {
        write_json_file(path, &root)?;
    }
    Ok(removed)
}

type LocalMcpReadResult = Result<BTreeMap<String, Value>, AppCommandError>;
type LocalMcpReadFn = fn() -> LocalMcpReadResult;

#[derive(Clone, Copy)]
struct LocalMcpReader {
    source: &'static str,
    app: McpAppType,
    read: LocalMcpReadFn,
}

impl LocalMcpReader {
    const fn new(source: &'static str, app: McpAppType, read: LocalMcpReadFn) -> Self {
        Self { source, app, read }
    }
}

fn local_mcp_readers() -> [LocalMcpReader; 10] {
    [
        LocalMcpReader::new("Claude Code", McpAppType::ClaudeCode, read_claude_servers),
        LocalMcpReader::new("Codex", McpAppType::Codex, read_codex_servers),
        LocalMcpReader::new("OpenCode", McpAppType::OpenCode, read_opencode_servers),
        LocalMcpReader::new("Kimi Code", McpAppType::KimiCode, read_kimi_code_servers),
        LocalMcpReader::new("Grok", McpAppType::Grok, read_grok_servers),
        LocalMcpReader::new("Cursor", McpAppType::Cursor, read_cursor_servers),
        LocalMcpReader::new("DeepSeek", McpAppType::DeepSeek, read_deepseek_servers),
        LocalMcpReader::new(
            "Antigravity",
            McpAppType::Antigravity,
            read_antigravity_servers,
        ),
        LocalMcpReader::new("ZCode", McpAppType::ZCode, read_zcode_servers),
        LocalMcpReader::new(
            "MiniMax Code",
            McpAppType::MiniMaxCode,
            read_minimax_code_servers,
        ),
    ]
}

/// Merge every agent's MCP config into one list, degrading a source that cannot
/// be read into a warning instead of failing the whole scan.
///
/// These files belong to the other agents and to the user, so any of them can be
/// empty, half-written or hand-edited into something Heph Work cannot parse. A
/// fail-fast `?` here meant one such file hid every OTHER agent's servers too
/// (issue #632: an empty `~/.gemini/config/mcp_config.json` emptied the entire
/// local MCP list). The broken source drops out; the rest of the scan stands.
///
/// Reading degrades. WRITING does not: callers that mutate must first clear the
/// scan through [`require_complete_scan`].
fn scan_local_servers_from_readers(readers: &[LocalMcpReader]) -> LocalMcpScan {
    let mut merged: BTreeMap<String, (Value, BTreeSet<McpAppType>)> = BTreeMap::new();
    let mut warnings: Vec<LocalMcpSourceWarning> = Vec::new();

    for reader in readers {
        let servers = match (reader.read)() {
            Ok(servers) => servers,
            Err(err) => {
                tracing::warn!(
                    source = reader.source,
                    app = ?reader.app,
                    error = ?err,
                    "[MCP] failed to scan local MCP source; skipping"
                );
                // A parse failure's own message names the offending file; an I/O
                // failure's does not (`AppCommandError::io` flattens those to
                // "Permission denied" and parks the specifics in `detail`), so
                // carry both or the warning cannot be acted on.
                warnings.push(LocalMcpSourceWarning {
                    app: reader.app,
                    message: match err.detail {
                        Some(detail) => format!("{}: {detail}", err.message),
                        None => err.message,
                    },
                });
                continue;
            }
        };

        for (id, spec) in servers {

            let entry = merged
                .entry(id.clone())
                .or_insert_with(|| (spec.clone(), BTreeSet::new()));
            if reader.app == McpAppType::KimiCode {
                // Kimi models fields no other agent does, and this merge is
                // first-writer-wins — so when an earlier agent already claimed the id,
                // fold Kimi's own fields back in or they never reach the editor (and the
                // next save writes them off disk). See `merge_kimi_extension_fields`.
                merge_kimi_extension_fields(&mut entry.0, &spec);
            }
            if reader.app == McpAppType::Cursor {
                // Same for Cursor's (`envFile`, `auth`, `tls`, …). See
                // `merge_cursor_extension_fields`.
                merge_cursor_extension_fields(&mut entry.0, &spec, &entry.1);
            }
            entry.1.insert(reader.app);
        }
    }

    LocalMcpScan {
        servers: merged
            .into_iter()
            .map(|(id, (spec, apps))| LocalMcpServer {
                id,
                spec,
                apps: apps.into_iter().collect(),
            })
            .collect(),
        warnings,
    }
}

fn scan_local_servers() -> LocalMcpScan {
    scan_local_servers_from_readers(&local_mcp_readers())
}

fn find_local_server(server_id: &str) -> Option<LocalMcpServer> {
    scan_local_servers()
        .servers
        .into_iter()
        .find(|item| item.id == server_id)
}

/// Refuse a reassignment that would act on an INCOMPLETE picture of who holds
/// the server.
///
/// `mcp_upsert_local_server` and `mcp_set_server_apps` both mean "these agents,
/// and no others" — every agent absent from the list they are handed gets the
/// server REMOVED. That list is seeded from a scan, so an agent whose config
/// could not be read is absent for that reason alone, and acting on it would
/// strip the server from an agent the user never unchecked (and then, in
/// `mcp_set_server_apps`, report it as held by nobody).
///
/// So: READING degrades past an unreadable source (issue #632 — one bad file
/// must not hide every agent's servers), WRITING does not. Blocking the save
/// costs the user one "fix this file" round trip; guessing costs them an
/// assignment they never asked to lose.
fn require_complete_scan(scan: &LocalMcpScan) -> Result<(), AppCommandError> {
    let Some(warning) = scan.warnings.first() else {
        return Ok(());
    };
    Err(mcp_configuration_invalid(format!(
        "cannot change MCP server assignments while {:?}'s configuration cannot be read \
         ({}). Fix or remove that file, then try again.",
        warning.app, warning.message
    )))
}

fn upsert_server_for_app(app: McpAppType, id: &str, spec: &Value) -> Result<(), AppCommandError> {
    let spec = &without_cursor_only_fields(app, spec);
    match app {
        McpAppType::ClaudeCode => upsert_claude_server(id, spec),
        McpAppType::Codex => upsert_codex_server(id, spec),
        McpAppType::OpenCode => upsert_opencode_server(id, spec),
        McpAppType::KimiCode => upsert_kimi_code_server(id, spec),
        McpAppType::Grok => upsert_grok_server(id, spec),
        McpAppType::Cursor => upsert_cursor_server(id, spec),
        McpAppType::DeepSeek => upsert_deepseek_server(id, spec),
        McpAppType::Antigravity => upsert_antigravity_server(id, spec),
        McpAppType::ZCode => upsert_deepseek_server_at(&zcode_mcp_json_path(), id, spec),
        McpAppType::MiniMaxCode => {
            upsert_deepseek_server_at(&crate::acp::minimax_code::mcp_json_path(), id, spec)
        }
    }
}

/// The servers Heph Work sends `agent_type` when it starts a session, read with
/// Heph Work's own environment: name → `{type, command/args/env | url/headers}`.
///
/// A thin door onto the MCP engine's reader
/// (`mcp_engine::session::servers_for_session`), which a launch calls with
/// the agent's own environment instead. What it leaves out — an entry the
/// agent's flag turns off, pi's and a custom agent's (nothing reaches them
/// over the wire), an entry named like the built-in companion — is told
/// there.
pub fn read_servers_for_agent_type(
    agent_type: crate::models::agent::AgentType,
) -> Result<BTreeMap<String, Value>, AppCommandError> {
    mcp_engine::session::servers_for_session(agent_type, &crate::parsers::AgentEnv::inherited())
}

// ---------------------------------------------------------------------------
// Kimi Code  (~/.kimi-code/mcp.json  →  top-level `mcpServers`)
//
// Kimi reads its user-global MCP config from `<KIMI_CODE_HOME>/mcp.json`
// (default `~/.kimi-code/mcp.json`) — a JSON file with a top-level `mcpServers`
// object of Claude-shaped entries (`command`/`args`/`env`/`cwd`, or `url` for
// http/sse). This mirrors CodeBuddy/Cline's JSON layout (NOT Codex's TOML).
//
// Because Kimi loads this file natively at session start, `KimiCode` is on the
// ACP forward skip list in `connection.rs` (like Hermes) so the same user
// servers aren't double-registered over `session/new`. The built-in `heph-work-mcp`
// companion is injected separately by `inject_heph_work_mcp`, so it still reaches
// Kimi regardless.
// ---------------------------------------------------------------------------

fn kimi_code_mcp_json_path() -> PathBuf {
    crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("mcp.json")
}

fn read_kimi_code_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_kimi_code_servers_at(&kimi_code_mcp_json_path())
}

/// Convert one Kimi `mcpServers` entry into Heph Work's canonical spec.
///
/// Kimi Code validates `mcp.json` with a Zod discriminated union keyed on
/// `transport` (`stdio`/`http`/`sse`): `command` ⇒ stdio, and a url-only remote
/// entry DEFAULTS to streamable HTTP — it never infers SSE from the URL path, and
/// `type` is not a recognized field (silently stripped). Mirror that so Heph Work
/// classifies an entry the way Kimi actually will: stdio from `command`; otherwise
/// a `url` is remote with transport taken from an explicit `transport` key (only
/// `sse` yields SSE), else HTTP. `type` is intentionally NOT consulted for remote
/// (Kimi ignores it). `transport` is then dropped from the canonical spec so it
/// can't leak into another agent's config on a cross-agent sync. See issue #325.
///
/// Schema last checked against 2.5.1: unchanged since 0.23.3 apart from the
/// optional `runtime_id` stdio field 0.38.0 added, 2.2.0 narrowing the stdio
/// `executor` enum to `local`, 2.5.0 renaming `runtime_id` to `environment_id`
/// and letting `executor` name `kaos` again, and a `deferred` flag on every
/// transport (see `is_kimi_extension_field`). 0.42.0 rewrote the agent loop but
/// left `mcpCore/config-schema.ts` byte-identical.
fn kimi_code_entry_to_canonical(spec: &Value, id: &str) -> Result<Value, AppCommandError> {
    let Some(obj) = spec.as_object() else {
        return canonicalize_spec(spec, "Kimi Code config");
    };
    let mut obj = obj.clone();
    // Kimi 0.23.3 keys the transport off the `transport` DISCRIMINANT whenever it is
    // present (exact literals `stdio`/`http`/`sse`, and it overrides `command`/`url`
    // shape); only when `transport` is ABSENT does it infer (`command` ⇒ stdio,
    // `url` ⇒ http). Crucially, Kimi never consults `type` — it strips it — so drop
    // any on-disk `type` up front: an explicit `transport` sets the canonical type
    // below, and an absent one leaves classification to canonicalize's own
    // command⇒stdio / url⇒http inference (matching Kimi) rather than a stale `type`.
    // `transport` is likewise dropped after mapping so it can't leak into another
    // agent's config on a cross-agent sync. See issue #325.
    obj.remove("type");
    // Read the discriminant into an owned value first so the map isn't borrowed when
    // we mutate it below. `transport` absent ⇒ infer; present-but-non-string or an
    // unknown literal ⇒ reject (as Kimi would).
    let explicit_transport = obj.get("transport").and_then(Value::as_str).map(str::to_string);
    if obj.contains_key("transport") {
        let canonical_type = match explicit_transport.as_deref() {
            Some("stdio") => "stdio",
            Some("http") => "http",
            Some("sse") => "sse",
            other => {
                let shown = other.unwrap_or("<non-string>");
                return Err(mcp_invalid_input(format!(
                    "Kimi Code config '{id}': unsupported transport '{shown}' (Kimi accepts only \"stdio\", \"http\", or \"sse\")"
                )));
            }
        };
        obj.insert("type".to_string(), Value::String(canonical_type.to_string()));
    }
    obj.remove("transport");
    canonicalize_spec(&Value::Object(obj), &format!("Kimi Code config '{id}'"))
}

fn read_kimi_code_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_json_file(path)?;
    let mut out = BTreeMap::new();

    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(out);
    };

    for (id, spec) in servers {
        match kimi_code_entry_to_canonical(spec, id) {
            Ok(normalized) => {
                out.insert(id.to_string(), normalized);
            }
            Err(err) => {
                eprintln!("[MCP] skip invalid Kimi Code MCP entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

fn is_non_empty_str(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.is_empty())
}

fn is_string_array(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

/// Kimi's `McpTimeoutMsSchema`: an integer in `1..=i32::MAX`.
///
/// `30000.0` counts: JSON numbers are doubles in JS, so Zod's `.int()` accepts
/// any integer-valued one. Rejecting it here would drop a timeout Kimi honors.
fn is_kimi_timeout_ms(value: &Value) -> bool {
    let Some(ms) = value.as_f64() else {
        return false;
    };
    ms.fract() == 0.0 && (1.0..=f64::from(i32::MAX)).contains(&ms)
}

/// The `mcp.json` fields Kimi models that no other agent Heph Work writes models —
/// checked against every per-server schema in this file plus OpenClaw's
/// `McpServerConfig` and Cline's `McpServerRegistration`, the two richest. That
/// exclusivity is what lets Kimi's copy be authoritative for them in
/// `merge_kimi_extension_fields`.
///
/// `enabledTools` is the one exception: Cursor's `mcp.json` has it too, with
/// the same meaning. Kimi's copy can still be authoritative, because Cursor
/// reads after Kimi — at Kimi's turn in the scan, an `enabledTools` on the
/// resolved spec came from an agent that does not model it — and Cursor's
/// merge leaves Kimi's value alone (see `merge_cursor_extension_fields`).
const KIMI_OWNED_KEYS: &[&str] = &[
    "runtime_id",
    "environment_id",
    "executor",
    "deferred",
    "bearerTokenEnvVar",
    "auth",
    "startupTimeoutMs",
    "toolTimeoutMs",
    "enabledTools",
    "disabledTools",
];

/// Whether a key in [`KIMI_OWNED_KEYS`] carries a
/// value that still satisfies Kimi's schema for this transport.
///
/// Validation is not optional: Kimi rejects the ENTIRE `mcpServers` record when a
/// field it knows has the wrong type, so a wrong-shaped value must be dropped
/// rather than written back. `stdio` selects the branch of Kimi's discriminated
/// union, since `runtime_id`/`environment_id`/`executor` are stdio-only and
/// `auth`/`bearerTokenEnvVar` are remote-only.
fn is_kimi_extension_field(key: &str, value: &Value, stdio: bool) -> bool {
    match key {
        // stdio: which runtime executes the command. `runtime_id` arrived in
        // Kimi 0.38.0 alongside the runtime-binding rework. 2.5.0 renamed
        // runtimes to environments: its schema no longer has the key, strips
        // it, and starts such a server in the default `local` environment.
        // Kept for a Kimi older than 2.5.0, which still honours it.
        "runtime_id" => stdio && is_non_empty_str(value),
        // stdio, from 2.5.0: the environment that executes the command. One
        // Kimi has no environment of fails that server alone ("environment
        // <id> does not exist").
        "environment_id" => stdio && is_non_empty_str(value),
        // `local` is the only executor that starts. Kimi 2.2.0 deleted the
        // never-implemented `kaos` from the enum, and through 2.4.1 one entry
        // still naming it failed the whole file at load ("mcp config initial
        // load failed"), taking every other server in it down too. 2.1.1
        // only refused to start that one server, and so does 2.5.0, which
        // takes `kaos` back into the enum but refuses it at start ("MCP stdio
        // executor 'kaos' is not supported; use environment_id to select the
        // execution environment"). So Heph Work drops `kaos` from any entry it
        // saves. Entries it does not touch keep it: upstream chose to fail
        // them, and turning a `kaos` server into a local launch is not Heph Work's
        // call.
        "executor" => stdio && value.as_str() == Some("local"),
        // http/sse: OAuth is the only literal Kimi accepts for `auth`.
        "auth" => !stdio && value.as_str() == Some("oauth"),
        "bearerTokenEnvVar" => !stdio && is_non_empty_str(value),
        // Common to every transport. `deferred` holds a server's tools back
        // from the model until it searches for them (seen in 2.4.1 and 2.5.1).
        "deferred" => value.is_boolean(),
        "startupTimeoutMs" | "toolTimeoutMs" => is_kimi_timeout_ms(value),
        "enabledTools" | "disabledTools" => is_string_array(value),
        _ => false,
    }
}

/// Resolve the Kimi-only fields of the canonical spec a server resolved to from
/// Kimi's own copy.
///
/// Heph Work keeps ONE canonical spec per server across every agent, and
/// `scan_local_servers` resolves a server present in several agents to the FIRST
/// agent's copy. A server that also lives in, say, Codex's config would
/// otherwise surface as Codex's projection, which never carried Kimi's fields —
/// and since the settings UI hands that same spec back on save, the next save
/// would write them off disk. Folding them in keeps the canonical spec an honest
/// description of what is on disk, which is also what makes DELETING one work:
/// the field is visible in the editor, and a spec that omits it means the user
/// removed it, not that some other agent's reader never had it.
///
/// For [`KIMI_OWNED_KEYS`] Kimi's copy wins outright, its ABSENCE included.
/// Those keys mean nothing to any other agent, but Heph Work's permissive writers do
/// copy them into other agents' config files — so an earlier-scanned agent can
/// hold a stale echo of one, and letting that echo stand would pin the canonical
/// spec to a value the user has since changed or deleted in Kimi's own
/// `/mcp-config`.
///
/// Every value must satisfy Kimi's schema for the transport the resolved spec
/// declares: a stdio-only `runtime_id` or `environment_id` is not folded onto a
/// remote server, and a wrong-typed value is dropped rather than carried.
fn merge_kimi_extension_fields(
    canonical: &mut Value,
    kimi_spec: &Value,
) {
    let Some(source) = kimi_spec.as_object() else {
        return;
    };
    let Some(target) = canonical.as_object_mut() else {
        return;
    };
    let stdio = target.get("type").and_then(Value::as_str) == Some("stdio");
    for key in KIMI_OWNED_KEYS {
        target.remove(*key);
        let Some(value) = source.get(*key) else {
            continue;
        };
        if is_kimi_extension_field(key, value, stdio) {
            target.insert((*key).to_string(), value.clone());
        }
    }
}

/// Convert Heph Work's canonical spec into a Kimi `mcpServers` entry.
///
/// Kimi Code keys the transport off a `transport` field (Zod
/// discriminated union), defaulting a url-only remote entry to streamable HTTP — an
/// SSE server MUST carry an explicit `transport: "sse"` or it silently downgrades to
/// HTTP. So emit `transport` for remote entries. The streamable-HTTP literal is
/// `"http"` (NOT `"streamable-http"`, which Kimi rejects — and one bad entry fails
/// the whole `mcpServers` record). stdio needs no `transport` (Kimi injects it from
/// `command`). The canonical `type` is left in place but Kimi ignores/strips it.
/// See issue #325.
fn canonical_to_kimi_code_entry(spec: &Value) -> Result<Value, AppCommandError> {
    let canonical = canonicalize_spec(spec, "Kimi Code write")?;
    let Some(obj) = canonical.as_object() else {
        return Ok(canonical);
    };
    let transport = match obj.get("type").and_then(Value::as_str) {
        Some("http") => Some("http"),
        Some("sse") => Some("sse"),
        _ => None, // stdio: Kimi infers the transport from `command`
    };
    // Emit only the fields Kimi models, each validated to its expected type — the
    // same guard the Codex writer uses. Kimi validates its known fields and rejects
    // the ENTIRE `mcpServers` record on a wrong-typed one (e.g. `"enabled": "false"`),
    // so a stray same-named foreign value must not ride canonicalize's passthrough
    // onto disk. The canonical `command`/`args`/`env`/`cwd`/`url`/`headers` already
    // carry Kimi-compatible types; `type` is kept but Kimi ignores/strips it.
    // See issue #325.
    //
    // `is_kimi_extension_field` covers the keys Kimi models but Heph Work has no UI
    // for. They exist on disk when the user set them through Kimi's own
    // `/mcp-config`, and dropping them would quietly break that server — an
    // OAuth'd remote losing its `auth`, or an `environment_id` entry falling
    // back to the local environment. The scan folds Kimi's own copies into the spec
    // this receives (`merge_kimi_extension_fields`), so forwarding what the
    // spec carries keeps them.
    let mut out = Map::new();
    for (key, value) in obj {
        let keep = match key.as_str() {
            "type" | "command" | "args" | "env" | "cwd" | "url" | "headers" => true,
            "enabled" => value.is_boolean(),
            other => is_kimi_extension_field(other, value, transport.is_none()),
        };
        if keep {
            out.insert(key.clone(), value.clone());
        }
    }
    if let Some(transport) = transport {
        out.insert("transport".to_string(), Value::String(transport.to_string()));
    }
    Ok(Value::Object(out))
}

fn upsert_kimi_code_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_kimi_code_server_at(&kimi_code_mcp_json_path(), id, spec)
}

fn upsert_kimi_code_server_at(
    path: &Path,
    id: &str,
    spec: &Value,
) -> Result<(), AppCommandError> {
    let mut root = read_json_file(path)?;
    if !root.is_object() {
        root = json!({});
    }

    let canonical = canonical_to_kimi_code_entry(spec)?;

    let obj = root.as_object_mut().ok_or_else(|| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    if !obj.get("mcpServers").map(Value::is_object).unwrap_or(false) {
        obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }

    let map = obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            mcp_configuration_invalid(format!("invalid mcpServers in {}", path.display()))
        })?;
    map.insert(id.to_string(), canonical);

    write_json_file(path, &root)
}

fn remove_kimi_code_server(id: &str) -> Result<bool, AppCommandError> {
    remove_kimi_code_server_at(&kimi_code_mcp_json_path(), id)
}

fn remove_kimi_code_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    if !path.exists() {
        return Ok(false);
    }

    let mut root = read_json_file(path)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(false);
    };
    let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok(false);
    };

    let removed = servers.remove(id).is_some();
    if removed {
        write_json_file(path, &root)?;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Grok  (~/.grok/config.toml  →  [mcp_servers.<name>])
//
// Grok reads its user-global MCP config from `<GROK_HOME>/config.toml` (default
// `~/.grok/config.toml`) under `[mcp_servers.<name>]` sections — the same TOML
// table Codex uses, but WITHOUT a `type` discriminator: Grok infers the
// transport from the presence of `command` (stdio) vs `url` (http/sse). The
// file also holds unrelated sections (`[cli]`, `[ui]`, `[model.*]`), so we
// read/modify/write the whole document and only touch `[mcp_servers]`.
//
// Because Grok loads this file natively at session start, `Grok` is on the ACP
// forward skip list in `connection.rs` (like Hermes/Kimi) so the same user
// servers aren't double-registered over `session/new`. The built-in `heph-work-mcp`
// companion is injected separately by `inject_heph_work_mcp`, so it still reaches
// Grok over the wire regardless.
// ---------------------------------------------------------------------------

fn grok_config_toml_path() -> PathBuf {
    crate::parsers::grok::resolve_grok_home_dir().join("config.toml")
}

fn read_grok_root_toml_at(path: &Path) -> Result<toml::Value, AppCommandError> {
    let Some(raw) = read_config_to_string(path)? else {
        return Ok(toml::Value::Table(toml::map::Map::new()));
    };
    let parsed = raw.parse::<toml::Value>().map_err(|e| {
        mcp_configuration_invalid(format!("invalid TOML at {}: {e}", path.display()))
    })?;
    if !parsed.is_table() {
        return Err(mcp_configuration_invalid(format!(
            "invalid TOML root at {}: expected table",
            path.display()
        )));
    }
    Ok(parsed)
}

fn write_grok_root_toml_at(path: &Path, root: &toml::Value) -> Result<(), AppCommandError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(AppCommandError::io)?;
    }
    let serialized = toml::to_string_pretty(root).map_err(|e| {
        mcp_configuration_invalid(format!("failed to serialize TOML for {}: {e}", path.display()))
    })?;
    fs::write(path, format!("{serialized}\n")).map_err(AppCommandError::io)
}

/// Canonical spec → a Grok `[mcp_servers.<name>]` TOML entry. Grok has no
/// `type` key (it infers transport from `command`/`url`), so we never write one;
/// unknown canonical keys (e.g. `enabled`, `startup_timeout_sec`) pass through.
fn canonical_to_grok_entry(spec: &Value) -> Result<toml::Value, AppCommandError> {
    let canonical = canonicalize_spec(spec, "Grok conversion")?;
    let obj = canonical
        .as_object()
        .ok_or_else(|| mcp_invalid_input("Grok conversion: canonical spec must be an object"))?;
    let typ = obj.get("type").and_then(Value::as_str).unwrap_or("stdio");

    let mut table = toml::map::Map::new();
    match typ {
        "stdio" => {
            let command = obj.get("command").and_then(Value::as_str).ok_or_else(|| {
                mcp_invalid_input("Grok conversion: stdio MCP spec missing command")
            })?;
            table.insert("command".to_string(), toml::Value::String(command.to_string()));
            if let Some(args) = obj.get("args").and_then(Value::as_array) {
                let values = args
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| toml::Value::String(value.to_string()))
                    .collect::<Vec<_>>();
                if !values.is_empty() {
                    table.insert("args".to_string(), toml::Value::Array(values));
                }
            }
            if let Some(env) = obj.get("env").and_then(Value::as_object) {
                let mut env_table = toml::map::Map::new();
                for (key, value) in env {
                    if let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        env_table.insert(key.to_string(), toml::Value::String(text.to_string()));
                    }
                }
                if !env_table.is_empty() {
                    table.insert("env".to_string(), toml::Value::Table(env_table));
                }
            }
            if let Some(cwd) = obj
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                table.insert("cwd".to_string(), toml::Value::String(cwd.to_string()));
            }
        }
        "http" | "sse" => {
            // Grok infers `http` from a bare `url` and omits `type` for it, but
            // SSE must carry an explicit `type = "sse"` (verified against Grok's
            // CLI) — otherwise it round-trips back to `http` and loses the SSE
            // transport.
            if typ == "sse" {
                table.insert("type".to_string(), toml::Value::String("sse".to_string()));
            }
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| mcp_invalid_input("Grok conversion: remote MCP spec missing url"))?;
            table.insert("url".to_string(), toml::Value::String(url.to_string()));
            if let Some(headers) = obj.get("headers").and_then(Value::as_object) {
                let mut headers_table = toml::map::Map::new();
                for (key, value) in headers {
                    if let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        headers_table
                            .insert(key.to_string(), toml::Value::String(text.to_string()));
                    }
                }
                if !headers_table.is_empty() {
                    table.insert("headers".to_string(), toml::Value::Table(headers_table));
                }
            }
        }
        other => {
            return Err(mcp_invalid_input(format!(
                "Grok conversion: unsupported MCP type '{other}'"
            )));
        }
    }

    // Preserve any extra canonical keys (e.g. `enabled`, timeouts) except the
    // transport fields we already emitted and `type` (Grok has none).
    for (key, value) in obj {
        if matches!(
            key.as_str(),
            "type" | "command" | "args" | "env" | "cwd" | "url" | "headers"
        ) {
            continue;
        }
        if let Some(converted) = json_to_toml_value(value) {
            table.insert(key.to_string(), converted);
        }
    }

    Ok(toml::Value::Table(table))
}

/// A Grok `[mcp_servers.<name>]` TOML entry → canonical spec. Transport is
/// inferred: a `url` is http (unless SSE is explicit elsewhere), else stdio.
fn grok_entry_to_canonical(id: &str, value: &toml::Value) -> Result<Value, AppCommandError> {
    let table = value
        .as_table()
        .ok_or_else(|| mcp_invalid_input(format!("Grok MCP entry '{id}' must be a table")))?;

    let mut spec = Map::new();
    // Grok omits `type` for stdio and http (a bare `url` implies http), but
    // writes `type = "sse"` explicitly for SSE (verified against Grok's CLI).
    // Honor an explicit type; otherwise infer the transport from `url` presence.
    let explicit_type = table
        .get("type")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let has_url = table
        .get("url")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some();
    let is_remote = matches!(explicit_type, Some("http") | Some("sse"))
        || (has_url && explicit_type != Some("stdio"));

    if is_remote {
        let canonical_type = if explicit_type == Some("sse") { "sse" } else { "http" };
        spec.insert("type".to_string(), Value::String(canonical_type.to_string()));
        if let Some(url) = table.get("url").and_then(toml::Value::as_str) {
            spec.insert("url".to_string(), Value::String(url.trim().to_string()));
        }
        if let Some(headers) = table.get("headers").and_then(toml::Value::as_table) {
            let mut mapped = Map::new();
            for (key, value) in headers {
                if let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    mapped.insert(key.to_string(), Value::String(text.to_string()));
                }
            }
            if !mapped.is_empty() {
                spec.insert("headers".to_string(), Value::Object(mapped));
            }
        }
    } else {
        spec.insert("type".to_string(), Value::String("stdio".to_string()));
        if let Some(command) = table
            .get("command")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            spec.insert("command".to_string(), Value::String(command.to_string()));
        }
        if let Some(args) = table.get("args").and_then(toml::Value::as_array) {
            let values = args
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| Value::String(value.to_string()))
                .collect::<Vec<_>>();
            if !values.is_empty() {
                spec.insert("args".to_string(), Value::Array(values));
            }
        }
        if let Some(env) = table.get("env").and_then(toml::Value::as_table) {
            let mut env_map = Map::new();
            for (key, value) in env {
                if let Some(text) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    env_map.insert(key.to_string(), Value::String(text.to_string()));
                }
            }
            if !env_map.is_empty() {
                spec.insert("env".to_string(), Value::Object(env_map));
            }
        }
        if let Some(cwd) = table
            .get("cwd")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            spec.insert("cwd".to_string(), Value::String(cwd.to_string()));
        }
    }

    // Passthrough for any Grok-specific keys we don't model (enabled, timeouts).
    // `type` is handled explicitly above (transport inference), so skip it here.
    for (key, value) in table {
        if matches!(
            key.as_str(),
            "type" | "command" | "args" | "env" | "cwd" | "url" | "headers"
        ) {
            continue;
        }
        spec.insert(key.to_string(), toml_to_json_value(value));
    }

    canonicalize_spec(&Value::Object(spec), "Grok config")
}

fn read_grok_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_grok_servers_at(&grok_config_toml_path())
}

fn read_grok_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_grok_root_toml_at(path)?;
    let mut out = BTreeMap::new();
    let Some(table) = root.as_table() else {
        return Ok(out);
    };
    if let Some(servers) = table.get("mcp_servers").and_then(toml::Value::as_table) {
        for (id, spec) in servers {
            match grok_entry_to_canonical(id, spec) {
                Ok(normalized) => {
                    out.insert(id.to_string(), normalized);
                }
                Err(err) => {
                    tracing::warn!("[MCP] skip invalid Grok mcp_servers entry id={id}: {err}");
                }
            }
        }
    }
    Ok(out)
}

fn upsert_grok_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_grok_server_at(&grok_config_toml_path(), id, spec)
}

fn upsert_grok_server_at(path: &Path, id: &str, spec: &Value) -> Result<(), AppCommandError> {
    let mut root = read_grok_root_toml_at(path)?;
    let table = root
        .as_table_mut()
        .ok_or_else(|| mcp_configuration_invalid("Grok root TOML must be a table"))?;

    let entry = canonical_to_grok_entry(spec)?;
    if !table
        .get("mcp_servers")
        .map(toml::Value::is_table)
        .unwrap_or(false)
    {
        table.insert(
            "mcp_servers".to_string(),
            toml::Value::Table(toml::map::Map::new()),
        );
    }
    let mcp_servers = table
        .get_mut("mcp_servers")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| mcp_configuration_invalid("Grok mcp_servers must be a TOML table"))?;
    mcp_servers.insert(id.to_string(), entry);

    write_grok_root_toml_at(path, &root)
}

fn remove_grok_server(id: &str) -> Result<bool, AppCommandError> {
    remove_grok_server_at(&grok_config_toml_path(), id)
}

fn remove_grok_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    if !path.exists() {
        return Ok(false);
    }
    let mut root = read_grok_root_toml_at(path)?;
    let Some(table) = root.as_table_mut() else {
        return Ok(false);
    };
    let mut removed = false;
    if let Some(mcp_servers) = table.get_mut("mcp_servers").and_then(toml::Value::as_table_mut) {
        removed |= mcp_servers.remove(id).is_some();
        if mcp_servers.is_empty() {
            table.remove("mcp_servers");
        }
    }
    if removed {
        write_grok_root_toml_at(path, &root)?;
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Cursor  (~/.cursor/mcp.json  →  top-level `mcpServers`)
//
// Cursor's CLI (and IDE — the file is shared) reads its user-global MCP config
// from `~/.cursor/mcp.json` — a JSON file with a top-level `mcpServers`
// object. The CLI (checked against 2026.10.22-27dcf5f; 2026.11.05-86047df,
// 2026.11.11-b912975, 2026.11.13-eacade1 and 2026.11.22-e9042b2 start, list
// and reject the same entries) parses each entry with a Zod union: stdio when
// it has a `command` and its optional `type` is `"stdio"`, otherwise remote
// when it has a `url` and its optional `type` is `"http"` or `"sse"`. A remote entry tries
// streamable HTTP first and falls back to SSE unless it says `type: "sse"`,
// which goes straight to SSE.
// Unknown keys are stripped, but an entry that fits neither branch, or a
// field Cursor knows with the wrong shape, fails the WHOLE file, and Cursor
// then loads none of its servers.
//
// Besides the canonical fields, Cursor models `envFile` and
// `startupTimeoutSec` (stdio), `auth`, `tls` and `placement` (remote), and
// `enabledTools` (both). The writer emits the canonical fields plus those,
// each validated to the shape Cursor takes (`is_cursor_extension_field`), and
// writes `type` only for SSE. The scan folds Cursor's own copies back into a
// server another agent claimed first (`merge_cursor_extension_fields`), a
// save from the editor keeps Cursor's value for every field the user left
// alone (`upsert_cursor_server_at`), and no other agent's config receives
// them (`without_cursor_only_fields`).
//
// Because Cursor loads this file natively at session start, `Cursor` is on the
// ACP forward skip list in `connection.rs` (like Hermes/Kimi/Grok) so the same
// user servers aren't double-registered over `session/new`. The built-in
// `heph-work-mcp` companion is injected separately by `inject_heph_work_mcp`, so it
// still reaches Cursor over the wire regardless.
// ---------------------------------------------------------------------------

fn cursor_mcp_json_path() -> PathBuf {
    // Deliberately NOT `resolve_cursor_config_dir()`: the CLI reads its
    // user-level MCP config from a hardcoded `~/.cursor/mcp.json` (every
    // loader in the 2026.07.16 bundle joins `homedir()`, and 2026.10.22's
    // still do), even when `CURSOR_CONFIG_DIR`/`XDG_CONFIG_HOME` relocate
    // chats + cli-config.json.
    dirs::home_dir().unwrap_or_default().join(".cursor").join("mcp.json")
}

fn read_cursor_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
    read_cursor_servers_at(&cursor_mcp_json_path())
}

fn read_cursor_servers_at(path: &Path) -> Result<BTreeMap<String, Value>, AppCommandError> {
    let root = read_json_file(path)?;
    let mut out = BTreeMap::new();

    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(out);
    };

    for (id, spec) in servers {
        match cursor_entry_to_canonical(spec, id) {
            Ok(normalized) => {
                out.insert(id.to_string(), normalized);
            }
            Err(err) => {
                eprintln!("[MCP] skip invalid Cursor MCP entry id={id}: {err}");
            }
        }
    }

    Ok(out)
}

/// Convert one Cursor `mcpServers` entry into Heph Work's canonical spec.
///
/// The transport is the branch of Cursor's union the entry lands in: stdio
/// when it passes [`fits_cursor_stdio`], otherwise remote when it passes
/// [`fits_cursor_remote`], with its `type` (none meaning `http`). So an entry
/// with both a `command` and a `url` is remote when a stdio field is
/// malformed, as it is for Cursor. An entry that lands in neither is one
/// Cursor rejects; its `type` is dropped and canonicalize infers the
/// transport from shape, as it did before Cursor had a `type` field.
///
/// A valid `auth` keeps only the keys Cursor reads, as Cursor itself does.
/// That also leaves every `auth` taken from Cursor recognizably Cursor's (see
/// [`is_cursor_style_auth`]), whatever else the user's file put in it.
fn cursor_entry_to_canonical(spec: &Value, id: &str) -> Result<Value, AppCommandError> {
    let source = format!("Cursor config '{id}'");
    let Some(obj) = spec.as_object() else {
        return canonicalize_spec(spec, &source);
    };
    let transport = if fits_cursor_stdio(obj) {
        Some("stdio")
    } else if fits_cursor_remote(obj) {
        Some(obj.get("type").and_then(Value::as_str).unwrap_or("http"))
    } else {
        None
    };
    let mut obj = obj.clone();
    match transport {
        Some(transport) => {
            obj.insert("type".to_string(), Value::String(transport.to_string()));
        }
        None => {
            obj.remove("type");
        }
    }
    if obj.get("auth").is_some_and(is_cursor_auth) {
        if let Some(Value::Object(auth)) = obj.get_mut("auth") {
            auth.retain(|key, _| matches!(key.as_str(), "CLIENT_ID" | "CLIENT_SECRET" | "scopes"));
        }
    }
    canonicalize_spec(&Value::Object(obj), &source)
}

/// Whether `entry` passes the stdio branch of Cursor's union: a string
/// `command`, and every other stdio field it has well-formed. A field that is
/// present must hold a value — `null` fails, as Zod's `optional` takes only
/// a missing key. A bad `startupTimeoutSec` is no reason to fail: Cursor
/// discards it.
pub(crate) fn fits_cursor_stdio(entry: &Map<String, Value>) -> bool {
    let absent_or = |key: &str, check: fn(&Value) -> bool| entry.get(key).is_none_or(check);
    entry.get("command").is_some_and(Value::is_string)
        && absent_or("type", |value| value.as_str() == Some("stdio"))
        && absent_or("args", is_string_array)
        && absent_or("env", is_string_map)
        && absent_or("envFile", Value::is_string)
        && absent_or("cwd", Value::is_string)
        && absent_or("enabledTools", is_string_array)
}

/// Whether `entry` passes the remote branch of Cursor's union: a string
/// `url`, and every other remote field it has well-formed.
pub(crate) fn fits_cursor_remote(entry: &Map<String, Value>) -> bool {
    let absent_or = |key: &str, check: fn(&Value) -> bool| entry.get(key).is_none_or(check);
    entry.get("url").is_some_and(Value::is_string)
        && absent_or("type", |value| matches!(value.as_str(), Some("http" | "sse")))
        && absent_or("headers", is_string_map)
        && absent_or("auth", is_cursor_auth)
        && absent_or("tls", is_cursor_tls)
        && absent_or("placement", |value| {
            matches!(value.as_str(), Some("server" | "client"))
        })
        && absent_or("enabledTools", is_string_array)
}

fn is_string_map(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.values().all(Value::is_string))
}

/// The per-server fields Cursor models beyond the canonical spec.
const CURSOR_EXTENSION_KEYS: &[&str] = &[
    "envFile",
    "startupTimeoutSec",
    "auth",
    "tls",
    "placement",
    "enabledTools",
];

/// A Cursor field, validated to the shape Cursor's schema takes for this
/// transport.
///
/// A wrong-shaped value is dropped rather than written: one would cost the
/// user every server in the file. Only `startupTimeoutSec` is forgiving —
/// Cursor discards a bad value and waits the default 60 s (it caps a good one
/// at 300 s) — but Heph Work still writes only a value Cursor would use. An
/// `auth` must also be recognizably Cursor's: pi's object is one Cursor
/// would accept, but it is pi's, and taking it would replace Cursor's client.
fn is_cursor_extension_field(key: &str, value: &Value, stdio: bool) -> bool {
    match key {
        "envFile" => stdio && value.is_string(),
        "startupTimeoutSec" => stdio && value.as_f64().is_some_and(|secs| secs > 0.0),
        "auth" => !stdio && is_cursor_style_auth(value) && is_cursor_auth(value),
        "tls" => !stdio && is_cursor_tls(value),
        "placement" => !stdio && matches!(value.as_str(), Some("server" | "client")),
        "enabledTools" => is_string_array(value),
        _ => false,
    }
}

/// Cursor's `auth`, the static OAuth client of a server that has no dynamic
/// registration: a string `CLIENT_ID`, optionally a string `CLIENT_SECRET`
/// and string `scopes`. Cursor drops any other key in it.
fn is_cursor_auth(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get("CLIENT_ID").is_some_and(Value::is_string)
        && obj.get("CLIENT_SECRET").is_none_or(Value::is_string)
        && obj.get("scopes").is_none_or(is_string_array)
}

/// Whether `value` is meant as Cursor's `auth`, valid or not: an object naming
/// a `CLIENT_ID`. Kimi's and OpenClaw's `auth` is the string `"oauth"`, and
/// pi's object names a `provider` — and may carry other keys besides, so one
/// with a `provider` is pi's even when it has a `CLIENT_ID` too.
fn is_cursor_style_auth(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| obj.contains_key("CLIENT_ID") && !obj.contains_key("provider"))
}

/// Cursor's `tls`: exactly `{"caBundle": <PEM>}` — any other key in it fails
/// the file — with the PEM, trimmed the way JavaScript trims, between 1 and
/// 131072 UTF-16 code units long.
fn is_cursor_tls(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let Some(pem) = obj.get("caBundle").and_then(Value::as_str) else {
        return false;
    };
    // `String.prototype.trim` strips U+FEFF but not U+0085; Rust's
    // `char::is_whitespace` does the opposite and agrees on everything else.
    let trimmed =
        pem.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    obj.len() == 1 && (1..=131_072).contains(&trimmed.encode_utf16().count())
}

/// Resolve Cursor's fields on the spec the scan resolved a server to.
///
/// The scan is first-writer-wins and reads Cursor late, so a server another
/// agent also holds surfaces as THAT agent's copy. Its value for a Cursor
/// field is at best a stale echo of an earlier save, so Cursor's copy is
/// authoritative, its ABSENCE included: the editor shows what Cursor's file
/// says, and a field deleted there stays deleted.
///
/// Two fields are not Cursor's alone. `enabledTools` means the same in Kimi's
/// `mcp.json`, and when Kimi also holds the server its own merge has already
/// settled it: Kimi's value, or its absence, stands, and Cursor's is not
/// folded in on top, or the next save would hand Kimi a tool allowlist it
/// never had. `auth` is a client object only in Cursor's config: Kimi and
/// OpenClaw write the string `"oauth"`, and pi either a string or
/// `{"provider": …}`. A resolved `auth` of another shape is therefore never
/// an echo of Cursor's and stays — whether pi holds the server cannot even be
/// known yet, as pi is read last. Either way the save still keeps Cursor's
/// own value on disk (see [`upsert_cursor_server_at`]).
fn merge_cursor_extension_fields(
    resolved: &mut Value,
    cursor_spec: &Value,
    earlier_holders: &BTreeSet<McpAppType>,
) {
    let stdio = resolved.get("type").and_then(Value::as_str) == Some("stdio");
    let Some(target) = resolved.as_object_mut() else {
        return;
    };
    let source = cursor_spec.as_object();
    for key in CURSOR_EXTENSION_KEYS {
        let theirs = match *key {
            "enabledTools" => earlier_holders.contains(&McpAppType::KimiCode),
            "auth" => target
                .get("auth")
                .is_some_and(|auth| !is_cursor_style_auth(auth)),
            _ => false,
        };
        if theirs {
            continue;
        }
        match source
            .and_then(|obj| obj.get(*key))
            .filter(|value| is_cursor_extension_field(key, value, stdio))
        {
            Some(value) => {
                target.insert((*key).to_string(), value.clone());
            }
            None => {
                target.remove(*key);
            }
        }
    }
}

/// `spec` as `app` should receive it: without the fields only Cursor reads.
///
/// Once Cursor holds a server, the canonical spec carries Cursor's fields (see
/// [`merge_cursor_extension_fields`]), and the writers that pass unknown keys
/// through would copy them into every other agent's config. They do nothing
/// there, and Cursor's `auth` object does harm: OpenClaw rejects its whole
/// config when `auth` is anything but `"oauth"`, and pi's MCP adapter skips a
/// server whose `auth` object names no provider. Kimi models `enabledTools`
/// itself, so Kimi keeps it.
fn without_cursor_only_fields(app: McpAppType, spec: &Value) -> Value {
    let mut spec = spec.clone();
    if app == McpAppType::Cursor {
        return spec;
    }
    if let Some(obj) = spec.as_object_mut() {
        obj.retain(|key, value| match key.as_str() {
            "envFile" | "startupTimeoutSec" | "tls" | "placement" => false,
            "enabledTools" => app == McpAppType::KimiCode,
            "auth" => !is_cursor_style_auth(value),
            _ => true,
        });
    }
    spec
}

/// Convert Heph Work's canonical spec into a Cursor `mcpServers` entry: the
/// canonical fields Cursor models plus the Cursor fields that pass
/// [`is_cursor_extension_field`], and `type` only for SSE, the one transport
/// Cursor would not pick by itself. Anything else — whatever foreign keys
/// canonicalize passed through from another agent's file — stays off disk.
fn canonical_to_cursor_entry(spec: &Value) -> Result<Value, AppCommandError> {
    let canonical = canonicalize_spec(spec, "Cursor write")?;
    let Some(obj) = canonical.as_object() else {
        return Ok(canonical);
    };
    let transport = obj.get("type").and_then(Value::as_str);
    let stdio = transport == Some("stdio");
    let mut out = Map::new();
    for (key, value) in obj {
        let base = matches!(
            key.as_str(),
            "command" | "args" | "env" | "cwd" | "url" | "headers"
        );
        if base || is_cursor_extension_field(key, value, stdio) {
            out.insert(key.clone(), value.clone());
        }
    }
    if transport == Some("sse") {
        out.insert("type".to_string(), Value::String("sse".to_string()));
    }
    Ok(Value::Object(out))
}

/// `spec`'s value for the Cursor field `key`, when it is one Cursor would take.
fn cursor_field<'a>(spec: &'a Value, key: &str) -> Option<&'a Value> {
    let stdio = spec.get("type").and_then(Value::as_str) == Some("stdio");
    spec.get(key)
        .filter(|value| is_cursor_extension_field(key, value, stdio))
}

fn upsert_cursor_server(id: &str, spec: &Value) -> Result<(), AppCommandError> {
    upsert_cursor_server_at(&cursor_mcp_json_path(), id, spec, None)
}

/// [`upsert_cursor_server`] for a save from the MCP editor, which knows the
/// spec the editor showed for the server before the user edited it.
fn upsert_cursor_server_edited(
    id: &str,
    spec: &Value,
    shown: &Value,
) -> Result<(), AppCommandError> {
    upsert_cursor_server_at(&cursor_mcp_json_path(), id, spec, Some(shown))
}

/// Write `spec` as Cursor's entry for `id`.
///
/// With `shown` (the spec the editor showed before the edit), a Cursor field
/// the save left as shown keeps the value Cursor's own entry has — its
/// absence included. The editor shows ONE spec per server, and for a server
/// another agent also holds that spec can carry its value instead of
/// Cursor's (see [`merge_cursor_extension_fields`]): writing it back would
/// hand Cursor the tool allowlist the user gave only to Kimi, or lose
/// Cursor's OAuth client to an OpenClaw `"oauth"` Cursor cannot read. A field
/// counts as left alone when what Cursor would make of it did not change, so
/// deleting that `"oauth"` leaves Cursor's client in place too. A field the
/// user did change is theirs, and is written.
///
/// Without `shown` the save did not come from the editor — a marketplace
/// install over a server Cursor already holds, say — so nothing in it is a
/// deletion: a field the spec does not set keeps Cursor's value, and
/// reinstalling a server does not cost it its OAuth client or CA bundle.
///
/// Either way, only an entry the Cursor reader lists counts as Cursor's own,
/// read the way the reader reads it: one it skips was never shown, so
/// nothing in it is carried over.
fn upsert_cursor_server_at(
    path: &Path,
    id: &str,
    spec: &Value,
    shown: Option<&Value>,
) -> Result<(), AppCommandError> {
    let mut root = read_json_file(path)?;
    if !root.is_object() {
        root = json!({});
    }

    let spec = canonicalize_spec(spec, "Cursor write")?;
    let mut entry = canonical_to_cursor_entry(&spec)?;
    let existing = root
        .get("mcpServers")
        .and_then(|servers| servers.get(id))
        .and_then(|existing| cursor_entry_to_canonical(existing, id).ok());
    let existing = existing.as_ref().and_then(Value::as_object);
    if let (Some(existing), Some(entry)) = (existing, entry.as_object_mut()) {
        let stdio = spec.get("type").and_then(Value::as_str) == Some("stdio");
        for key in CURSOR_EXTENSION_KEYS {
            let left_alone = match shown {
                Some(shown) => cursor_field(&spec, key) == cursor_field(shown, key),
                None => cursor_field(&spec, key).is_none(),
            };
            if !left_alone {
                continue;
            }
            match existing
                .get(*key)
                .filter(|value| is_cursor_extension_field(key, value, stdio))
            {
                Some(value) => {
                    entry.insert((*key).to_string(), value.clone());
                }
                None => {
                    entry.remove(*key);
                }
            }
        }
    }

    let obj = root.as_object_mut().ok_or_else(|| {
        mcp_configuration_invalid(format!("invalid JSON root in {}", path.display()))
    })?;
    if !obj.get("mcpServers").map(Value::is_object).unwrap_or(false) {
        obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
    }

    let map = obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            mcp_configuration_invalid(format!("invalid mcpServers in {}", path.display()))
        })?;
    map.insert(id.to_string(), entry);

    write_json_file(path, &root)
}

fn remove_cursor_server(id: &str) -> Result<bool, AppCommandError> {
    remove_cursor_server_at(&cursor_mcp_json_path(), id)
}

fn remove_cursor_server_at(path: &Path, id: &str) -> Result<bool, AppCommandError> {
    if !path.exists() {
        return Ok(false);
    }

    let mut root = read_json_file(path)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(false);
    };
    let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok(false);
    };

    // An entry the reader skips was never listed as Cursor's, so no edit made
    // in Heph Work can be about it — and the walk a same-named save runs to
    // remove the server from every agent it was not assigned to must leave
    // it alone.
    let representable = servers
        .get(id)
        .is_some_and(|spec| cursor_entry_to_canonical(spec, id).is_ok());
    if !representable {
        return Ok(false);
    }
    let removed = servers.remove(id).is_some();
    if removed {
        write_json_file(path, &root)?;
    }
    Ok(removed)
}
fn remove_server_for_app(app: McpAppType, id: &str) -> Result<bool, AppCommandError> {
    match app {
        McpAppType::ClaudeCode => remove_claude_server(id),
        McpAppType::Codex => remove_codex_server(id),
        McpAppType::OpenCode => remove_opencode_server(id),
        McpAppType::KimiCode => remove_kimi_code_server(id),
        McpAppType::Grok => remove_grok_server(id),
        McpAppType::Cursor => remove_cursor_server(id),
        McpAppType::DeepSeek => remove_deepseek_server(id),
        McpAppType::Antigravity => remove_antigravity_server(id),
        McpAppType::ZCode => remove_deepseek_server_at(&zcode_mcp_json_path(), id),
        McpAppType::MiniMaxCode => {
            remove_deepseek_server_at(&crate::acp::minimax_code::mcp_json_path(), id)
        }
    }
}

#[derive(Debug, Deserialize)]
struct OfficialServerResponse {
    server: OfficialServer,
    #[serde(default)]
    _meta: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct OfficialServer {
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "websiteUrl")]
    website_url: Option<String>,
    #[serde(default)]
    repository: Option<OfficialRepository>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    icons: Option<Vec<OfficialIcon>>,
    #[serde(default)]
    remotes: Option<Vec<OfficialTransport>>,
    #[serde(default)]
    packages: Option<Vec<OfficialPackage>>,
}

#[derive(Debug, Deserialize)]
struct OfficialRepository {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OfficialTransport {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_official_key_value_inputs")]
    headers: Option<Vec<OfficialKeyValueInput>>,
    #[serde(default, deserialize_with = "deserialize_official_key_value_inputs")]
    variables: Option<Vec<OfficialKeyValueInput>>,
}

#[derive(Debug, Deserialize)]
struct OfficialIcon {
    #[serde(default)]
    src: Option<String>,
    #[serde(default, rename = "mimeType")]
    _mime_type: Option<String>,
    #[serde(default)]
    _sizes: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct OfficialPackage {
    #[serde(default, rename = "registryType")]
    registry_type: String,
    identifier: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default, rename = "runtimeHint")]
    runtime_hint: Option<String>,
    #[serde(default, rename = "runtimeArguments")]
    runtime_arguments: Vec<OfficialArgument>,
    #[serde(default, rename = "packageArguments")]
    package_arguments: Vec<OfficialArgument>,
    #[serde(default, rename = "environmentVariables")]
    environment_variables: Vec<OfficialKeyValueInput>,
    transport: OfficialTransport,
}

#[derive(Debug, Deserialize)]
struct OfficialArgument {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default, rename = "isRequired")]
    is_required: Option<bool>,
    #[serde(default, rename = "isRepeated")]
    _is_repeated: Option<bool>,
    #[serde(default, rename = "valueHint")]
    value_hint: Option<String>,
    #[serde(default, deserialize_with = "deserialize_choices")]
    choices: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OfficialKeyValueInput {
    name: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default, rename = "isRequired")]
    is_required: Option<bool>,
    #[serde(default, rename = "isSecret")]
    is_secret: Option<bool>,
    #[serde(default, rename = "valueHint")]
    value_hint: Option<String>,
    #[serde(default, deserialize_with = "deserialize_choices")]
    choices: Vec<String>,
}

/// The values an input may take (`choices`), as text. Read leniently: a
/// number or a boolean is written as text, anything else is left out, and a
/// `choices` that is not a list is none — never a reason to drop the input.
fn choices_of(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.clone()),
                    Value::Number(number) => Some(number.to_string()),
                    Value::Bool(flag) => Some(flag.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn deserialize_choices<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<Value>::deserialize(deserializer)?;
    Ok(choices_of(raw.as_ref()))
}

fn deserialize_official_key_value_inputs<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<OfficialKeyValueInput>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<Value>::deserialize(deserializer)?;
    let Some(value) = raw else {
        return Ok(None);
    };

    if value.is_null() {
        return Ok(None);
    }

    let mut out = Vec::new();

    if let Some(items) = value.as_array() {
        for item in items {
            let Ok(parsed) = serde_json::from_value::<OfficialKeyValueInput>(item.clone()) else {
                continue;
            };
            out.push(parsed);
        }
        if out.is_empty() {
            return Ok(None);
        }
        return Ok(Some(out));
    }

    if let Some(map) = value.as_object() {
        for (key, item) in map {
            let name = key.trim().to_string();
            if name.is_empty() {
                continue;
            }

            let mut parsed = OfficialKeyValueInput {
                name,
                value: None,
                default: None,
                description: None,
                format: None,
                is_required: None,
                is_secret: None,
                value_hint: None,
                choices: Vec::new(),
            };

            if let Some(text) = item.as_str() {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    parsed.value = Some(trimmed.to_string());
                }
                out.push(parsed);
                continue;
            }

            if let Some(obj) = item.as_object() {
                parsed.value = obj
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                parsed.default = obj
                    .get("default")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                parsed.description = obj
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                parsed.format = obj
                    .get("format")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                parsed.is_required = obj.get("isRequired").and_then(Value::as_bool);
                parsed.is_secret = obj.get("isSecret").and_then(Value::as_bool);
                parsed.value_hint = obj
                    .get("valueHint")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                parsed.choices = choices_of(obj.get("choices"));
            }

            out.push(parsed);
        }
    }

    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

#[derive(Debug, Deserialize)]
struct SmitheryServerListResponse {
    #[serde(default)]
    servers: Vec<SmitheryServerSummary>,
}

#[derive(Debug, Deserialize)]
struct SmitheryServerSummary {
    #[serde(default)]
    _id: Option<String>,
    #[serde(rename = "qualifiedName")]
    qualified_name: String,
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default, rename = "iconUrl")]
    icon_url: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    remote: bool,
    #[serde(default)]
    verified: bool,
    #[serde(default, rename = "useCount")]
    use_count: Option<u64>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default, rename = "isDeployed")]
    is_deployed: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SmitheryServerDetail {
    #[serde(rename = "qualifiedName")]
    qualified_name: String,
    #[serde(rename = "displayName")]
    display_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default, rename = "iconUrl")]
    icon_url: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default, rename = "deploymentUrl")]
    deployment_url: Option<String>,
    #[serde(default)]
    remote: bool,
    #[serde(default)]
    verified: bool,
    #[serde(default, rename = "useCount")]
    use_count: Option<u64>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default, rename = "isDeployed")]
    is_deployed: Option<bool>,
    #[serde(default)]
    connections: Vec<SmitheryConnection>,
}

#[derive(Debug, Deserialize)]
struct SmitheryConnection {
    #[serde(default)]
    r#type: String,
    #[serde(default, rename = "deploymentUrl")]
    deployment_url: Option<String>,
    #[serde(default, rename = "configSchema")]
    config_schema: Option<Value>,
}

fn first_non_empty_icon_src(icons: Option<&[OfficialIcon]>) -> Option<String> {
    icons.and_then(|items| {
        items
            .iter()
            .filter_map(|icon| icon.src.as_deref())
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn transport_protocol(kind: &str) -> Option<String> {
    match normalize_mcp_type(kind)? {
        canonical @ ("stdio" | "http" | "sse") => Some(canonical.to_string()),
        _ => None,
    }
}

fn official_server_protocols(server: &OfficialServer) -> Vec<String> {
    let mut seen = BTreeSet::new();
    if let Some(remotes) = server.remotes.as_ref() {
        for remote in remotes {
            if let Some(protocol) = transport_protocol(&remote.r#type) {
                seen.insert(protocol);
            }
        }
    }
    if let Some(packages) = server.packages.as_ref() {
        for package in packages {
            if let Some(protocol) = transport_protocol(&package.transport.r#type) {
                seen.insert(protocol);
            }
        }
    }
    seen.into_iter().collect()
}

fn official_entry_to_item(entry: &OfficialServerResponse) -> McpMarketplaceItem {
    let server = &entry.server;
    let name = server
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| server.name.clone());

    let description = server
        .description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "No description".to_string());

    let homepage = server
        .website_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            server
                .repository
                .as_ref()
                .and_then(|repo| repo.url.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        });

    let remote = server
        .remotes
        .as_ref()
        .map(|items| !items.is_empty())
        .unwrap_or(false);

    let verified = entry
        ._meta
        .as_ref()
        .and_then(|meta| {
            meta.get("io.modelcontextprotocol.registry/official")
                .and_then(Value::as_object)
                .and_then(|official| official.get("status"))
                .and_then(Value::as_str)
        })
        .map(|status| status == "active")
        .unwrap_or(false);

    McpMarketplaceItem {
        provider_id: MARKETPLACE_OFFICIAL.to_string(),
        server_id: server.name.clone(),
        name,
        description,
        homepage,
        remote,
        verified,
        icon_url: first_non_empty_icon_src(server.icons.as_deref()),
        latest_version: server
            .version
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        protocols: official_server_protocols(server),
        owner: None,
        namespace: None,
        downloads: None,
        score: None,
        is_deployed: None,
    }
}

async fn search_official_registry(
    query: &str,
    limit: u32,
) -> Result<Vec<McpMarketplaceItem>, AppCommandError> {
    let client = marketplace_http_client()?;
    let trimmed = query.trim();

    let response = send_request_with_retry("failed to query official MCP registry", || {
        client
            .get("https://registry.modelcontextprotocol.io/v0.1/servers")
            .query(&[
                ("limit", limit.to_string()),
                ("version", "latest".to_string()),
            ])
            .query(&[("search", trimmed.to_string())])
    })
    .await?;

    if !response.status().is_success() {
        return Err(mcp_network(format!(
            "official MCP registry request failed: HTTP {}",
            response.status()
        )));
    }

    let payload =
        parse_json_value_response(response, "failed to parse official MCP registry response")
            .await?;

    let entries = payload
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            mcp_configuration_invalid(
                "failed to parse official MCP registry response: missing servers array",
            )
        })?;

    let mut out = Vec::new();
    for (index, raw_entry) in entries.iter().enumerate() {
        match serde_json::from_value::<OfficialServerResponse>(raw_entry.clone()) {
            Ok(item) => out.push(official_entry_to_item(&item)),
            Err(err) => {
                tracing::warn!(
                    "[MCP] skip invalid official registry server list entry at index={index}: {err}"
                );
            }
        }
    }

    Ok(out)
}

async fn fetch_official_server_detail(
    server_name: &str,
) -> Result<OfficialServerResponse, AppCommandError> {
    let encoded_name = urlencoding::encode(server_name);
    let url = format!(
        "https://registry.modelcontextprotocol.io/v0.1/servers/{encoded_name}/versions/latest"
    );

    let client = marketplace_http_client()?;
    let response = send_request_with_retry("failed to fetch official MCP server detail", || {
        client.get(url.clone())
    })
    .await?;

    if !response.status().is_success() {
        return Err(mcp_network(format!(
            "official MCP server detail request failed: HTTP {}",
            response.status()
        )));
    }

    parse_json_response::<OfficialServerResponse>(
        response,
        "failed to parse official MCP server detail",
    )
    .await
}

fn official_remote_option_id(index: usize, protocol: &str) -> String {
    format!("official:remote:{index}:{protocol}")
}

fn official_package_option_id(index: usize, protocol: &str) -> String {
    format!("official:package:{index}:{protocol}")
}

fn parse_official_option_id(option_id: &str) -> Option<(&str, usize)> {
    let mut parts = option_id.split(':');
    let provider = parts.next()?;
    let source = parts.next()?;
    let idx = parts.next()?.parse::<usize>().ok()?;
    if provider != "official" {
        return None;
    }
    Some((source, idx))
}

fn select_option_from_list<'a>(
    options: &'a [McpMarketplaceInstallOption],
    selection: &InstallSelection,
) -> Result<&'a McpMarketplaceInstallOption, AppCommandError> {
    if let Some(option_id) = selection.option_id.as_deref() {
        return options
            .iter()
            .find(|item| item.id == option_id)
            .ok_or_else(|| {
                mcp_not_found(format!("selected install option not found: {option_id}"))
            });
    }

    if let Some(protocol) = selection.protocol.as_deref() {
        let mut by_protocol = options
            .iter()
            .filter(|item| normalize_protocol_value(&item.protocol) == protocol);
        if let Some(first) = by_protocol.next() {
            let mut best = first;
            for next in by_protocol {
                if protocol_priority(&next.protocol) < protocol_priority(&best.protocol) {
                    best = next;
                }
            }
            return Ok(best);
        }
        return Err(mcp_not_found(format!(
            "no install option found for protocol '{protocol}'"
        )));
    }

    select_default_install_option(options)
        .ok_or_else(|| mcp_not_found("server does not provide installable options"))
}

fn key_looks_secret(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    lowered.contains("token")
        || lowered.contains("secret")
        || lowered.contains("password")
        || lowered.contains("api_key")
        || lowered.ends_with("key")
}

fn official_text_to_value(kind: &str, value: &str) -> Value {
    let trimmed = value.trim();
    match kind {
        "boolean" => Value::Bool(trimmed.eq_ignore_ascii_case("true")),
        "number" => trimmed
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(trimmed.to_string())),
        "integer" => trimmed
            .parse::<i64>()
            .ok()
            .map(|item| Value::Number(item.into()))
            .unwrap_or_else(|| Value::String(trimmed.to_string())),
        _ => Value::String(trimmed.to_string()),
    }
}

fn infer_parameter_kind(format: Option<&str>) -> String {
    match format.map(str::trim).unwrap_or("string") {
        "boolean" => "boolean".to_string(),
        "number" => "number".to_string(),
        "integer" => "integer".to_string(),
        "object" | "array" => "json".to_string(),
        _ => "string".to_string(),
    }
}

fn value_as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(raw) => Some(raw.to_string()),
        Value::Bool(raw) => Some(raw.to_string()),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).ok(),
        Value::Null => None,
    }
}

fn read_parameter_value_as_text(values: &Map<String, Value>, key: &str) -> Option<String> {
    values.get(key).and_then(value_as_text)
}

fn official_kv_default(item: &OfficialKeyValueInput) -> Option<String> {
    item.value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            item.default
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .filter(|value| !contains_unresolved_placeholder(value))
        .map(str::to_string)
}

/// Whether the server says this value must be given. One it calls optional is
/// left out when the user gives none — with or without a default, and also
/// when its value is a template (`Bearer {token}`), which is no default.
fn official_kv_is_required(item: &OfficialKeyValueInput) -> bool {
    item.is_required.unwrap_or(false)
}

/// Whether a value the server declares is to be treated as a secret: marked
/// so, or named like one.
fn official_kv_is_secret(item: &OfficialKeyValueInput) -> bool {
    item.is_secret.unwrap_or(false) || key_looks_secret(item.name.trim())
}

fn append_query_param(url: &str, key: &str, value: &str) -> String {
    let encoded_key = urlencoding::encode(key);
    let encoded_value = urlencoding::encode(value);
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}{encoded_key}={encoded_value}")
}

/// Whether `placeholder` occurs in the query (or fragment) of `url`.
fn placeholder_in_query(url: &str, placeholder: &str) -> bool {
    url.find(['?', '#'])
        .is_some_and(|query| url.match_indices(placeholder).any(|(at, _)| at > query))
}

fn secret_in_query_error(name: &str) -> AppCommandError {
    mcp_invalid_input(format!(
        "the secret '{name}' would have to go into the URL's query string"
    ))
    .with_i18n("errors.secretInQuery", mcp_i18n_params([("name", name)]))
}

fn apply_transport_variables(
    base_url: &str,
    variables: Option<&[OfficialKeyValueInput]>,
    values: &Map<String, Value>,
    enforce_required: bool,
) -> Result<String, AppCommandError> {
    let Some(items) = variables else {
        return Ok(base_url.to_string());
    };

    let mut url = base_url.to_string();
    for item in items {
        let key_name = item.name.trim();
        if key_name.is_empty() {
            continue;
        }
        let field_key = format!("variables.{key_name}");
        let value =
            read_parameter_value_as_text(values, &field_key).or_else(|| official_kv_default(item));
        if let Some(text) = value {
            let encoded = urlencoding::encode(&text);
            let brace = format!("{{{key_name}}}");
            let moustache = format!("{{{{{key_name}}}}}");
            // `{{name}}` holds `{name}`: the longer spelling is looked for
            // first, or its outer braces would be left behind.
            let placeholder = [moustache, brace]
                .into_iter()
                .find(|placeholder| url.contains(placeholder));
            // A secret goes where the template puts it, but never into the
            // query string, where proxies and logs keep it.
            let secret = official_kv_is_secret(item);
            match placeholder {
                Some(placeholder) if secret && placeholder_in_query(&url, &placeholder) => {
                    return Err(secret_in_query_error(key_name));
                }
                Some(placeholder) => url = url.replace(&placeholder, &encoded),
                None if secret => return Err(secret_in_query_error(key_name)),
                None => url = append_query_param(&url, key_name, &text),
            }
            continue;
        }
        if enforce_required && official_kv_is_required(item) {
            return Err(mcp_invalid_input(format!(
                "missing required variable '{key_name}'"
            )));
        }
    }
    Ok(url)
}

fn remote_spec_from_transport_with_values(
    transport: &OfficialTransport,
    values: &Map<String, Value>,
    enforce_required: bool,
) -> Result<Value, AppCommandError> {
    let kind = transport.r#type.trim();
    let canonical_type = match normalize_mcp_type(kind) {
        Some(value @ ("http" | "sse")) => value,
        _ => {
            return Err(
                mcp_invalid_input(format!("unsupported transport type '{kind}'")).with_i18n(
                    "errors.unsupportedTransportType",
                    mcp_i18n_params([("type", kind)]),
                ),
            )
        }
    };

    let base_url = transport
        .url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| mcp_invalid_input("remote transport missing URL"))?;

    let url = apply_transport_variables(
        base_url,
        transport.variables.as_deref(),
        values,
        enforce_required,
    )?;

    let mut spec = Map::new();
    spec.insert(
        "type".to_string(),
        Value::String(canonical_type.to_string()),
    );
    spec.insert("url".to_string(), Value::String(url));

    let mut headers = Map::new();
    if let Some(items) = transport.headers.as_deref() {
        for item in items {
            let key_name = item.name.trim();
            if key_name.is_empty() {
                continue;
            }
            let field_key = format!("headers.{key_name}");
            let value = read_parameter_value_as_text(values, &field_key)
                .or_else(|| official_kv_default(item));
            if let Some(text) = value {
                headers.insert(key_name.to_string(), Value::String(text));
                continue;
            }
            if enforce_required && official_kv_is_required(item) {
                return Err(mcp_invalid_input(format!(
                    "missing required header '{key_name}'"
                )));
            }
        }
    }
    if !headers.is_empty() {
        spec.insert("headers".to_string(), Value::Object(headers));
    }

    canonicalize_spec(&Value::Object(spec), "official transport")
}

fn official_remote_parameter_fields(
    transport: &OfficialTransport,
) -> Vec<McpMarketplaceInstallParameter> {
    let mut fields = Vec::new();
    if let Some(headers) = transport.headers.as_deref() {
        for item in headers {
            let key = item.name.trim();
            if key.is_empty() {
                continue;
            }
            let kind = infer_parameter_kind(item.format.as_deref());
            fields.push(McpMarketplaceInstallParameter {
                key: format!("headers.{key}"),
                label: key.to_string(),
                description: item
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                required: official_kv_is_required(item),
                secret: item.is_secret.unwrap_or(false) || key_looks_secret(key),
                kind: kind.clone(),
                default_value: official_kv_default(item)
                    .as_deref()
                    .map(|value| official_text_to_value(&kind, value)),
                placeholder: item
                    .value_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                enum_values: item.choices.clone(),
                location: Some("header".to_string()),
            });
        }
    }

    if let Some(variables) = transport.variables.as_deref() {
        for item in variables {
            let key = item.name.trim();
            if key.is_empty() {
                continue;
            }
            let kind = infer_parameter_kind(item.format.as_deref());
            fields.push(McpMarketplaceInstallParameter {
                key: format!("variables.{key}"),
                label: key.to_string(),
                description: item
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                required: official_kv_is_required(item),
                secret: item.is_secret.unwrap_or(false) || key_looks_secret(key),
                kind: kind.clone(),
                default_value: official_kv_default(item)
                    .as_deref()
                    .map(|value| official_text_to_value(&kind, value)),
                placeholder: item
                    .value_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                enum_values: item.choices.clone(),
                location: Some("query".to_string()),
            });
        }
    }

    fields
}

fn build_official_install_options(
    server: &OfficialServer,
) -> Result<Vec<McpMarketplaceInstallOption>, AppCommandError> {
    let mut options = Vec::new();

    if let Some(packages) = server.packages.as_ref() {
        for (index, package) in packages.iter().enumerate() {
            let Some(protocol) = transport_protocol(&package.transport.r#type) else {
                continue;
            };

            if protocol == "stdio" {
                match resolve_official_stdio_package(package) {
                    Ok(spec) => {
                        let runtime = package
                            .runtime_hint
                            .as_deref()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .unwrap_or("runtime");
                        options.push(McpMarketplaceInstallOption {
                            id: official_package_option_id(index, &protocol),
                            protocol: protocol.clone(),
                            label: format!("stdio ({runtime})"),
                            description: Some(format!("Run package {}", package.identifier)),
                            spec,
                            parameters: official_stdio_parameter_fields(package),
                        });
                    }
                    Err(err) => {
                        tracing::warn!("[MCP] skip invalid official stdio package: {err}");
                    }
                }
            } else if let Ok(spec) =
                remote_spec_from_transport_with_values(&package.transport, &Map::new(), false)
            {
                options.push(McpMarketplaceInstallOption {
                    id: official_package_option_id(index, &protocol),
                    protocol: protocol.clone(),
                    label: format!("{protocol} (package)"),
                    description: Some(format!("Remote package {}", package.identifier)),
                    spec,
                    parameters: official_remote_parameter_fields(&package.transport),
                });
            }
        }
    }

    if let Some(remotes) = server.remotes.as_ref() {
        for (index, transport) in remotes.iter().enumerate() {
            let Some(protocol) = transport_protocol(&transport.r#type) else {
                continue;
            };
            if let Ok(spec) = remote_spec_from_transport_with_values(transport, &Map::new(), false)
            {
                options.push(McpMarketplaceInstallOption {
                    id: official_remote_option_id(index, &protocol),
                    protocol: protocol.clone(),
                    label: format!("{protocol} (remote)"),
                    description: transport
                        .url
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string),
                    spec,
                    parameters: official_remote_parameter_fields(transport),
                });
            }
        }
    }

    if options.is_empty() {
        return Err(mcp_not_found(format!(
            "official MCP server '{}' does not expose an installable transport",
            server.name
        )));
    }

    Ok(options)
}

fn resolve_official_install_spec_with_selection(
    server: &OfficialServer,
    selection: &InstallSelection,
) -> Result<Value, AppCommandError> {
    let options = build_official_install_options(server)?;
    let selected = select_option_from_list(&options, selection)?;
    let values = &selection.parameter_values;

    if let Some((source, index)) = parse_official_option_id(&selected.id) {
        if source == "package" {
            let package = server
                .packages
                .as_ref()
                .and_then(|items| items.get(index))
                .ok_or_else(|| {
                    mcp_not_found(format!(
                        "selected package option index is out of range: {index}"
                    ))
                })?;
            if normalize_protocol_value(&selected.protocol) == "stdio" {
                return resolve_official_stdio_package_with_values(package, values, true);
            }
            return remote_spec_from_transport_with_values(&package.transport, values, true);
        }
        if source == "remote" {
            let remote = server
                .remotes
                .as_ref()
                .and_then(|items| items.get(index))
                .ok_or_else(|| {
                    mcp_not_found(format!(
                        "selected remote option index is out of range: {index}"
                    ))
                })?;
            return remote_spec_from_transport_with_values(remote, values, true);
        }
    }

    Err(mcp_invalid_input(format!(
        "unsupported official install option '{}'",
        selected.id
    )))
}

/// A Harness item's `server.json` (the registry's own format), read the way
/// the official registry's servers are, with every package's version
/// replaced by the one Harness pinned: `pin(registry_type, identifier)`.
/// A package `pin` has no version for keeps none — never the one the
/// server.json names, which may be `latest` or missing.
fn pinned_official_server(
    server: &Value,
    pin: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<OfficialServer, AppCommandError> {
    let mut parsed: OfficialServer = serde_json::from_value(server.clone())
        .map_err(|e| mcp_configuration_invalid(format!("not a registry server.json: {e}")))?;
    for package in parsed.packages.iter_mut().flatten() {
        package.version = pin(package.registry_type.trim(), package.identifier.trim());
    }
    Ok(parsed)
}

/// The install options of a Harness item's server.json, one per package and
/// per remote, with Harness's pinned versions (see `pinned_official_server`).
/// What may be installed from Harness is decided on top of these, in
/// `harness::mcp`.
pub(crate) fn harness_install_options(
    server: &Value,
    pin: &dyn Fn(&str, &str) -> Option<String>,
) -> Result<Vec<McpMarketplaceInstallOption>, AppCommandError> {
    build_official_install_options(&pinned_official_server(server, pin)?)
}

/// The definition the option `option_id` of a Harness item's server.json
/// makes with these parameter values (keys as the option's `parameters`
/// name them), as a canonical spec (`type`, `command`/`args`/`env` or
/// `url`/`headers`). Fails on a required value that is missing.
pub(crate) fn harness_install_spec(
    server: &Value,
    pin: &dyn Fn(&str, &str) -> Option<String>,
    option_id: &str,
    values: Map<String, Value>,
) -> Result<Value, AppCommandError> {
    let server = pinned_official_server(server, pin)?;
    let selection = InstallSelection {
        option_id: Some(option_id.to_string()),
        protocol: None,
        parameter_values: values,
    };
    resolve_official_install_spec_with_selection(&server, &selection)
}

fn package_identifier_with_version(package: &OfficialPackage, runtime: &str) -> String {
    let identifier = package.identifier.trim();
    if identifier.is_empty() {
        return String::new();
    }

    let version = package
        .version
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "latest");

    let Some(version) = version else {
        return identifier.to_string();
    };

    if runtime == "uvx" {
        if package.registry_type.trim() == "pypi" && !pypi_identifier_has_version(identifier) {
            return format!("{identifier}=={version}");
        }
        return identifier.to_string();
    }

    if runtime == "npx" {
        if npm_identifier_has_version(identifier) || identifier.starts_with("http") {
            return identifier.to_string();
        }
        return format!("{identifier}@{version}");
    }

    identifier.to_string()
}

/// Whether an npm package spec already names a version or a tag:
/// `name@1.2.3`, `@scope/name@1.2.3`, `name@latest`. The `@` a scope starts
/// with (`@scope/name`) is not one.
pub(crate) fn npm_identifier_has_version(identifier: &str) -> bool {
    let name = identifier.strip_prefix('@').unwrap_or(identifier);
    name.contains('@')
}

/// Whether a PyPI requirement already says which versions it takes:
/// `name==1.2`, `name>=1`, `name~=1.0`, `name!=2`, `name @ <url>`, or a
/// requirement with markers. Extras (`name[cli]`) are not a version.
pub(crate) fn pypi_identifier_has_version(identifier: &str) -> bool {
    identifier.contains(['=', '<', '>', '!', '~', '@', ' ', ';', ','])
}

fn argument_value(arg: &OfficialArgument) -> Option<String> {
    arg.value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            arg.default
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .filter(|value| !contains_unresolved_placeholder(value))
        .map(str::to_string)
}

fn argument_is_required(arg: &OfficialArgument) -> bool {
    arg.is_required.unwrap_or(false)
}

fn argument_kind(arg: &OfficialArgument) -> String {
    infer_parameter_kind(arg.format.as_deref())
}

fn argument_parameter_key(scope: &str, index: usize) -> String {
    format!("{scope}.{index}")
}

fn resolve_argument_value(
    arg: &OfficialArgument,
    scope: &str,
    index: usize,
    values: &Map<String, Value>,
) -> Option<String> {
    let key = argument_parameter_key(scope, index);
    read_parameter_value_as_text(values, &key).or_else(|| argument_value(arg))
}

fn append_argument_value(
    target: &mut Vec<String>,
    arg: &OfficialArgument,
    scope: &str,
    index: usize,
    values: &Map<String, Value>,
    enforce_required: bool,
) -> Result<(), AppCommandError> {
    let kind = arg.r#type.as_deref().map(str::trim).unwrap_or("positional");
    let resolved = resolve_argument_value(arg, scope, index, values);

    if kind == "named" {
        let Some(name) = arg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Ok(());
        };
        if let Some(value) = resolved {
            target.push(name.to_string());
            target.push(value);
            return Ok(());
        }
        if enforce_required && argument_is_required(arg) {
            return Err(mcp_invalid_input(format!(
                "missing required argument '{name}'"
            )));
        }
        return Ok(());
    }

    if let Some(value) = resolved {
        target.push(value);
        return Ok(());
    }
    if enforce_required && argument_is_required(arg) {
        let name = arg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("positional");
        return Err(mcp_invalid_input(format!(
            "missing required argument '{name}'"
        )));
    }
    Ok(())
}

fn official_stdio_parameter_fields(
    package: &OfficialPackage,
) -> Vec<McpMarketplaceInstallParameter> {
    let mut fields = Vec::new();

    for (index, arg) in package.runtime_arguments.iter().enumerate() {
        let kind = argument_kind(arg);
        let label = arg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("runtime arg {}", index + 1));
        fields.push(McpMarketplaceInstallParameter {
            key: argument_parameter_key("runtime_arguments", index),
            label,
            description: arg
                .description
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            required: argument_is_required(arg),
            secret: false,
            kind: kind.clone(),
            default_value: argument_value(arg)
                .as_deref()
                .map(|value| official_text_to_value(&kind, value)),
            placeholder: arg
                .value_hint
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            enum_values: arg.choices.clone(),
            location: Some("arg".to_string()),
        });
    }

    for (index, arg) in package.package_arguments.iter().enumerate() {
        let kind = argument_kind(arg);
        let label = arg
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("package arg {}", index + 1));
        fields.push(McpMarketplaceInstallParameter {
            key: argument_parameter_key("package_arguments", index),
            label,
            description: arg
                .description
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            required: argument_is_required(arg),
            secret: false,
            kind: kind.clone(),
            default_value: argument_value(arg)
                .as_deref()
                .map(|value| official_text_to_value(&kind, value)),
            placeholder: arg
                .value_hint
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            enum_values: arg.choices.clone(),
            location: Some("arg".to_string()),
        });
    }

    for item in &package.environment_variables {
        let key = item.name.trim();
        if key.is_empty() {
            continue;
        }
        let kind = infer_parameter_kind(item.format.as_deref());
        fields.push(McpMarketplaceInstallParameter {
            key: format!("env.{key}"),
            label: key.to_string(),
            description: item
                .description
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            required: official_kv_is_required(item),
            secret: item.is_secret.unwrap_or(false) || key_looks_secret(key),
            kind: kind.clone(),
            default_value: official_kv_default(item)
                .as_deref()
                .map(|value| official_text_to_value(&kind, value)),
            placeholder: item
                .value_hint
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            enum_values: item.choices.clone(),
            location: Some("env".to_string()),
        });
    }

    fields
}

fn resolve_official_stdio_package(package: &OfficialPackage) -> Result<Value, AppCommandError> {
    resolve_official_stdio_package_with_values(package, &Map::new(), false)
}

fn resolve_official_stdio_package_with_values(
    package: &OfficialPackage,
    values: &Map<String, Value>,
    enforce_required: bool,
) -> Result<Value, AppCommandError> {
    let runtime = package
        .runtime_hint
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| match package.registry_type.trim() {
            "npm" => Some("npx".to_string()),
            "pypi" => Some("uvx".to_string()),
            _ => None,
        })
        .ok_or_else(|| {
            mcp_configuration_invalid(format!(
                "official package '{}' missing runtime hint",
                package.identifier
            ))
        })?;

    let mut args = Vec::new();
    if runtime == "npx" {
        args.push("-y".to_string());
    }

    for (index, arg) in package.runtime_arguments.iter().enumerate() {
        append_argument_value(
            &mut args,
            arg,
            "runtime_arguments",
            index,
            values,
            enforce_required,
        )?;
    }

    let package_identifier = package_identifier_with_version(package, &runtime);
    if package_identifier.is_empty() {
        return Err(mcp_configuration_invalid(
            "official package identifier is empty",
        ));
    }
    args.push(package_identifier);

    for (index, arg) in package.package_arguments.iter().enumerate() {
        append_argument_value(
            &mut args,
            arg,
            "package_arguments",
            index,
            values,
            enforce_required,
        )?;
    }

    let mut env = Map::new();
    for item in &package.environment_variables {
        let key = item.name.trim();
        if key.is_empty() {
            continue;
        }
        let field_key = format!("env.{key}");
        let value =
            read_parameter_value_as_text(values, &field_key).or_else(|| official_kv_default(item));
        if let Some(value) = value {
            env.insert(key.to_string(), Value::String(value.to_string()));
            continue;
        }
        if enforce_required && official_kv_is_required(item) {
            return Err(mcp_invalid_input(format!(
                "missing required environment variable '{key}'"
            )));
        }
    }

    let mut spec = Map::new();
    spec.insert("type".to_string(), Value::String("stdio".to_string()));
    spec.insert("command".to_string(), Value::String(runtime));
    if !args.is_empty() {
        spec.insert(
            "args".to_string(),
            Value::Array(args.into_iter().map(Value::String).collect()),
        );
    }
    if !env.is_empty() {
        spec.insert("env".to_string(), Value::Object(env));
    }

    Ok(Value::Object(spec))
}

async fn search_smithery(
    query: &str,
    limit: u32,
) -> Result<Vec<McpMarketplaceItem>, AppCommandError> {
    let client = marketplace_http_client()?;
    let trimmed = query.trim();

    let response = send_request_with_retry("failed to query smithery marketplace", || {
        client
            .get("https://api.smithery.ai/servers")
            .query(&[("limit", limit.to_string()), ("q", trimmed.to_string())])
    })
    .await?;

    if !response.status().is_success() {
        return Err(mcp_network(format!(
            "smithery marketplace request failed: HTTP {}",
            response.status()
        )));
    }

    let payload = parse_json_response::<SmitheryServerListResponse>(
        response,
        "failed to parse smithery response",
    )
    .await?;

    Ok(payload
        .servers
        .into_iter()
        .map(|item| McpMarketplaceItem {
            provider_id: MARKETPLACE_SMITHERY.to_string(),
            server_id: item.qualified_name,
            name: item.display_name,
            description: item
                .description
                .unwrap_or_else(|| "No description".to_string()),
            homepage: item.homepage,
            remote: item.remote,
            verified: item.verified,
            icon_url: item
                .icon_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            latest_version: None,
            protocols: if item.remote {
                vec!["http".to_string()]
            } else {
                Vec::new()
            },
            owner: item
                .owner
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            namespace: item
                .namespace
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            downloads: item.use_count,
            score: item.score,
            is_deployed: item.is_deployed,
        })
        .collect())
}

async fn fetch_smithery_server_summary(
    server_id: &str,
) -> Result<SmitheryServerSummary, AppCommandError> {
    let client = marketplace_http_client()?;
    let response = send_request_with_retry("failed to fetch smithery server summary", || {
        client
            .get("https://api.smithery.ai/servers")
            .query(&[("limit", "30"), ("q", server_id)])
    })
    .await?;

    if !response.status().is_success() {
        return Err(mcp_network(format!(
            "smithery server summary request failed: HTTP {}",
            response.status()
        )));
    }

    let payload = parse_json_response::<SmitheryServerListResponse>(
        response,
        "failed to parse smithery server summary",
    )
    .await?;

    payload
        .servers
        .into_iter()
        .find(|item| item.qualified_name == server_id)
        .ok_or_else(|| mcp_not_found(format!("smithery server summary not found: {server_id}")))
}

async fn fetch_smithery_server_detail(
    server_id: &str,
) -> Result<SmitheryServerDetail, AppCommandError> {
    let url = format!("https://api.smithery.ai/servers/{server_id}");
    let client = marketplace_http_client()?;
    let response = send_request_with_retry("failed to fetch smithery server detail", || {
        client.get(url.clone())
    })
    .await?;

    if !response.status().is_success() {
        return Err(mcp_network(format!(
            "smithery server detail request failed: HTTP {}",
            response.status()
        )));
    }

    parse_json_response::<SmitheryServerDetail>(response, "failed to parse smithery server detail")
        .await
}

#[derive(Debug, Clone)]
struct SmitheryConfigField {
    key: String,
    description: Option<String>,
    required: bool,
    secret: bool,
    kind: String,
    default_value: Option<Value>,
    enum_values: Vec<String>,
    location: String,
}

fn smithery_option_id(index: usize, protocol: &str) -> String {
    format!("smithery:connection:{index}:{protocol}")
}

fn parse_smithery_option_id(option_id: &str) -> Option<usize> {
    let mut parts = option_id.split(':');
    let provider = parts.next()?;
    let source = parts.next()?;
    let idx = parts.next()?.parse::<usize>().ok()?;
    if provider != "smithery" || source != "connection" {
        return None;
    }
    Some(idx)
}

fn smithery_connection_protocol(connection: &SmitheryConnection) -> String {
    match normalize_mcp_type(&connection.r#type) {
        Some("sse") => "sse".to_string(),
        Some("http") => "http".to_string(),
        _ => "http".to_string(),
    }
}

fn smithery_connection_url(
    connection: &SmitheryConnection,
    fallback: Option<&str>,
) -> Option<String> {
    connection
        .deployment_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            fallback
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
}

fn smithery_property_kind(prop: &Map<String, Value>) -> String {
    if let Some(raw) = prop.get("type") {
        if let Some(typ) = raw.as_str() {
            return match typ.trim() {
                "boolean" => "boolean".to_string(),
                "number" => "number".to_string(),
                "integer" => "integer".to_string(),
                "object" | "array" => "json".to_string(),
                _ => "string".to_string(),
            };
        }
        if let Some(types) = raw.as_array() {
            for item in types {
                let Some(typ) = item.as_str() else {
                    continue;
                };
                if typ == "null" {
                    continue;
                }
                return match typ {
                    "boolean" => "boolean".to_string(),
                    "number" => "number".to_string(),
                    "integer" => "integer".to_string(),
                    "object" | "array" => "json".to_string(),
                    _ => "string".to_string(),
                };
            }
        }
    }
    "string".to_string()
}

fn smithery_field_location(key: &str, prop: &Map<String, Value>, secret: bool) -> String {
    let explicit = prop
        .get("x-from")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if explicit.eq_ignore_ascii_case("header") {
        return "header".to_string();
    }
    if explicit.eq_ignore_ascii_case("query") {
        return "query".to_string();
    }
    if secret || key_looks_secret(key) {
        return "header".to_string();
    }
    "query".to_string()
}

fn parse_smithery_config_fields(schema: Option<&Value>) -> Vec<SmitheryConfigField> {
    let Some(root) = schema.and_then(Value::as_object) else {
        return Vec::new();
    };
    let required = root
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let Some(properties) = root.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut fields = Vec::new();
    for (key, raw_prop) in properties {
        let Some(prop) = raw_prop.as_object() else {
            continue;
        };
        let kind = smithery_property_kind(prop);
        let secret = prop
            .get("writeOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || key_looks_secret(key);
        let location = smithery_field_location(key, prop, secret);
        let enum_values = prop
            .get("enum")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        fields.push(SmitheryConfigField {
            key: key.to_string(),
            description: prop
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            required: required.contains(key),
            secret,
            kind,
            default_value: prop.get("default").cloned(),
            enum_values,
            location,
        });
    }

    fields
}

fn smithery_parameter_fields(
    connection: &SmitheryConnection,
) -> Vec<McpMarketplaceInstallParameter> {
    parse_smithery_config_fields(connection.config_schema.as_ref())
        .into_iter()
        .map(|field| McpMarketplaceInstallParameter {
            key: field.key.clone(),
            label: field.key,
            description: field.description,
            required: field.required,
            secret: field.secret,
            kind: field.kind,
            default_value: field.default_value,
            placeholder: None,
            enum_values: field.enum_values,
            location: Some(field.location),
        })
        .collect()
}

fn smithery_header_value_to_text(value: &Value) -> Option<String> {
    value_as_text(value)
}

fn smithery_query_value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::Array(_) | Value::Object(_) => serde_json::to_string(value).ok(),
        _ => value_as_text(value),
    }
}

fn resolve_smithery_connection_spec_with_values(
    connection: &SmitheryConnection,
    fallback_url: Option<&str>,
    values: &Map<String, Value>,
    enforce_required: bool,
) -> Result<Value, AppCommandError> {
    let protocol = smithery_connection_protocol(connection);
    let url = smithery_connection_url(connection, fallback_url)
        .ok_or_else(|| mcp_configuration_invalid("smithery connection missing deployment URL"))?;

    let config_fields = parse_smithery_config_fields(connection.config_schema.as_ref());
    let mut next_url = url;
    let mut headers = Map::new();

    for field in config_fields {
        let mut value = values.get(&field.key).cloned();
        if value.is_none() {
            value = field.default_value.clone();
        }

        let Some(value) = value else {
            if enforce_required && field.required {
                return Err(mcp_invalid_input(format!(
                    "missing required configuration '{}'",
                    field.key
                )));
            }
            continue;
        };

        if field.location == "header" {
            if let Some(text) = smithery_header_value_to_text(&value) {
                headers.insert(field.key, Value::String(text));
            } else if enforce_required && field.required {
                return Err(mcp_invalid_input(format!(
                    "invalid configuration value '{}'",
                    field.key
                )));
            }
            continue;
        }

        if let Some(text) = smithery_query_value_to_text(&value) {
            next_url = append_query_param(&next_url, &field.key, &text);
        } else if enforce_required && field.required {
            return Err(mcp_invalid_input(format!(
                "invalid configuration value '{}'",
                field.key
            )));
        }
    }

    let mut spec = Map::new();
    spec.insert("type".to_string(), Value::String(protocol));
    spec.insert("url".to_string(), Value::String(next_url));
    if !headers.is_empty() {
        spec.insert("headers".to_string(), Value::Object(headers));
    }

    canonicalize_spec(&Value::Object(spec), "smithery install")
}

fn build_smithery_install_options(
    server: &SmitheryServerDetail,
) -> Result<Vec<McpMarketplaceInstallOption>, AppCommandError> {
    let mut options = Vec::new();
    for (index, connection) in server.connections.iter().enumerate() {
        let protocol = smithery_connection_protocol(connection);
        if let Ok(spec) = resolve_smithery_connection_spec_with_values(
            connection,
            server.deployment_url.as_deref(),
            &Map::new(),
            false,
        ) {
            options.push(McpMarketplaceInstallOption {
                id: smithery_option_id(index, &protocol),
                protocol: protocol.clone(),
                label: format!("{protocol} (connection {})", index + 1),
                description: connection
                    .deployment_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                spec,
                parameters: smithery_parameter_fields(connection),
            });
        }
    }

    if options.is_empty() {
        if let Some(fallback) = server
            .deployment_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let spec = canonicalize_spec(
                &json!({
                    "type": "http",
                    "url": fallback,
                }),
                "smithery fallback",
            )?;
            options.push(McpMarketplaceInstallOption {
                id: "smithery:fallback:http".to_string(),
                protocol: "http".to_string(),
                label: "http".to_string(),
                description: Some(fallback.to_string()),
                spec,
                parameters: Vec::new(),
            });
        }
    }

    if options.is_empty() {
        return Err(mcp_not_found(format!(
            "smithery server '{}' does not provide installable connection info",
            server.qualified_name
        )));
    }

    Ok(options)
}

fn resolve_smithery_install_spec_with_selection(
    server: &SmitheryServerDetail,
    selection: &InstallSelection,
) -> Result<Value, AppCommandError> {
    let options = build_smithery_install_options(server)?;
    let selected = select_option_from_list(&options, selection)?;

    if let Some(index) = parse_smithery_option_id(&selected.id) {
        let connection = server.connections.get(index).ok_or_else(|| {
            mcp_not_found(format!(
                "selected smithery connection is out of range: {index}"
            ))
        })?;
        return resolve_smithery_connection_spec_with_values(
            connection,
            server.deployment_url.as_deref(),
            &selection.parameter_values,
            true,
        );
    }

    canonicalize_spec(&selected.spec, "smithery selected option")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_claude_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([
            (
                "claude-only".to_string(),
                json!({"type": "stdio", "command": "claude-only"}),
            ),
            (
                "shared".to_string(),
                json!({"type": "stdio", "command": "claude-wins"}),
            ),
        ]))
    }

    fn test_antigravity_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([
            (
                "gemini-only".to_string(),
                json!({"type": "stdio", "command": "gemini-only"}),
            ),
            (
                "shared".to_string(),
                json!({"type": "stdio", "command": "gemini-loses"}),
            ),
        ]))
    }

    fn test_broken_antigravity_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Err(mcp_configuration_invalid("broken Antigravity fixture"))
    }





    #[test]
    fn best_effort_scan_keeps_valid_sources_around_a_failed_source() {
        let readers = [
            LocalMcpReader::new("Claude Code", McpAppType::ClaudeCode, test_claude_servers),
            LocalMcpReader::new(
                "Antigravity",
                McpAppType::Antigravity,
                test_broken_antigravity_servers,
            ),
            LocalMcpReader::new("Antigravity", McpAppType::Antigravity, test_antigravity_servers),
        ];

        let scan = scan_local_servers_from_readers(&readers);

        assert_eq!(
            scan.servers
                .iter()
                .map(|server| server.id.as_str())
                .collect::<Vec<_>>(),
            ["claude-only", "gemini-only", "shared"]
        );
        let shared = scan
            .servers
            .iter()
            .find(|server| server.id == "shared")
            .expect("shared server");
        assert_eq!(shared.spec["command"], "claude-wins");
        assert_eq!(shared.apps, [McpAppType::ClaudeCode, McpAppType::Antigravity]);

        // Dropping the source silently would leave the user staring at an
        // Antigravity column that is simply blank, with nothing to act on.
        assert_eq!(
            scan.warnings
                .iter()
                .map(|warning| warning.app)
                .collect::<Vec<_>>(),
            [McpAppType::Antigravity]
        );
    }

    #[test]
    fn a_failed_source_is_refused_by_the_write_guard() {
        let readers = [
            LocalMcpReader::new("Claude Code", McpAppType::ClaudeCode, test_claude_servers),
            LocalMcpReader::new(
                "Antigravity",
                McpAppType::Antigravity,
                test_broken_antigravity_servers,
            ),
            LocalMcpReader::new("Antigravity", McpAppType::Antigravity, test_antigravity_servers),
        ];

        // The list survives the broken source; a reassignment computed from that
        // same list must not, or Antigravity is dropped from the "keep it here"
        // set purely because Heph Work could not read it.
        let err = require_complete_scan(&scan_local_servers_from_readers(&readers))
            .expect_err("writers must stay fail-closed on a degraded scan");
        assert!(
            err.message.contains("Antigravity"),
            "the refusal has to name the file to go fix: {}",
            err.message
        );
    }

    #[test]
    fn empty_antigravity_file_reads_as_no_servers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp_config.json");
        std::fs::write(&path, "").expect("seed empty config");

        // Issue #632 verbatim: Antigravity touches this file into existence
        // before it ever writes a server, and a 0-byte config means "nothing
        // configured", not "corrupt". Treating it as a reader error deadlocks
        // the user — every writer starts by reading the file it is about to
        // change, so nothing can ever put content into it again.
        assert_eq!(
            read_antigravity_servers_at(&path).expect("empty config is not an error"),
            BTreeMap::new()
        );
    }


    #[test]
    fn normalize_mcp_type_canonical_pass_through() {
        assert_eq!(normalize_mcp_type("stdio"), Some("stdio"));
        assert_eq!(normalize_mcp_type("http"), Some("http"));
        assert_eq!(normalize_mcp_type("sse"), Some("sse"));
        assert_eq!(normalize_mcp_type("local"), Some("local"));
        assert_eq!(normalize_mcp_type("remote"), Some("remote"));
    }

    #[test]
    fn normalize_mcp_type_streamable_http_aliases_collapse_to_http() {
        for raw in [
            "streamable-http",
            "streamableHttp",
            "streamable_http",
            "Streamable HTTP",
            "STREAMABLE-HTTP",
            "  streamable-http  ",
            "streamable.http",
        ] {
            assert_eq!(normalize_mcp_type(raw), Some("http"), "input {raw:?}");
        }
    }

    #[test]
    fn normalize_mcp_type_rejects_unknown() {
        assert!(normalize_mcp_type("").is_none());
        assert!(normalize_mcp_type("   ").is_none());
        assert!(normalize_mcp_type("Foo").is_none());
        assert!(normalize_mcp_type("ws").is_none());
    }

    #[test]
    fn kimi_code_mcp_json_round_trips() {
        // Kimi reads `<KIMI_CODE_HOME>/mcp.json` (`mcpServers`) natively; verify
        // the read/upsert/remove cycle against an isolated path.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");

        // Missing file → no servers, and removing is a no-op.
        assert!(read_kimi_code_servers_at(&path)
            .expect("read missing")
            .is_empty());
        assert!(!remove_kimi_code_server_at(&path, "ctx7").expect("remove missing"));

        // Upsert a stdio server.
        let spec = json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "ctx7-mcp"],
        });
        upsert_kimi_code_server_at(&path, "ctx7", &spec).expect("upsert");

        // It round-trips, canonicalized, under `mcpServers`.
        let servers = read_kimi_code_servers_at(&path).expect("read back");
        assert_eq!(servers.len(), 1);
        let stored = servers.get("ctx7").expect("ctx7 present");
        assert_eq!(stored.get("type").and_then(Value::as_str), Some("stdio"));
        assert_eq!(stored.get("command").and_then(Value::as_str), Some("npx"));

        // On-disk shape is `{ "mcpServers": { "ctx7": { .. } } }`.
        let raw = std::fs::read_to_string(&path).expect("read file");
        let root: Value = serde_json::from_str(&raw).expect("parse json");
        assert!(root
            .get("mcpServers")
            .and_then(Value::as_object)
            .map(|m| m.contains_key("ctx7"))
            .unwrap_or(false));

        // Remove it; the file no longer lists it and a second remove is a no-op.
        assert!(remove_kimi_code_server_at(&path, "ctx7").expect("remove"));
        assert!(read_kimi_code_servers_at(&path)
            .expect("read after remove")
            .is_empty());
        assert!(!remove_kimi_code_server_at(&path, "ctx7").expect("remove again"));
    }

    #[test]
    fn cursor_mcp_json_round_trips_its_own_fields() {
        // Cursor reads `~/.cursor/mcp.json` natively. Re-saving what the
        // reader returned must leave every field Cursor models in place, and
        // write `type` only where it changes what Cursor does (SSE).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");

        assert!(read_cursor_servers_at(&path).expect("read missing").is_empty());
        assert!(!remove_cursor_server_at(&path, "ctx7").expect("remove missing"));

        let ctx7 = json!({
            "command": "npx",
            "args": ["-y", "ctx7-mcp"],
            "env": {"TOKEN": "t"},
            "envFile": "${workspaceFolder}/.env",
            "cwd": "/srv",
            "enabledTools": ["resolve", "get-docs"],
            "startupTimeoutSec": 90
        });
        let remote = json!({
            "type": "sse",
            "url": "https://mcp.example.com/sse",
            "headers": {"X-Team": "a"},
            "auth": {"CLIENT_ID": "${env:ID}", "CLIENT_SECRET": "s", "scopes": ["read"]},
            "tls": {"caBundle": "-----BEGIN CERTIFICATE-----\n…\n-----END CERTIFICATE-----"},
            "placement": "client",
            "enabledTools": []
        });
        let http = json!({"type": "http", "url": "https://mcp.example.com/mcp"});
        std::fs::write(
            &path,
            json!({"mcpServers": {"ctx7": ctx7, "remote": remote, "http": http}}).to_string(),
        )
        .expect("seed");

        let servers = read_cursor_servers_at(&path).expect("read");
        assert_eq!(servers["ctx7"]["type"], json!("stdio"));
        assert_eq!(
            servers["remote"]["type"],
            json!("sse"),
            "Cursor's `type: sse` is SSE"
        );
        assert_eq!(servers["http"]["type"], json!("http"));
        for (id, spec) in &servers {
            upsert_cursor_server_at(&path, id, spec, None).expect("re-save");
        }

        let root: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read file"))
            .expect("parse json");
        assert_eq!(root["mcpServers"]["ctx7"], ctx7, "no `type` for stdio");
        assert_eq!(root["mcpServers"]["remote"], remote);
        assert_eq!(
            root["mcpServers"]["http"],
            json!({"url": "https://mcp.example.com/mcp"}),
            "Cursor tries streamable HTTP by itself"
        );

        assert!(remove_cursor_server_at(&path, "ctx7").expect("remove"));
        assert!(remove_cursor_server_at(&path, "remote").expect("remove remote"));
        assert!(remove_cursor_server_at(&path, "http").expect("remove http"));
        assert!(read_cursor_servers_at(&path).expect("read after remove").is_empty());
    }

    // The transport is whichever branch of Cursor's union the entry lands in;
    // an entry that lands in neither falls back to shape, as before Cursor
    // had a `type` field.
    #[test]
    fn cursor_reader_classifies_entries_the_way_cursor_does() {
        let classify = |entry: Value| {
            cursor_entry_to_canonical(&entry, "srv").expect("canonical")["type"].clone()
        };
        // Stdio is tried first, so a `command` beats a `url`...
        assert_eq!(
            classify(json!({"command": "x", "url": "https://h/mcp"})),
            json!("stdio")
        );
        // ...unless `type` rules the stdio branch out.
        assert_eq!(
            classify(json!({"type": "sse", "command": "x", "url": "https://h/sse"})),
            json!("sse")
        );
        assert_eq!(
            classify(json!({"type": "http", "url": "https://h/mcp"})),
            json!("http")
        );
        assert_eq!(
            classify(json!({"type": "stdio", "command": "x"})),
            json!("stdio")
        );
        // A malformed stdio field fails the stdio branch, and an entry that
        // also has a `url` lands in the remote one.
        for (key, broken) in [
            ("args", json!(null)),
            ("env", json!({"TOKEN": 1})),
            ("envFile", json!(1)),
        ] {
            let mut entry = json!({"command": "node", "url": "https://h/mcp"});
            entry[key] = broken;
            assert_eq!(classify(entry), json!("http"), "{key}");
        }
        // Neither branch: Cursor rejects these, and shape decides. A field
        // both branches have fails both.
        for (key, broken) in [("type", json!(null)), ("enabledTools", json!("all"))] {
            let mut entry = json!({"command": "node", "url": "https://h/mcp"});
            entry[key] = broken;
            assert_eq!(classify(entry), json!("stdio"), "{key}");
        }
        assert_eq!(
            classify(json!({"type": "streamableHttp", "url": "https://h/mcp"})),
            json!("http")
        );
        assert_eq!(
            classify(json!({"type": "http", "command": "x"})),
            json!("stdio")
        );
    }

    // Cursor takes an entry with a `command` and a `url` as remote when a
    // stdio field is malformed, so Heph Work must too, or a save would rewrite it
    // as stdio and lose its URL, OAuth client and CA bundle.
    #[test]
    fn a_remote_entry_with_a_malformed_stdio_field_stays_remote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        let entry = json!({
            "command": "node", "args": null, "url": "https://h/mcp",
            "auth": {"CLIENT_ID": "id"}, "tls": {"caBundle": "PEM"}
        });
        std::fs::write(&path, json!({"mcpServers": {"api": entry}}).to_string()).expect("seed");
        let spec = read_cursor_servers_at(&path).expect("read")["api"].clone();
        assert_eq!(spec["type"], json!("http"));
        upsert_cursor_server_at(&path, "api", &spec, Some(&spec)).expect("save");
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(
            root["mcpServers"]["api"],
            json!({"url": "https://h/mcp", "auth": {"CLIENT_ID": "id"}, "tls": {"caBundle": "PEM"}})
        );
    }

    // Cursor validates the whole file at once, so a field it knows with the
    // wrong shape would cost every server in it. Such a value is dropped, as
    // is anything Cursor does not model.
    #[test]
    fn cursor_writer_drops_what_cursor_would_reject() {
        let write = |spec: Value| canonical_to_cursor_entry(&spec).expect("entry");

        let stdio = write(json!({
            "type": "stdio",
            "command": "npx",
            "envFile": 1,
            "startupTimeoutSec": 0,
            "enabledTools": ["ok", 2],
            "placement": "client",
            "disabled": true
        }));
        assert_eq!(stdio, json!({"command": "npx"}));

        let remote = write(json!({
            "type": "http",
            "url": "https://h/mcp",
            "auth": "oauth",
            "tls": {"caBundle": "PEM", "verify": false},
            "placement": "edge",
            "envFile": ".env",
            "startupTimeoutSec": 30
        }));
        assert_eq!(remote, json!({"url": "https://h/mcp"}));

        let auth = |auth: Value| is_cursor_extension_field("auth", &auth, false);
        assert!(auth(json!({"CLIENT_ID": "id"})));
        assert!(
            auth(json!({"CLIENT_ID": "id", "extra": 1})),
            "Cursor drops other keys"
        );
        assert!(!auth(json!({"CLIENT_SECRET": "s"})));
        assert!(!auth(json!({"CLIENT_ID": "id", "CLIENT_SECRET": null})));
        assert!(!auth(json!({"CLIENT_ID": "id", "scopes": "read"})));
        assert!(!is_cursor_extension_field(
            "auth",
            &json!({"CLIENT_ID": "id"}),
            true
        ));

        // The CA bundle is measured the way JavaScript trims and counts it.
        let tls = |pem: String| is_cursor_extension_field("tls", &json!({"caBundle": pem}), false);
        assert!(tls("PEM".to_string()));
        assert!(!tls(" \n\t".to_string()));
        assert!(!tls("\u{feff}".to_string()), "JS trims a BOM");
        assert!(tls("\u{85}".to_string()), "JS keeps NEL");
        assert!(tls(format!("  {}  ", "a".repeat(131_072))));
        assert!(!tls("a".repeat(131_073)));
        assert!(!tls("😀".repeat(65_537)), "two UTF-16 units each");
    }





    fn test_claude_holds_cursor_server() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([(
            "docs".to_string(),
            json!({"type": "stdio", "command": "npx", "args": ["docs"]}),
        )]))
    }

    fn test_cursor_servers() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([(
            "docs".to_string(),
            json!({"type": "stdio", "command": "npx", "args": ["docs"], "envFile": ".env"}),
        )]))
    }

    #[test]
    fn cursor_fields_survive_a_scan_another_agent_won() {
        let readers = [
            LocalMcpReader::new(
                "Claude Code",
                McpAppType::ClaudeCode,
                test_claude_holds_cursor_server,
            ),
            LocalMcpReader::new("Cursor", McpAppType::Cursor, test_cursor_servers),
        ];
        let scan = scan_local_servers_from_readers(&readers);
        assert_eq!(scan.servers.len(), 1);
        assert_eq!(scan.servers[0].spec["envFile"], json!(".env"));
        assert_eq!(
            scan.servers[0].apps,
            [McpAppType::ClaudeCode, McpAppType::Cursor]
        );
    }

    // The editor shows one spec per server, and for a server Kimi or OpenClaw
    // also holds it can show their value for a field Cursor has too. Saving
    // an unrelated edit must not write that into Cursor. A field the user did
    // change is written.
    #[test]
    fn a_save_keeps_cursors_own_value_for_every_field_it_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            json!({"mcpServers": {
                "fs": {
                    "command": "npx", "args": ["fs-v1"],
                    "envFile": ".env", "enabledTools": ["read"]
                },
                "api": {"url": "https://h/mcp", "auth": {"CLIENT_ID": "id"}}
            }})
            .to_string(),
        )
        .expect("seed");
        let read = |id: &str| -> Value {
            serde_json::from_str::<Value>(&std::fs::read_to_string(&path).expect("read"))
                .expect("parse")["mcpServers"][id]
                .clone()
        };

        // What the editor showed: Kimi's `enabledTools`, which won the scan.
        let shown = json!({
            "type": "stdio", "command": "npx", "args": ["fs-v1"],
            "envFile": ".env", "enabledTools": ["write"]
        });
        let mut edited = shown.clone();
        edited["args"] = json!(["fs-v2"]);
        upsert_cursor_server_at(&path, "fs", &edited, Some(&shown)).expect("save");
        assert_eq!(
            read("fs"),
            json!({
                "command": "npx", "args": ["fs-v2"],
                "envFile": ".env", "enabledTools": ["read"]
            })
        );

        // The user narrows the allowlist and deletes `envFile`: both land.
        let mut edited = shown.clone();
        edited["enabledTools"] = json!(["read", "list"]);
        edited.as_object_mut().expect("object").remove("envFile");
        upsert_cursor_server_at(&path, "fs", &edited, Some(&shown)).expect("save");
        assert_eq!(
            read("fs"),
            json!({"command": "npx", "args": ["fs-v1"], "enabledTools": ["read", "list"]})
        );

        // OpenClaw's `auth: "oauth"` was shown. Changing something else, or
        // deleting that string, changes nothing Cursor reads: its client stays.
        let shown = json!({"type": "http", "url": "https://h/mcp", "auth": "oauth"});
        let mut edited = shown.clone();
        edited["headers"] = json!({"X-Team": "a"});
        upsert_cursor_server_at(&path, "api", &edited, Some(&shown)).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "id"}));
        let mut edited = shown.clone();
        edited.as_object_mut().expect("object").remove("auth");
        upsert_cursor_server_at(&path, "api", &edited, Some(&shown)).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "id"}));
        // Putting a Cursor client there is a change Cursor reads.
        let mut edited = shown.clone();
        edited["auth"] = json!({"CLIENT_ID": "new"});
        upsert_cursor_server_at(&path, "api", &edited, Some(&shown)).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "new"}));

        // pi's `auth` names a provider and may carry a `CLIENT_ID` as well.
        // Cursor would accept it, but it is pi's: editing or deleting it in
        // the editor touches no Cursor setting.
        let shown = json!({
            "type": "http", "url": "https://h/mcp",
            "auth": {"provider": "openai", "CLIENT_ID": "pi-id"}
        });
        let mut edited = shown.clone();
        edited["auth"]["provider"] = json!("anthropic");
        upsert_cursor_server_at(&path, "api", &edited, Some(&shown)).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "new"}));
        let mut edited = shown.clone();
        edited.as_object_mut().expect("object").remove("auth");
        upsert_cursor_server_at(&path, "api", &edited, Some(&shown)).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "new"}));

        // Without a shown spec the save is not an edit — a marketplace
        // reinstall, say. Nothing it leaves out is a deletion, so Cursor keeps
        // its own value for every field the spec does not set (pi's `auth` and
        // an `"oauth"` set nothing Cursor reads); one the spec does set wins.
        let reinstall = json!({"type": "http", "url": "https://h/v2/mcp"});
        upsert_cursor_server_at(&path, "api", &reinstall, None).expect("save");
        assert_eq!(
            read("api"),
            json!({"url": "https://h/v2/mcp", "auth": {"CLIENT_ID": "new"}})
        );
        let flagged = json!({"type": "http", "url": "https://h/mcp", "auth": "oauth"});
        for spec in [&shown, &flagged] {
            upsert_cursor_server_at(&path, "api", spec, None).expect("save");
            assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "new"}));
        }
        let mut with_client = reinstall.clone();
        with_client["auth"] = json!({"CLIENT_ID": "installed"});
        upsert_cursor_server_at(&path, "api", &with_client, None).expect("save");
        assert_eq!(read("api")["auth"], json!({"CLIENT_ID": "installed"}));
        // A stdio-only field is not carried onto a server reinstalled as
        // remote; one both transports have is.
        let stdio = json!({"type": "stdio", "command": "npx", "envFile": ".env"});
        upsert_cursor_server_at(&path, "fs", &stdio, None).expect("save");
        assert_eq!(
            read("fs"),
            json!({"command": "npx", "envFile": ".env", "enabledTools": ["read", "list"]})
        );
        upsert_cursor_server_at(&path, "fs", &reinstall, None).expect("save");
        assert_eq!(
            read("fs"),
            json!({"url": "https://h/v2/mcp", "enabledTools": ["read", "list"]})
        );
    }


    // Only an entry the Cursor reader lists is Cursor's own. One it skips (here:
    // no command or url) was never shown, so a save must not borrow from it,
    // and the remove walk of a same-named save must leave it alone.
    #[test]
    fn a_cursor_entry_the_reader_skips_is_neither_borrowed_from_nor_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            json!({"mcpServers": {"fs": {"envFile": ".env", "enabledTools": ["read"]}}})
                .to_string(),
        )
        .expect("seed");
        assert!(read_cursor_servers_at(&path).expect("read").is_empty());

        assert!(!remove_cursor_server_at(&path, "fs").expect("remove"));
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(root["mcpServers"]["fs"]["envFile"], json!(".env"));

        let shown = json!({"type": "stdio", "command": "npx"});
        upsert_cursor_server_at(&path, "fs", &shown, Some(&shown)).expect("save");
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(root["mcpServers"]["fs"], json!({"command": "npx"}));
    }


    #[test]
    fn cursor_extension_keys_and_their_validator_stay_in_step() {
        // The merge clears every listed key before refilling it from Cursor's
        // copy, so a key the validator does not know would be erased for good.
        for key in CURSOR_EXTENSION_KEYS {
            let (value, stdio) = match *key {
                "envFile" => (json!(".env"), true),
                "startupTimeoutSec" => (json!(30), true),
                "auth" => (json!({"CLIENT_ID": "id"}), false),
                "tls" => (json!({"caBundle": "PEM"}), false),
                "placement" => (json!("server"), false),
                "enabledTools" => (json!(["a"]), true),
                other => panic!("{other:?} was listed with no sample value here"),
            };
            assert!(
                is_cursor_extension_field(key, &value, stdio),
                "{key} is listed but its validator rejects a well-formed value"
            );
        }
    }

    #[test]
    fn deepseek_mcp_json_round_trips_the_canonical_spec() {
        // `$DSH_HOME/mcp.json` is Heph Work's OWN store (deepseek-acp reads no MCP
        // file; the wire is the delivery path), so unlike every other agent it
        // keeps the canonical spec verbatim — `type` included. Round-tripping
        // it unchanged is what lets `load_mcp_servers_for_agent` map the entry
        // to the ACP schema without a second guess at the transport.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");

        assert!(read_deepseek_servers_at(&path)
            .expect("read missing")
            .is_empty());
        assert!(!remove_deepseek_server_at(&path, "ctx7").expect("remove missing"));

        upsert_deepseek_server_at(
            &path,
            "ctx7",
            &json!({
                "type": "stdio",
                "command": "npx",
                "args": ["-y", "ctx7-mcp"],
                "env": { "TOKEN": "t" },
            }),
        )
        .expect("upsert");
        // A url-only entry canonicalizes to streamable HTTP — the one remote
        // transport the bridge mounts.
        upsert_deepseek_server_at(
            &path,
            "remote",
            &json!({ "url": "https://mcp.example.com/mcp" }),
        )
        .expect("upsert remote");

        let servers = read_deepseek_servers_at(&path).expect("read back");
        assert_eq!(
            servers
                .get("ctx7")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str),
            Some("stdio")
        );
        assert_eq!(
            servers
                .get("ctx7")
                .and_then(|s| s.get("command"))
                .and_then(Value::as_str),
            Some("npx")
        );
        assert_eq!(
            servers
                .get("remote")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str),
            Some("http")
        );
        // The type IS persisted here (no foreign schema to strip it for).
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read file"))
                .expect("parse json");
        assert_eq!(
            root.pointer("/mcpServers/ctx7/type").and_then(Value::as_str),
            Some("stdio")
        );

        // SSE is rejected for DeepSeek the same way it is for Codex: the
        // bridge fails `session/new` on an unsupported transport rather than
        // skipping the entry, so it must never be assigned in the first place.
        let sse = json!({ "type": "sse", "url": "https://mcp.example.com/sse" });
        assert!(!app_can_host_spec(McpAppType::DeepSeek, &sse));
        assert!(app_can_host_spec(
            McpAppType::DeepSeek,
            &json!({ "type": "http", "url": "https://mcp.example.com/mcp" })
        ));

        assert!(remove_deepseek_server_at(&path, "ctx7").expect("remove"));
        assert!(remove_deepseek_server_at(&path, "remote").expect("remove remote"));
        assert!(read_deepseek_servers_at(&path)
            .expect("read after remove")
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn deepseek_mcp_store_is_not_world_readable() {
        use std::os::unix::fs::PermissionsExt as _;

        // Heph Work CREATES this file (no other agent's store works that way), and
        // a stdio entry's `env` carries the server's token — so a fresh file
        // must not inherit the umask's `0644`.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("mcp.json");
        upsert_deepseek_server_at(
            &path,
            "ctx7",
            &json!({ "command": "npx", "env": { "TOKEN": "super-secret" } }),
        )
        .expect("upsert");

        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o077, 0, "fresh store must be owner-only, got {mode:o}");
        let parent_mode = std::fs::metadata(path.parent().expect("parent"))
            .expect("stat parent")
            .permissions()
            .mode();
        assert_eq!(
            parent_mode & 0o077,
            0,
            "created parent must be owner-only, got {parent_mode:o}"
        );

        // An existing world-readable file (older build, hand-edited) is
        // repaired on the next write; a group-shared `0640` is left alone.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        upsert_deepseek_server_at(&path, "ctx7", &json!({ "command": "npx" })).expect("re-upsert");
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o007,
            0,
            "world bits must be cleared"
        );

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod 640");
        upsert_deepseek_server_at(&path, "ctx7", &json!({ "command": "npx" })).expect("re-upsert 2");
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777,
            0o640,
            "a deliberate group-shared mode is preserved"
        );
    }

    #[test]
    fn antigravity_mcp_config_handles_both_document_shapes() {
        // `mcp_servers.py::parse_mcp_config_file` does
        // `servers_dict = data.get("mcpServers", data)` — a BARE top-level map
        // is a first-class shape, and the fallback is winner-take-all. So
        // adding an `mcpServers` wrapper next to bare entries would unmount
        // every one of them. They have to be migrated INTO the wrapper.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp_config.json");

        // A user's existing BARE document.
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "ctx7": { "command": "npx", "args": ["-y", "ctx7"] },
                "remote": { "url": "https://example.test/mcp" }
            }))
            .unwrap(),
        )
        .expect("seed bare config");

        // Both bare entries are visible before any write.
        let seen = read_antigravity_servers_at(&path).expect("read bare");
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen.contains_key("ctx7") && seen.contains_key("remote"));

        upsert_antigravity_server_at(&path, "added", &json!({ "command": "added-bin" }))
            .expect("upsert");

        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).expect("parse");
        let servers = root
            .get("mcpServers")
            .and_then(Value::as_object)
            .expect("wrapper created");
        // The two pre-existing servers moved INTO the wrapper — the agent still
        // sees exactly the set it saw before, plus the new one.
        for id in ["ctx7", "remote", "added"] {
            assert!(servers.contains_key(id), "{id} lost: {root}");
        }
        assert!(
            root.as_object().unwrap().len() == 1,
            "nothing may be left stranded at the root: {root}"
        );

        // Removal reaches a migrated entry too.
        assert!(remove_antigravity_server_at(&path, "ctx7").expect("remove"));
        let after = read_antigravity_servers_at(&path).expect("read back");
        assert!(!after.contains_key("ctx7"));
        assert_eq!(after.len(), 2);

        // A MALFORMED `mcpServers` is not something to migrate around. The
        // loader hands that value to its `isinstance` check and rejects the
        // WHOLE file — it does NOT fall back to the root — so Heph Work must
        // report no servers, and must refuse to edit rather than delete a key
        // whose meaning it cannot read.
        let malformed = dir.path().join("malformed.json");
        let original = r#"{"mcpServers":"sentinel","legacy":{"command":"legacy-bin"}}"#;
        std::fs::write(&malformed, original).expect("seed malformed");

        let seen = read_antigravity_servers_at(&malformed).expect("read malformed");
        assert!(
            seen.is_empty(),
            "the agent sees nothing here, so neither may Heph Work: {seen:?}"
        );
        assert!(
            upsert_antigravity_server_at(&malformed, "x", &json!({ "command": "x" })).is_err(),
            "editing must refuse rather than drop `mcpServers`"
        );
        assert!(!remove_antigravity_server_at(&malformed, "legacy").expect("remove is a no-op"));
        assert_eq!(
            std::fs::read_to_string(&malformed).unwrap(),
            original,
            "the file must be byte-identical after a refused edit"
        );

        // The preflight the multi-app commands run before touching ANY agent
        // must agree exactly with what the writer will accept — otherwise a
        // save either aborts for nothing, or gets halfway through and then
        // discovers it cannot finish.
        for (doc, blocks) in [
            (json!({ "mcpServers": "sentinel" }), true),
            (json!({ "mcpServers": ["a"] }), true),
            (json!({ "mcpServers": { "a": { "command": "a" } } }), false),
            (json!({ "bare": { "command": "b" } }), false),
            (json!({}), false),
        ] {
            assert_eq!(
                antigravity_config_blocks_edit(&doc),
                blocks,
                "preflight disagrees about {doc}"
            );
            let mut editable = doc.clone();
            assert_eq!(
                antigravity_servers_object(&mut editable).is_err(),
                blocks,
                "writer disagrees with the preflight about {doc}"
            );
        }

        // A refused preflight must mean ZERO mutations, not a walk that stops
        // partway. `mcp_upsert_local_server` removes the server from every
        // non-target agent inside that walk, so a late failure would strip it
        // from all of them and add it nowhere.
        let mut mutated = false;
        let refused = with_preflight(
            || Err(mcp_configuration_invalid("nope")),
            || {
                mutated = true;
                Ok(())
            },
        );
        assert!(refused.is_err());
        assert!(
            !mutated,
            "a refused preflight must not have run a single mutation"
        );

        // The approving direction still runs it, so the guard is not simply
        // blocking everything.
        let mut ran = false;
        with_preflight(
            || Ok(()),
            || {
                ran = true;
                Ok(())
            },
        )
        .expect("an approving preflight lets the mutation through");
        assert!(ran);

        // An agent that is not a target is never preflighted — a malformed
        // Antigravity config must not block a save that never mentions it.
        let mut other_ran = false;
        with_upsert_preflight(&BTreeSet::from([McpAppType::ClaudeCode]), || {
            other_ran = true;
            Ok(())
        })
        .expect("an untargeted Antigravity cannot block another agent's save");
        assert!(other_ran);

        // And the already-wrapped shape keeps working, foreign keys intact.
        let wrapped = dir.path().join("wrapped.json");
        std::fs::write(
            &wrapped,
            serde_json::to_string_pretty(&json!({
                "mcpServers": { "a": { "command": "a-bin" } },
                "someOtherKey": { "kept": true }
            }))
            .unwrap(),
        )
        .expect("seed wrapped");
        upsert_antigravity_server_at(&wrapped, "b", &json!({ "command": "b-bin" }))
            .expect("upsert wrapped");
        let root: Value =
            serde_json::from_str(&std::fs::read_to_string(&wrapped).unwrap()).expect("parse");
        assert_eq!(root["someOtherKey"]["kept"], true);
        assert!(root["mcpServers"].get("a").is_some());
        assert!(root["mcpServers"].get("b").is_some());
    }



    fn test_one_readable_server() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([(
            "ctx7".to_string(),
            json!({ "command": "npx" }),
        )]))
    }

    fn test_parse_failure() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Err(mcp_configuration_invalid(
            "invalid JSON at /x/mcp_config.json: boom",
        ))
    }

    fn test_io_failure() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Err(AppCommandError::io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "permission denied (os error 13)",
        )))
    }

    fn test_late_server() -> Result<BTreeMap<String, Value>, AppCommandError> {
        Ok(BTreeMap::from([(
            "later".to_string(),
            json!({ "command": "later-bin" }),
        )]))
    }

    #[test]
    fn one_unreadable_source_warns_instead_of_emptying_the_scan() {
        // Issue #632: `scan_local_servers` read every agent behind a fail-fast
        // `?`, so a single broken config hid EVERY agent's servers behind one
        // "load failed" banner. A bad source must degrade to a warning.
        let scan = scan_local_servers_from_readers(&[
            LocalMcpReader::new("Claude Code", McpAppType::ClaudeCode, test_one_readable_server),
            LocalMcpReader::new("Antigravity", McpAppType::Antigravity, test_parse_failure),
            LocalMcpReader::new("Cursor", McpAppType::Cursor, test_io_failure),
            LocalMcpReader::new("Codex", McpAppType::Codex, test_late_server),
        ]);

        // Readable sources on BOTH sides of the failures still land.
        assert_eq!(
            scan.servers
                .iter()
                .map(|server| server.id.as_str())
                .collect::<Vec<_>>(),
            ["ctx7", "later"]
        );
        assert_eq!(
            scan.warnings
                .iter()
                .map(|warning| warning.app)
                .collect::<Vec<_>>(),
            [McpAppType::Antigravity, McpAppType::Cursor]
        );

        // The reader's own message names the offending file, so the user can go
        // fix it rather than just seeing that agent's servers go missing.
        assert!(
            scan.warnings[0].message.contains("/x/mcp_config.json"),
            "{:?}",
            scan.warnings[0].message
        );

        // An I/O failure carries its specifics in `detail` rather than in
        // `message`, so the warning has to fold both in or it reads as a bare
        // "Permission denied" with nothing to act on.
        assert!(
            scan.warnings[1].message.contains("os error 13"),
            "{:?}",
            scan.warnings[1].message
        );
    }


    #[test]
    fn the_write_guard_accepts_a_clean_scan_and_refuses_a_degraded_one() {
        // Reading past an unreadable source is the whole point of #632. WRITING
        // past one is not: the app list a save is handed comes from the scan,
        // and every agent missing from it gets the server removed — so an agent
        // that is missing only because its file could not be read would be
        // stripped without the user ever unchecking it.
        //
        // This covers the guard itself. That the two write commands actually
        // CALL it before their first write is asserted by
        // `a_failed_source_is_refused_by_the_write_guard` plus the call sites.
        let clean = LocalMcpScan {
            servers: vec![LocalMcpServer {
                id: "ctx7".to_string(),
                spec: json!({ "command": "npx" }),
                apps: vec![McpAppType::ClaudeCode],
            }],
            warnings: Vec::new(),
        };
        require_complete_scan(&clean).expect("a complete scan may be written from");

        let degraded = LocalMcpScan {
            warnings: vec![LocalMcpSourceWarning {
                app: McpAppType::Antigravity,
                message: "invalid JSON at /x/mcp_config.json: boom".to_string(),
            }],
            ..clean
        };
        let err = require_complete_scan(&degraded).expect_err("a degraded scan may not");
        // The refusal has to name the file, or the user cannot clear the block.
        assert!(
            err.message.contains("Antigravity") && err.message.contains("/x/mcp_config.json"),
            "{:?}",
            err.message
        );
    }







    #[test]
    fn all_mcp_apps_is_exhaustive() {
        // `ALL_MCP_APPS` drives BOTH write paths' "and no others" semantics:
        // `mcp_upsert_local_server` removes the server from every app it lists
        // but was not handed, and `mcp_remove_server`'s `apps: None` branch
        // deletes it from every app it lists. An app missing from it fails
        // SILENTLY — the stale entry stays on disk and the very next scan
        // reports it as a live assignment, so an "uninstalled" server reappears
        // on refresh. Nothing else catches that: the per-app dispatchers are
        // exhaustive `match`es, but a constant is just data.
        //
        // The `match` below is the guard. It has no `_` arm, so adding a
        // variant to `McpAppType` stops COMPILING here until whoever added it
        // decides — deliberately — whether the write paths must reach it.
        for app in ALL_MCP_APPS {
            match app {
                McpAppType::ClaudeCode
                | McpAppType::Codex
                | McpAppType::OpenCode





                | McpAppType::KimiCode
                | McpAppType::Grok
                | McpAppType::Cursor
                | McpAppType::DeepSeek

                | McpAppType::Antigravity


                | McpAppType::ZCode


                | McpAppType::MiniMaxCode => {}
            }
        }

        // No duplicates: `mcp_upsert_local_server` walks this list once per app,
        // so a repeat would upsert (or remove) the same file twice per save.
        let unique = ALL_MCP_APPS.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(
            unique.len(),
            ALL_MCP_APPS.len(),
            "ALL_MCP_APPS must not repeat an app"
        );

        // Every app the scan can ATTRIBUTE a server to must also be one the
        // write paths can reach; otherwise the UI shows an assignment Heph Work can
        // neither edit nor clear. (The reverse is allowed: a write-only target
        // with no reader would just never show up.)
        let scannable = local_mcp_readers()
            .iter()
            .map(|reader| reader.app)
            .collect::<BTreeSet<_>>();
        assert!(
            scannable.is_subset(&unique),
            "every scanned source must be writable: {:?}",
            scannable.difference(&unique).collect::<Vec<_>>()
        );
    }

    #[test]
    fn mcp_app_type_wire_names_match_the_agent_type_they_name() {
        use crate::models::agent::AgentType;

        // The settings page sends ONE spelling per agent. `McpAppType` derives
        // its own from `rename_all = "snake_case"`, so a variant whose CamelCase
        // splits differently than `AgentType::as_wire` spells it (`DeepSeek` →
        // `deep_seek` vs `deepseek`) makes `mcp_upsert_local_server` reject the
        // app with `unknown variant` while every other page accepts it. Pin the
        // pairing rather than the string: the next agent added to both enums
        // fails here instead of at the user's save button.
        for (app, agent) in [
            (McpAppType::ClaudeCode, AgentType::ClaudeCode),
            (McpAppType::Codex, AgentType::Codex),
            (McpAppType::OpenCode, AgentType::OpenCode),
            (McpAppType::KimiCode, AgentType::KimiCode),
            (McpAppType::Grok, AgentType::Grok),
            (McpAppType::Cursor, AgentType::Cursor),
            (McpAppType::DeepSeek, AgentType::DeepSeek),
            (McpAppType::Antigravity, AgentType::Antigravity),
            (McpAppType::ZCode, AgentType::ZCode),
            (McpAppType::MiniMaxCode, AgentType::MiniMaxCode),
        ] {
            let wire = serde_json::to_value(app).expect("serialize app type");
            assert_eq!(
                wire.as_str(),
                Some(agent.as_wire().as_ref()),
                "{app:?} must serialize as the agent's wire name"
            );
            // And it must parse back: the app list arrives as these strings.
            assert_eq!(
                serde_json::from_value::<McpAppType>(wire).expect("round-trip"),
                app
            );
        }
    }

    #[test]
    fn minimax_code_mcp_overlay_round_trips_all_transports() {
        use crate::models::agent::AgentType;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp/minimax_code.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let auth_path = dir.path().join("auth.json");
        fs::write(&auth_path, "leave native login untouched").unwrap();
        fs::write(&path, r#"{"other":{"keep":true},"mcpServers":{"existing":{"command":"existing","env":{"KEEP":"yes"}}}}"#).unwrap();
        temp_env::with_vars(
            [
                ("HEPH_WORK_HOME", Some(dir.path())),
                ("MINIMAX_DATA_DIR", Some(dir.path())),
            ],
            || {
                assert_eq!(crate::acp::minimax_code::mcp_json_path(), path);
                for (id, spec) in [
                    (
                        "stdio",
                        json!({"type":"stdio","command":"tool","args":["serve"],"env":{"TEST":"value"}}),
                    ),
                    (
                        "http",
                        json!({"type":"http","url":"https://example.test/mcp","headers":{"X-Test":"value"}}),
                    ),
                    (
                        "sse",
                        json!({"type":"sse","url":"https://example.test/events"}),
                    ),
                ] {
                    assert!(app_can_host_spec(McpAppType::MiniMaxCode, &spec));
                    upsert_server_for_app(McpAppType::MiniMaxCode, id, &spec).unwrap();
                    let read = read_servers_for_agent_type(AgentType::MiniMaxCode).unwrap();
                    assert_eq!(read[id]["type"], spec["type"]);
                    assert_eq!(read["existing"]["env"]["KEEP"], "yes");
                    assert!(remove_server_for_app(McpAppType::MiniMaxCode, id).unwrap());
                    assert!(!read_servers_for_agent_type(AgentType::MiniMaxCode)
                        .unwrap()
                        .contains_key(id));
                }
                let saved: Value =
                    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                assert_eq!(saved["other"]["keep"], true);
                assert_eq!(saved["mcpServers"].as_object().unwrap().len(), 1);
                assert_eq!(
                    fs::read_to_string(&auth_path).unwrap(),
                    "leave native login untouched"
                );
                fs::write(&path, "{broken").unwrap();
                assert!(upsert_server_for_app(
                    McpAppType::MiniMaxCode,
                    "new",
                    &json!({"command":"tool"})
                )
                .is_err());
                assert_eq!(fs::read_to_string(&path).unwrap(), "{broken");
                assert!(!dir.path().join("mcp.json").exists());
            },
        );
    }

    #[test]
    fn grok_config_toml_round_trips_and_preserves_sections() {
        // Grok reads `<GROK_HOME>/config.toml` `[mcp_servers.<name>]` natively —
        // same table as Codex but with NO `type` key (transport inferred). The
        // file also holds unrelated `[cli]`/`[ui]` sections that must survive.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[cli]\nauto_update = true\n\n[ui]\nyolo = false\n",
        )
        .expect("seed config");

        // Missing entry → no servers; removing is a no-op.
        assert!(read_grok_servers_at(&path).expect("read seed").is_empty());
        assert!(!remove_grok_server_at(&path, "fs").expect("remove missing"));

        // Upsert a stdio server carrying command/args/env/cwd.
        let stdio = json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
            "env": { "TOKEN": "sk-abc" },
            "cwd": "/work/dir",
        });
        upsert_grok_server_at(&path, "fs", &stdio).expect("upsert stdio");

        // Upsert a remote server with headers (Grok uses `headers`, not
        // Codex's `http_headers`).
        let http = json!({
            "type": "http",
            "url": "https://mcp.example.com/mcp",
            "headers": { "Authorization": "Bearer xyz" },
        });
        upsert_grok_server_at(&path, "remote", &http).expect("upsert http");

        // Upsert an SSE server — Grok marks these with an explicit `type = "sse"`;
        // without it the entry would round-trip back to `http`.
        let sse = json!({ "type": "sse", "url": "https://mcp.linear.app/sse" });
        upsert_grok_server_at(&path, "linear", &sse).expect("upsert sse");

        // All round-trip, canonicalized, with cwd + headers + sse transport kept.
        let servers = read_grok_servers_at(&path).expect("read back");
        assert_eq!(servers.len(), 3);
        let fs = servers.get("fs").expect("fs present");
        assert_eq!(fs.get("type").and_then(Value::as_str), Some("stdio"));
        assert_eq!(fs.get("command").and_then(Value::as_str), Some("npx"));
        assert_eq!(fs.get("cwd").and_then(Value::as_str), Some("/work/dir"));
        assert_eq!(
            fs.pointer("/env/TOKEN").and_then(Value::as_str),
            Some("sk-abc")
        );
        let remote = servers.get("remote").expect("remote present");
        assert_eq!(remote.get("type").and_then(Value::as_str), Some("http"));
        assert_eq!(
            remote.pointer("/headers/Authorization").and_then(Value::as_str),
            Some("Bearer xyz")
        );
        let linear = servers.get("linear").expect("linear present");
        assert_eq!(linear.get("type").and_then(Value::as_str), Some("sse"));
        assert_eq!(
            linear.get("url").and_then(Value::as_str),
            Some("https://mcp.linear.app/sse")
        );

        // On-disk: `[mcp_servers.fs]` has NO `type` key, `[cli]`/`[ui]` survive.
        let raw = std::fs::read_to_string(&path).expect("read file");
        let root: toml::Value = raw.parse().expect("parse toml");
        let table = root.as_table().expect("root table");
        assert!(table.contains_key("cli"), "[cli] preserved");
        assert!(table.contains_key("ui"), "[ui] preserved");
        let fs_entry = table
            .get("mcp_servers")
            .and_then(toml::Value::as_table)
            .and_then(|m| m.get("fs"))
            .and_then(toml::Value::as_table)
            .expect("mcp_servers.fs");
        assert!(!fs_entry.contains_key("type"), "stdio entries omit `type`");
        assert_eq!(
            fs_entry.get("cwd").and_then(toml::Value::as_str),
            Some("/work/dir")
        );
        // SSE entries, by contrast, must keep the explicit `type = "sse"`.
        let linear_entry = table
            .get("mcp_servers")
            .and_then(toml::Value::as_table)
            .and_then(|m| m.get("linear"))
            .and_then(toml::Value::as_table)
            .expect("mcp_servers.linear");
        assert_eq!(
            linear_entry.get("type").and_then(toml::Value::as_str),
            Some("sse")
        );

        // Remove one; the others and the unrelated sections remain.
        assert!(remove_grok_server_at(&path, "fs").expect("remove fs"));
        let after = read_grok_servers_at(&path).expect("read after remove");
        assert_eq!(after.len(), 2);
        assert!(after.contains_key("remote"));
        assert!(after.contains_key("linear"));
        let raw2 = std::fs::read_to_string(&path).expect("read file 2");
        let root2: toml::Value = raw2.parse().expect("parse toml 2");
        assert!(root2.as_table().expect("t").contains_key("cli"));
    }



    fn codex_entry(toml_src: &str) -> toml::Value {
        toml::from_str::<toml::Value>(toml_src).expect("parse test toml")
    }

    #[test]
    fn codex_entry_canonicalizes_streamable_http_aliases() {
        for raw in ["streamableHttp", "streamable-http", "streamable_http"] {
            let value = codex_entry(&format!(
                "type = \"{raw}\"\nurl = \"https://mcp.example.com/mcp\"\n"
            ));
            let canonical = codex_entry_to_canonical("ex", &value)
                .unwrap_or_else(|err| panic!("input {raw:?} should normalize: {err}"));
            assert_eq!(
                canonical
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "http",
                "input {raw:?}"
            );
            assert_eq!(
                canonical
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "https://mcp.example.com/mcp"
            );
        }
    }

    #[test]
    fn codex_entry_keeps_canonical_types_intact() {
        let stdio = codex_entry("type = \"stdio\"\ncommand = \"npx\"\n");
        let canonical = codex_entry_to_canonical("ex", &stdio).expect("stdio entry");
        assert_eq!(canonical.get("type").and_then(Value::as_str), Some("stdio"));
        assert_eq!(
            canonical.get("command").and_then(Value::as_str),
            Some("npx")
        );

        let sse = codex_entry("type = \"sse\"\nurl = \"https://mcp.example.com/sse\"\n");
        let canonical = codex_entry_to_canonical("ex", &sse).expect("sse entry");
        assert_eq!(canonical.get("type").and_then(Value::as_str), Some("sse"));
    }

    #[test]
    fn codex_entry_rejects_unknown_type_with_raw_in_message() {
        let value = codex_entry("type = \"Foo\"\nurl = \"https://x\"\n");
        let err = codex_entry_to_canonical("ex", &value).expect_err("Foo should be rejected");
        let msg = err.to_string();
        assert!(msg.contains("'Foo'"), "error should echo raw type: {msg}");
        assert!(msg.contains("'ex'"), "error should mention id: {msg}");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("errors.codexEntryUnsupportedType")
        );
        let params = err.i18n_params.as_ref().expect("i18n params attached");
        assert_eq!(params.get("id").map(String::as_str), Some("ex"));
        assert_eq!(params.get("type").map(String::as_str), Some("Foo"));
    }

    #[test]
    fn codex_entry_rejects_opencode_only_aliases() {
        // OpenCode-native types are not valid in Codex TOML; catching them keeps
        // the Codex pipeline's accepted set tight.
        for raw in ["local", "remote"] {
            let value = codex_entry(&format!("type = \"{raw}\"\nurl = \"https://x\"\n"));
            assert!(
                codex_entry_to_canonical("ex", &value).is_err(),
                "raw {raw:?} should not be accepted by Codex pipeline",
            );
        }
    }

    #[test]
    fn canonical_to_codex_entry_never_emits_type_field() {
        // Codex infers the transport from the keys present; an emitted `type` is
        // schema-invalid and fatal under `codex --strict-config` (#325). No
        // transport may emit it.
        let stdio = canonical_to_codex_entry(&json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "tavily-mcp@0.2.15"],
        }))
        .expect("stdio entry")
        .as_table()
        .cloned()
        .expect("stdio table");
        assert!(!stdio.contains_key("type"), "stdio must not carry type");
        assert_eq!(
            stdio.get("command").and_then(toml::Value::as_str),
            Some("npx")
        );

        let http = canonical_to_codex_entry(&json!({
            "type": "http",
            "url": "https://mcp.exa.ai/mcp",
        }))
        .expect("http entry")
        .as_table()
        .cloned()
        .expect("http table");
        assert!(!http.contains_key("type"), "http must not carry type");
        assert_eq!(
            http.get("url").and_then(toml::Value::as_str),
            Some("https://mcp.exa.ai/mcp")
        );

        // Codex can't represent SSE (its config.toml has only stdio + streamable
        // HTTP); the writer rejects it rather than degrade to a bare `url` that
        // would read back as `http` and reclassify the shared spec.
        assert!(
            canonical_to_codex_entry(&json!({
                "type": "sse",
                "url": "https://mcp.example.com/sse",
            }))
            .is_err(),
            "sse must be rejected for Codex"
        );
    }


    #[test]
    fn codex_entry_infers_transport_when_type_absent() {
        // Native Codex tables (and Heph Work's own post-#325 output) carry no `type`;
        // the reader must infer it from the transport keys, not assume stdio (which
        // silently dropped every url-only server). Mirrors the issue's config.
        let http = codex_entry("url = \"https://mcp.exa.ai/mcp\"\n");
        let canonical = codex_entry_to_canonical("exa", &http).expect("url-only entry");
        assert_eq!(canonical.get("type").and_then(Value::as_str), Some("http"));
        assert_eq!(
            canonical.get("url").and_then(Value::as_str),
            Some("https://mcp.exa.ai/mcp")
        );

        let stdio = codex_entry("command = \"npx\"\nargs = [\"-y\", \"tavily-mcp@0.2.15\"]\n");
        let canonical = codex_entry_to_canonical("tavily", &stdio).expect("command-only entry");
        assert_eq!(canonical.get("type").and_then(Value::as_str), Some("stdio"));
        assert_eq!(
            canonical.get("command").and_then(Value::as_str),
            Some("npx")
        );
    }

    #[test]
    fn codex_write_read_round_trips_without_type_key() {
        // The writer's output must read back to the same canonical spec with no
        // `type` ever hitting disk. (sse is excluded: Codex rejects it — covered by
        // `canonical_to_codex_entry_never_emits_type_field`.)
        for spec in [
            json!({"type": "stdio", "command": "npx", "args": ["-y", "srv"], "env": {"A": "b"}}),
            json!({"type": "http", "url": "https://mcp.exa.ai/mcp"}),
        ] {
            let entry = canonical_to_codex_entry(&spec).expect("to codex entry");
            assert!(
                !entry.as_table().expect("table").contains_key("type"),
                "no type on disk for {spec}"
            );
            let back = codex_entry_to_canonical("id", &entry).expect("read back");
            assert_eq!(
                back.get("type").and_then(Value::as_str),
                spec.get("type").and_then(Value::as_str),
                "round-trip type for {spec}"
            );
        }
    }


    #[test]
    fn canonical_to_kimi_code_entry_pins_remote_transport() {
        // Kimi 0.23.3 keys the transport off `transport` (defaulting url-only to
        // HTTP), so Heph Work must emit an explicit `transport` or an SSE server silently
        // downgrades to HTTP (#325). stdio is left as-is (Kimi infers it from
        // `command`).
        let sse = canonical_to_kimi_code_entry(&json!({"type": "sse", "url": "https://x/stream"}))
            .expect("sse entry");
        assert_eq!(sse.get("transport").and_then(Value::as_str), Some("sse"));
        assert_eq!(sse.get("type").and_then(Value::as_str), Some("sse"));

        let http = canonical_to_kimi_code_entry(&json!({"type": "http", "url": "https://x/mcp"}))
            .expect("http entry");
        assert_eq!(http.get("transport").and_then(Value::as_str), Some("http"));

        let stdio = canonical_to_kimi_code_entry(&json!({"type": "stdio", "command": "npx"}))
            .expect("stdio entry");
        assert!(
            stdio.get("transport").is_none(),
            "stdio must not carry a transport key"
        );
    }

    #[test]
    fn kimi_code_entry_reads_native_transport_and_never_leaks_it() {
        // A native Kimi SSE entry uses `transport: "sse"`, not `type`; the reader
        // must classify it as sse from that explicit `transport` and must NOT surface
        // `transport` in the canonical spec — otherwise it would leak into e.g. Codex
        // TOML when the same server is later synced to another agent (#325).
        let native_sse = json!({"url": "https://x/stream", "transport": "sse"});
        let canonical = kimi_code_entry_to_canonical(&native_sse, "srv").expect("native sse");
        assert_eq!(canonical.get("type").and_then(Value::as_str), Some("sse"));
        assert!(
            canonical.get("transport").is_none(),
            "transport must be consumed, never leaked into the canonical spec"
        );

        // Full writer→reader round-trip stays canonical and transport-free.
        let written = canonical_to_kimi_code_entry(&json!({"type": "sse", "url": "https://x/stream"}))
            .expect("write sse");
        let back = kimi_code_entry_to_canonical(&written, "srv").expect("read back");
        assert_eq!(back.get("type").and_then(Value::as_str), Some("sse"));
        assert!(back.get("transport").is_none());
    }

    #[test]
    fn kimi_code_entry_mirrors_kimi_0_23_transport_selection() {
        // Kimi Code 0.23.3 defaults a url-only remote entry to HTTP and does NOT
        // infer SSE from a `/sse` URL path — only an explicit `transport: "sse"`
        // yields SSE. (Corrects the earlier FastMCP-based reader; verified against
        // the published 0.23.3 Zod schema.)
        let sse_url = kimi_code_entry_to_canonical(&json!({"url": "https://host/sse"}), "s")
            .expect("url-only /sse");
        assert_eq!(
            sse_url.get("type").and_then(Value::as_str),
            Some("http"),
            "url-only must be http, not sse-from-url"
        );

        let http_url = kimi_code_entry_to_canonical(&json!({"url": "https://host/mcp"}), "s")
            .expect("url-only");
        assert_eq!(http_url.get("type").and_then(Value::as_str), Some("http"));

        // An on-disk `type` with NO `transport` does not classify: Kimi strips `type`
        // and infers HTTP from the url, so Heph Work must too (not report it as SSE).
        let stale_type = kimi_code_entry_to_canonical(
            &json!({"type": "sse", "url": "https://host/mcp"}),
            "s",
        )
        .expect("type-without-transport");
        assert_eq!(stale_type.get("type").and_then(Value::as_str), Some("http"));

        // Explicit `transport: "sse"` yields SSE (and `type` is ignored, matching
        // Kimi); `transport` is stripped from the canonical spec.
        let sse = kimi_code_entry_to_canonical(
            &json!({"type": "http", "url": "https://host/mcp", "transport": "sse"}),
            "s",
        )
        .expect("explicit sse");
        assert_eq!(sse.get("type").and_then(Value::as_str), Some("sse"));
        assert!(sse.get("transport").is_none());

        // An explicit unknown transport Kimi would hard-reject is surfaced as an
        // invalid entry, not reported as an active server. (`stdio` on a url-only
        // entry is likewise invalid — Kimi's stdio variant requires `command`.)
        for bad in ["streamable-http", "ws", "stdio"] {
            assert!(
                kimi_code_entry_to_canonical(
                    &json!({"url": "https://host/mcp", "transport": bad}),
                    "s"
                )
                .is_err(),
                "transport {bad:?} must be rejected"
            );
        }
        // A non-string transport is rejected too (Kimi's literals are exact).
        assert!(
            kimi_code_entry_to_canonical(&json!({"url": "https://host/mcp", "transport": 3}), "s")
                .is_err()
        );

        // The `transport` discriminant wins over the entry's key shape: an explicit
        // `sse` on an entry that ALSO carries `command` is SSE (Kimi ignores the
        // extra `command`), not stdio.
        let sse_over_cmd = kimi_code_entry_to_canonical(
            &json!({"transport": "sse", "command": "npx", "url": "https://host/mcp"}),
            "s",
        )
        .expect("transport wins over command");
        assert_eq!(sse_over_cmd.get("type").and_then(Value::as_str), Some("sse"));
    }

    #[test]
    fn canonical_to_kimi_code_entry_drops_wrong_typed_and_foreign_fields() {
        // Kimi validates its known fields and rejects the whole `mcpServers` record on
        // a wrong-typed one, so the writer must not let a stray same-named foreign
        // value ride canonicalize's passthrough onto disk. See #325.
        let entry = canonical_to_kimi_code_entry(&json!({
            "type": "http",
            "url": "https://host/mcp",
            "enabled": "false",   // wrong shape (string, not bool) → dropped
            "autoApprove": ["a"], // foreign key → dropped
        }))
        .expect("http entry");
        let obj = entry.as_object().expect("object");
        assert_eq!(obj.get("transport").and_then(Value::as_str), Some("http"));
        assert!(!obj.contains_key("enabled"), "wrong-typed enabled must be dropped");
        assert!(!obj.contains_key("autoApprove"), "foreign key must be dropped");

        // A correctly-typed `enabled` bool is preserved.
        let ok = canonical_to_kimi_code_entry(&json!({
            "type": "http", "url": "https://host/mcp", "enabled": true,
        }))
        .expect("http entry");
        assert_eq!(
            ok.as_object().and_then(|o| o.get("enabled")).and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn kimi_code_entry_preserves_kimi_only_fields_through_a_round_trip() {
        // Fields Kimi models but Heph Work has no UI for must survive read→write:
        // dropping them breaks a server the user configured through Kimi's own
        // `/mcp-config` the first time they touch it in Heph Work's editor.
        let on_disk = json!({
            "command": "npx",
            "args": ["-y", "server"],
            "runtime_id": "remote-box",       // Kimi 0.38.0 through 2.4.x
            "environment_id": "docker-dev",   // Kimi 2.5.0+
            "executor": "local",
            "deferred": true,
            "startupTimeoutMs": 30_000,
            "toolTimeoutMs": 120_000,
            "enabledTools": ["a", "b"],
            "disabledTools": [],
        });
        let canonical = kimi_code_entry_to_canonical(&on_disk, "srv").expect("canonical");
        let written = canonical_to_kimi_code_entry(&canonical).expect("write");
        let obj = written.as_object().expect("object");
        assert_eq!(obj.get("runtime_id").and_then(Value::as_str), Some("remote-box"));
        assert_eq!(
            obj.get("environment_id").and_then(Value::as_str),
            Some("docker-dev")
        );
        assert_eq!(obj.get("executor").and_then(Value::as_str), Some("local"));
        assert_eq!(obj.get("deferred").and_then(Value::as_bool), Some(true));
        assert_eq!(obj.get("startupTimeoutMs").and_then(Value::as_i64), Some(30_000));
        assert_eq!(obj.get("toolTimeoutMs").and_then(Value::as_i64), Some(120_000));
        assert_eq!(obj.get("enabledTools"), Some(&json!(["a", "b"])));
        assert_eq!(obj.get("disabledTools"), Some(&json!([])));

        // Remote auth fields ride along on http/sse entries.
        let remote = canonical_to_kimi_code_entry(&json!({
            "type": "http",
            "url": "https://host/mcp",
            "auth": "oauth",
            "bearerTokenEnvVar": "MCP_TOKEN",
            "deferred": false,
        }))
        .expect("http entry");
        let remote = remote.as_object().expect("object");
        assert_eq!(remote.get("auth").and_then(Value::as_str), Some("oauth"));
        assert_eq!(remote.get("deferred").and_then(Value::as_bool), Some(false));
        assert_eq!(
            remote.get("bearerTokenEnvVar").and_then(Value::as_str),
            Some("MCP_TOKEN")
        );
    }

    #[test]
    fn kimi_extension_fields_survive_a_scan_that_another_agent_won() {
        // `scan_local_servers` is first-writer-wins, so a server that also lives
        // in an earlier-scanned agent resolves to that agent's projection — which
        // never carried Kimi's own fields. They must be folded back in, or the
        // editor never shows them and the next save writes them off disk.
        let kimi = json!({
            "type": "stdio",
            "command": "npx",
            "runtime_id": "remote-box",
            "environment_id": "docker-dev",
            "executor": "local",
            "deferred": true,
            "toolTimeoutMs": 120_000,
            "disabledTools": ["danger"],
        });
        // What Codex's reader produces for the same id: the core spec only.
        let mut canonical = json!({"type": "stdio", "command": "npx", "args": ["-y", "ctx7"]});
        merge_kimi_extension_fields(&mut canonical, &kimi);
        let obj = canonical.as_object().expect("object");
        assert_eq!(obj.get("runtime_id").and_then(Value::as_str), Some("remote-box"));
        assert_eq!(
            obj.get("environment_id").and_then(Value::as_str),
            Some("docker-dev")
        );
        assert_eq!(obj.get("executor").and_then(Value::as_str), Some("local"));
        assert_eq!(obj.get("deferred").and_then(Value::as_bool), Some(true));
        assert_eq!(obj.get("toolTimeoutMs").and_then(Value::as_i64), Some(120_000));
        assert_eq!(obj.get("disabledTools"), Some(&json!(["danger"])));
        // The winning spec still owns every key it already had.
        assert_eq!(obj.get("args"), Some(&json!(["-y", "ctx7"])));

        // Kimi's copy is authoritative for the keys it owns, absence included:
        // Heph Work's permissive writers copy them into other agents' files, so an
        // earlier-scanned agent's stale copy must not pin the canonical spec.
        let mut stale = json!({
            "type": "stdio",
            "command": "npx",
            "runtime_id": "was-here",   // Kimi now says "remote-box"
            "enabledTools": ["gone"],   // Kimi no longer sets this at all
        });
        merge_kimi_extension_fields(&mut stale, &kimi);
        assert_eq!(
            stale.get("runtime_id").and_then(Value::as_str),
            Some("remote-box")
        );
        assert!(
            !stale.as_object().expect("object").contains_key("enabledTools"),
            "a key Kimi no longer sets must not survive in another agent's copy"
        );
        // Only the Kimi-owned keys are touched.
        assert_eq!(stale.get("command").and_then(Value::as_str), Some("npx"));

        let kimi_remote = json!({
            "type": "http",
            "url": "https://host/mcp",
            "bearerTokenEnvVar": "TOKEN",
        });
        // The same value in an agent that does NOT model `auth` is only an
        // echo Heph Work wrote there, so removing it in Kimi must take effect.
        let mut echo = json!({
            "type": "http",
            "url": "https://host/mcp",
            "auth": "oauth",
        });
        merge_kimi_extension_fields(&mut echo, &kimi_remote);
        assert!(
            !echo.as_object().expect("object").contains_key("auth"),
            "a passthrough echo must not pin a key Kimi no longer sets"
        );

        // stdio-only fields are never folded onto a remote server, and remote-only
        // fields are never folded onto a stdio one.
        let mut remote = json!({"type": "http", "url": "https://host/mcp"});
        merge_kimi_extension_fields(&mut remote, &kimi);
        let remote_obj = remote.as_object().expect("object");
        assert!(!remote_obj.contains_key("runtime_id"));
        assert!(!remote_obj.contains_key("environment_id"));
        assert!(!remote_obj.contains_key("executor"));
        assert_eq!(remote_obj.get("toolTimeoutMs").and_then(Value::as_i64), Some(120_000));
        // `deferred` is common to every transport, so it folds onto a remote too.
        assert_eq!(
            remote_obj.get("deferred").and_then(Value::as_bool),
            Some(true)
        );

        let mut stdio = json!({"type": "stdio", "command": "npx"});
        merge_kimi_extension_fields(
            &mut stdio,
            &json!({"type": "http", "url": "https://host/mcp", "auth": "oauth"}),
        );
        assert!(!stdio.as_object().expect("object").contains_key("auth"));
    }

    #[test]
    fn kimi_extension_keys_and_their_validator_stay_in_step() {
        // `merge_kimi_extension_fields` clears KIMI_OWNED_KEYS before folding
        // Kimi's values back in, so a key listed there but unknown to
        // `is_kimi_extension_field` would be silently erased and never restored.
        let sample = |key: &str| -> (Value, bool) {
            match key {
                "runtime_id" | "environment_id" => (json!("local"), true),
                "executor" => (json!("local"), true),
                "deferred" => (json!(true), false),
                "auth" => (json!("oauth"), false),
                "bearerTokenEnvVar" => (json!("TOKEN"), false),
                "startupTimeoutMs" | "toolTimeoutMs" => (json!(1_000), true),
                "enabledTools" | "disabledTools" => (json!(["a"]), true),
                other => panic!("{other:?} was listed with no sample value here"),
            }
        };
        for key in KIMI_OWNED_KEYS {
            let (value, stdio) = sample(key);
            assert!(
                is_kimi_extension_field(key, &value, stdio),
                "{key} is listed but its validator rejects a well-formed value"
            );
        }
    }

    #[test]
    fn kimi_code_upsert_honors_removing_a_kimi_only_field() {
        // The counterpart to folding fields in at scan time: because the editor
        // shows them, a spec that omits one means the user deleted it. The writer
        // must not resurrect it from whatever is already on disk.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        upsert_kimi_code_server_at(
            &path,
            "remote",
            &json!({
                "type": "http",
                "url": "https://host/mcp",
                "auth": "oauth",
                "bearerTokenEnvVar": "OLD_TOKEN",
            }),
        )
        .expect("seed");
        assert_eq!(
            read_kimi_code_servers_at(&path).expect("read")["remote"]
                .get("bearerTokenEnvVar")
                .and_then(Value::as_str),
            Some("OLD_TOKEN")
        );

        upsert_kimi_code_server_at(
            &path,
            "remote",
            &json!({"type": "http", "url": "https://host/mcp", "auth": "oauth"}),
        )
        .expect("save without the token field");
        let after = read_kimi_code_servers_at(&path).expect("read");
        let obj = after["remote"].as_object().expect("object");
        assert!(
            !obj.contains_key("bearerTokenEnvVar"),
            "removing a field in Heph Work's editor must reach disk"
        );
        assert_eq!(obj.get("auth").and_then(Value::as_str), Some("oauth"));
    }

    #[test]
    fn kimi_code_entry_drops_kimi_only_fields_that_fail_kimi_schema() {
        // The whole-record guard still holds: a same-named value of the wrong
        // shape would make Kimi reject every server in `mcp.json`, so it is
        // dropped rather than written back.
        let entry = canonical_to_kimi_code_entry(&json!({
            "type": "stdio",
            "command": "npx",
            "runtime_id": "",              // schema wants min length 1
            "environment_id": "",          // schema wants min length 1
            "executor": "podman",          // not `local`
            "deferred": "yes",             // string, not bool
            "startupTimeoutMs": 0,         // schema wants >= 1
            "toolTimeoutMs": "30000",      // string, not int
            "enabledTools": ["a", 7],      // not all strings
        }))
        .expect("stdio entry");
        let obj = entry.as_object().expect("object");
        for key in [
            "runtime_id",
            "environment_id",
            "executor",
            "deferred",
            "startupTimeoutMs",
            "toolTimeoutMs",
            "enabledTools",
        ] {
            assert!(!obj.contains_key(key), "{key} must be dropped");
        }
        // `auth` accepts only the `oauth` literal.
        let bad_auth = canonical_to_kimi_code_entry(&json!({
            "type": "http", "url": "https://host/mcp", "auth": "bearer",
        }))
        .expect("http entry");
        assert!(!bad_auth.as_object().expect("object").contains_key("auth"));
    }

    #[test]
    fn kimi_code_retired_kaos_executor_is_never_written_back() {
        // Kimi 2.2.0 narrowed the stdio `executor` enum to `local`, and
        // through 2.4.1 one entry still naming `kaos` fails the whole
        // `mcp.json` at load — every other server in the file stops starting
        // too (2.5.0 takes it back into the enum and fails only that server).
        // So `kaos` is dropped on every path that could write it: the writer
        // itself...
        let written = canonical_to_kimi_code_entry(&json!({
            "type": "stdio", "command": "npx", "executor": "kaos",
        }))
        .expect("stdio entry");
        assert!(!written
            .as_object()
            .expect("object")
            .contains_key("executor"));

        // ...the scan fold, so the editor never offers it back...
        let mut canonical = json!({"type": "stdio", "command": "npx"});
        merge_kimi_extension_fields(
            &mut canonical,
            &json!({"type": "stdio", "command": "npx", "executor": "kaos"}),
        );
        assert!(!canonical
            .as_object()
            .expect("object")
            .contains_key("executor"));

        // ...and a save of a server whose on-disk entry still carries it, which
        // heals that entry and leaves its neighbour alone.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            serde_json::to_string(&json!({"mcpServers": {
                "stale": {"command": "npx", "args": ["-y", "a"], "executor": "kaos"},
                "other": {"command": "npx", "args": ["-y", "b"], "executor": "local"},
            }}))
            .expect("serialize"),
        )
        .expect("seed");
        let servers = read_kimi_code_servers_at(&path).expect("read");
        upsert_kimi_code_server_at(&path, "stale", &servers["stale"]).expect("save");
        let on_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("reread")).expect("json");
        let stale = &on_disk["mcpServers"]["stale"];
        assert!(
            stale.get("executor").is_none(),
            "the saved entry drops `kaos`"
        );
        assert_eq!(stale["args"], json!(["-y", "a"]));
        assert_eq!(
            on_disk["mcpServers"]["other"]["executor"].as_str(),
            Some("local"),
            "an untouched neighbour keeps its own valid executor"
        );
    }

    #[test]
    fn codex_entry_rejects_both_command_and_url() {
        // Codex hard-errors on a mixed-transport entry; Heph Work must reject it rather
        // than silently classify as stdio and drop the `url` (#325).
        let both = codex_entry("command = \"npx\"\nurl = \"https://x/mcp\"\n");
        assert!(codex_entry_to_canonical("mixed", &both).is_err());
        // Rejected even when an explicit (legacy) type is present.
        let both_typed =
            codex_entry("type = \"stdio\"\ncommand = \"npx\"\nurl = \"https://x/mcp\"\n");
        assert!(codex_entry_to_canonical("mixed", &both_typed).is_err());
    }

    #[test]
    fn canonical_to_codex_entry_passthrough_is_type_validated() {
        // Foreign keys, transport-specific fields, and — crucially — same-named
        // fields of the WRONG shape must NOT reach Codex TOML; each is fatal under
        // --strict-config. Only transport-agnostic fields validated to Codex's exact
        // type pass through. See #325.
        let entry = canonical_to_codex_entry(&json!({
            "type": "http",
            "url": "https://mcp.exa.ai/mcp",
            "enabled": true,             // valid Codex bool → kept
            "required": "yes",           // wrong shape (string, not bool) → dropped
            "autoApprove": ["a"],        // foreign key → dropped
            "transport": "sse",          // canonical-only discriminator → dropped
            "env_vars": [{"name": "X"}], // stdio-only, wrong arm here → dropped
            "startup_timeout_sec": 10.0, // not in the minimal allowlist → dropped
        }))
        .expect("http entry")
        .as_table()
        .cloned()
        .expect("table");
        assert_eq!(entry.get("enabled").and_then(toml::Value::as_bool), Some(true));
        for dropped in [
            "type",
            "required",
            "autoApprove",
            "transport",
            "env_vars",
            "startup_timeout_sec",
        ] {
            assert!(
                !entry.contains_key(dropped),
                "'{dropped}' must be dropped from Codex TOML"
            );
        }
    }

    #[test]
    fn transport_protocol_normalizes_aliases() {
        assert_eq!(transport_protocol("stdio"), Some("stdio".to_string()));
        assert_eq!(transport_protocol("http"), Some("http".to_string()));
        assert_eq!(transport_protocol("sse"), Some("sse".to_string()));
        assert_eq!(
            transport_protocol("streamable-http"),
            Some("http".to_string())
        );
        assert_eq!(
            transport_protocol("streamableHttp"),
            Some("http".to_string())
        );
        assert_eq!(transport_protocol("local"), None);
        assert_eq!(transport_protocol("foo"), None);
    }

    fn make_transport(kind: &str, url: &str) -> OfficialTransport {
        let payload = serde_json::json!({
            "type": kind,
            "url": url,
        });
        serde_json::from_value(payload).expect("OfficialTransport from json")
    }

    #[test]
    fn remote_spec_from_transport_normalizes_aliases() {
        for raw in ["streamable-http", "streamableHttp", "http"] {
            let transport = make_transport(raw, "https://mcp.example.com/mcp");
            let spec =
                remote_spec_from_transport_with_values(&transport, &Map::new(), false).unwrap();
            assert_eq!(
                spec.get("type").and_then(Value::as_str),
                Some("http"),
                "raw {raw:?}"
            );
        }

        let sse = make_transport("sse", "https://mcp.example.com/sse");
        let spec = remote_spec_from_transport_with_values(&sse, &Map::new(), false).unwrap();
        assert_eq!(spec.get("type").and_then(Value::as_str), Some("sse"));

        let unknown = make_transport("ws", "https://x");
        let err = remote_spec_from_transport_with_values(&unknown, &Map::new(), false)
            .expect_err("ws should be rejected");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("errors.unsupportedTransportType")
        );
        let params = err.i18n_params.as_ref().expect("i18n params attached");
        assert_eq!(params.get("type").map(String::as_str), Some("ws"));
    }

    // ─── The conversion Harness reuses ──────────────────────────────────

    fn npm_package(identifier: &str, version: Option<&str>) -> OfficialPackage {
        serde_json::from_value(serde_json::json!({
            "registryType": "npm",
            "identifier": identifier,
            "version": version,
            "transport": { "type": "stdio" }
        }))
        .expect("OfficialPackage from json")
    }

    #[test]
    fn a_scoped_npm_package_gets_its_pinned_version() {
        let cases = [
            ("@scope/server", Some("1.2.3"), "@scope/server@1.2.3"),
            ("server", Some("1.2.3"), "server@1.2.3"),
            (
                "@scope/server",
                Some("2.0.0-beta.1"),
                "@scope/server@2.0.0-beta.1",
            ),
            // a name that already says which version it is keeps it
            ("@scope/server@1.0.0", Some("1.2.3"), "@scope/server@1.0.0"),
            ("server@1.0.0", Some("1.2.3"), "server@1.0.0"),
            ("server@next", Some("1.2.3"), "server@next"),
            // no version, or `latest`: none is added
            ("@scope/server", None, "@scope/server"),
            ("@scope/server", Some("latest"), "@scope/server"),
            ("@scope/server", Some("  "), "@scope/server"),
        ];
        for (identifier, version, expected) in cases {
            assert_eq!(
                package_identifier_with_version(&npm_package(identifier, version), "npx"),
                expected,
                "{identifier} {version:?}"
            );
        }
        assert!(!npm_identifier_has_version("@scope/server"));
        assert!(!npm_identifier_has_version("server"));
        assert!(npm_identifier_has_version("@scope/server@1"));
        assert!(npm_identifier_has_version("server@1"));
    }

    #[test]
    fn a_pypi_package_runs_with_uvx_and_double_equals() {
        let package: OfficialPackage = serde_json::from_value(serde_json::json!({
            "registryType": "pypi",
            "identifier": "mcp-server-fetch",
            "version": "2025.4.7",
            "transport": { "type": "stdio" }
        }))
        .unwrap();
        let spec = resolve_official_stdio_package(&package).unwrap();
        assert_eq!(spec["command"], "uvx");
        assert_eq!(
            spec["args"],
            serde_json::json!(["mcp-server-fetch==2025.4.7"])
        );

        for (identifier, expected) in [
            ("notes[cli]", "notes[cli]==1.0"),
            ("notes==0.9", "notes==0.9"),
            ("notes>=0.9", "notes>=0.9"),
            ("notes~=0.9", "notes~=0.9"),
        ] {
            let package: OfficialPackage = serde_json::from_value(serde_json::json!({
                "registryType": "pypi", "identifier": identifier, "version": "1.0",
                "transport": { "type": "stdio" }
            }))
            .unwrap();
            assert_eq!(
                package_identifier_with_version(&package, "uvx"),
                expected,
                "{identifier}"
            );
        }
    }

    #[test]
    fn harness_pins_replace_the_server_json_versions() {
        let server = serde_json::json!({
            "name": "io.github.someone/notes",
            "packages": [
                { "registryType": "npm", "identifier": "@some/notes", "version": "latest",
                  "transport": { "type": "stdio" } },
                { "registryType": "pypi", "identifier": "notes", "version": "0.1.0",
                  "transport": { "type": "stdio" } }
            ]
        });
        let pin = |registry: &str, identifier: &str| match (registry, identifier) {
            ("npm", "@some/notes") => Some("1.2.3".to_string()),
            _ => None,
        };
        let options = harness_install_options(&server, &pin).unwrap();
        assert_eq!(options.len(), 2);
        assert_eq!(
            options[0].spec["args"],
            serde_json::json!(["-y", "@some/notes@1.2.3"])
        );
        // not pinned by Harness: no version at all, not the server.json's
        assert_eq!(options[1].spec["args"], serde_json::json!(["notes"]));
        let spec =
            harness_install_spec(&server, &pin, "official:package:0:stdio", Map::new()).unwrap();
        assert_eq!(spec["command"], "npx");
        assert_eq!(spec["args"], serde_json::json!(["-y", "@some/notes@1.2.3"]));
        assert!(harness_install_spec(&server, &pin, "official:remote:0:http", Map::new()).is_err());
    }

    #[test]
    fn a_server_with_only_remotes_writes_its_url() {
        let server = serde_json::json!({
            "name": "com.example/notes",
            "remotes": [
                { "type": "streamable-http", "url": "https://mcp.example.com/mcp",
                  "headers": [{ "name": "Authorization", "isRequired": true, "isSecret": true }] },
                { "type": "sse", "url": "https://mcp.example.com/sse" }
            ]
        });
        let options = harness_install_options(&server, &|_, _| None).unwrap();
        let ids: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, ["official:remote:0:http", "official:remote:1:sse"]);
        assert_eq!(options[0].spec["url"], "https://mcp.example.com/mcp");
        let header = &options[0].parameters[0];
        assert_eq!(header.key, "headers.Authorization");
        assert!(header.required && header.secret);

        let mut values = Map::new();
        values.insert(
            "headers.Authorization".to_string(),
            Value::String("Bearer t".to_string()),
        );
        let spec =
            harness_install_spec(&server, &|_, _| None, "official:remote:0:http", values).unwrap();
        assert_eq!(
            spec,
            serde_json::json!({ "type": "http", "url": "https://mcp.example.com/mcp",
                                "headers": { "Authorization": "Bearer t" } })
        );
        // the required header, not given
        assert!(
            harness_install_spec(&server, &|_, _| None, "official:remote:0:http", Map::new())
                .is_err()
        );
    }

    #[test]
    fn an_optional_parameter_without_a_default_is_not_required() {
        let server = serde_json::json!({
            "name": "com.example/notes",
            "packages": [{
                "registryType": "npm", "identifier": "notes", "version": "1.0.0",
                "transport": { "type": "stdio" },
                "environmentVariables": [
                    { "name": "NOTES_DIR", "description": "Where the notes are" },
                    { "name": "NOTES_TOKEN", "isRequired": true, "isSecret": true },
                    { "name": "NOTES_MODE", "default": "fast" },
                    { "name": "NOTES_HEADER", "value": "Bearer {token}" }
                ],
                "packageArguments": [
                    { "type": "named", "name": "--verbose" },
                    { "type": "positional", "valueHint": "root", "isRequired": true }
                ]
            }]
        });
        let pin = |_: &str, _: &str| Some("1.0.0".to_string());
        let options = harness_install_options(&server, &pin).unwrap();
        let required: BTreeMap<&str, bool> = options[0]
            .parameters
            .iter()
            .map(|parameter| (parameter.key.as_str(), parameter.required))
            .collect();
        assert_eq!(
            required,
            BTreeMap::from([
                ("env.NOTES_DIR", false),
                ("env.NOTES_TOKEN", true),
                ("env.NOTES_MODE", false),
                ("env.NOTES_HEADER", false),
                ("package_arguments.0", false),
                ("package_arguments.1", true),
            ])
        );

        let mut values = Map::new();
        values.insert("env.NOTES_TOKEN".into(), Value::String("t".into()));
        values.insert("package_arguments.1".into(), Value::String("/notes".into()));
        let spec = harness_install_spec(&server, &pin, "official:package:0:stdio", values).unwrap();
        // the optional ones without a value are simply left out
        assert_eq!(
            spec,
            serde_json::json!({
                "type": "stdio", "command": "npx", "args": ["-y", "notes@1.0.0", "/notes"],
                "env": { "NOTES_TOKEN": "t", "NOTES_MODE": "fast" }
            })
        );
    }

    #[test]
    fn a_secret_never_goes_into_the_query_string() {
        let remote = |url: &str, variables: Value| -> OfficialTransport {
            serde_json::from_value(serde_json::json!({
                "type": "streamable-http", "url": url, "variables": variables
            }))
            .unwrap()
        };
        let values = |pairs: &[(&str, &str)]| -> Map<String, Value> {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
                .collect()
        };

        // in the path, as the template puts it
        let path = remote(
            "https://mcp.example.com/{tenant}/{api_key}/mcp",
            serde_json::json!([{ "name": "tenant" }, { "name": "api_key", "isSecret": true }]),
        );
        let spec = remote_spec_from_transport_with_values(
            &path,
            &values(&[
                ("variables.tenant", "acme"),
                ("variables.api_key", "s3cret"),
            ]),
            true,
        )
        .unwrap();
        assert_eq!(spec["url"], "https://mcp.example.com/acme/s3cret/mcp");

        // a value that is not secret still goes to the query, as before
        let plain = remote(
            "https://mcp.example.com/mcp",
            serde_json::json!([{ "name": "region" }]),
        );
        let spec = remote_spec_from_transport_with_values(
            &plain,
            &values(&[("variables.region", "eu west")]),
            true,
        )
        .unwrap();
        assert_eq!(spec["url"], "https://mcp.example.com/mcp?region=eu%20west");

        // a secret is neither appended nor put into a query placeholder —
        // also when only its name says it is one
        for transport in [
            remote(
                "https://mcp.example.com/mcp",
                serde_json::json!([{ "name": "key", "isSecret": true }]),
            ),
            remote(
                "https://mcp.example.com/mcp?key={key}",
                serde_json::json!([{ "name": "key", "isSecret": true }]),
            ),
            remote(
                "https://mcp.example.com/mcp?x=1&key={{key}}",
                serde_json::json!([{ "name": "key", "isSecret": true }]),
            ),
            remote(
                "https://mcp.example.com/mcp",
                serde_json::json!([{ "name": "access_token" }]),
            ),
        ] {
            let name = transport.variables.as_ref().unwrap()[0].name.clone();
            let err = remote_spec_from_transport_with_values(
                &transport,
                &values(&[(&format!("variables.{name}"), "s3cret")]),
                true,
            )
            .expect_err("a secret in the query");
            assert_eq!(err.i18n_key.as_deref(), Some("errors.secretInQuery"));
            assert!(!err.message.contains("s3cret"));
        }

        // `{{name}}` is filled whole, braces and all
        let moustache = remote(
            "https://{{region}}.example.com/mcp",
            serde_json::json!([{ "name": "region" }]),
        );
        let spec = remote_spec_from_transport_with_values(
            &moustache,
            &values(&[("variables.region", "eu")]),
            true,
        )
        .unwrap();
        assert_eq!(spec["url"], "https://eu.example.com/mcp");
    }

    fn make_smithery_connection(kind: &str) -> SmitheryConnection {
        let payload = serde_json::json!({ "type": kind });
        serde_json::from_value(payload).expect("SmitheryConnection from json")
    }

    #[test]
    fn smithery_connection_protocol_normalizes_aliases() {
        assert_eq!(
            smithery_connection_protocol(&make_smithery_connection("streamable-http")),
            "http"
        );
        assert_eq!(
            smithery_connection_protocol(&make_smithery_connection("streamableHttp")),
            "http"
        );
        assert_eq!(
            smithery_connection_protocol(&make_smithery_connection("sse")),
            "sse"
        );
        // Unknown falls back to http (preserves prior permissive behavior).
        assert_eq!(
            smithery_connection_protocol(&make_smithery_connection("ws")),
            "http"
        );
    }





}

#[cfg(test)]
mod zcode_transport_tests {
    use super::*;

    #[test]
    fn zcode_targets_only_validated_stdio_servers() {
        let stdio =
            canonicalize_spec(&json!({"command": "node", "args": ["tool.mjs"]}), "test").unwrap();
        let http = canonicalize_spec(
            &json!({"type": "http", "url": "http://localhost:8080/mcp"}),
            "test",
        )
        .unwrap();
        let sse = canonicalize_spec(
            &json!({"type": "sse", "url": "http://localhost:8080/sse"}),
            "test",
        )
        .unwrap();
        assert!(app_can_host_spec(McpAppType::ZCode, &stdio));
        assert!(!app_can_host_spec(McpAppType::ZCode, &http));
        assert!(!app_can_host_spec(McpAppType::ZCode, &sse));
        // Existing agents retain their remote transport choices.
        assert!(app_can_host_spec(McpAppType::Codex, &http));
        assert!(app_can_host_spec(McpAppType::KimiCode, &sse));
    }

}

#[cfg(test)]
mod opencode_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read_value(path: &Path) -> Value {
        crate::acp::opencode_config::parse(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn stdio(command: &str, args: &[&str]) -> Value {
        json!({ "type": "stdio", "command": command, "args": args })
    }

    /// OpenCode 2 runs `mcp.servers.<id>` and still loads 1.x's direct
    /// `mcp.<id>` entries; Heph Work lists what it would run.
    #[test]
    fn reads_native_and_legacy_entries_the_way_opencode_2_loads_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.jsonc");
        write(
            &path,
            r#"{
  // native servers
  "mcp": {
    "timeout": { "catalog": 5000 },
    "servers": {
      "native-local": { "type": "local", "command": ["npx", "-y", "pkg"], "environment": { "K": "V" }, "codemode": false },
      "native-remote": { "type": "remote", "url": "https://h/mcp", "headers": { "A": "b" } },
      "native-off": { "type": "local", "command": ["off"], "disabled": true },
      "shadowed": { "type": "local", "command": ["native"], "disabled": true },
      "servers": { "type": "local", "command": ["named-servers"] },
      "no-type": { "command": ["x"] },
      "string-command": { "type": "local", "command": "x" },
    },
    "legacy": { "type": "local", "command": ["legacy"], "enabled": true },
    "legacy-off": { "type": "local", "command": ["off"], "enabled": false },
    "legacy-sse": { "type": "remote", "url": "https://h/sse", "transport": "sse", "enabled": true },
    "shadowed": { "type": "local", "command": ["legacy"] },
    "enabled-only": { "enabled": false },
  },
  "mcpServers": { "not-opencode": { "command": "x" } },
}"#,
        );
        let servers = read_opencode_servers_at(&path).unwrap();
        assert_eq!(
            servers.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "legacy",
                "legacy-sse",
                "native-local",
                "native-remote",
                "servers"
            ],
            "off entries, a 1.x entry under an off native one, enabled-only and malformed \
             entries, `mcp.timeout` and `mcpServers` are not servers OpenCode runs"
        );
        assert_eq!(
            servers["native-local"],
            json!({ "type": "stdio", "command": "npx", "args": ["-y", "pkg"], "env": { "K": "V" } })
        );
        assert_eq!(
            servers["native-remote"],
            json!({ "type": "http", "url": "https://h/mcp", "headers": { "A": "b" } })
        );
        assert_eq!(servers["legacy-sse"]["type"], "sse");
        assert_eq!(servers["servers"]["command"], "named-servers");
    }

    #[test]
    fn a_config_opencode_cannot_parse_is_an_error_and_a_missing_one_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        assert!(read_opencode_servers_at(&path).unwrap().is_empty());
        write(&path, "{ \"mcp\": ");
        assert!(read_opencode_servers_at(&path).is_err());
        assert!(upsert_opencode_server_at(&path, "x", &stdio("x", &[])).is_err());
        assert!(remove_opencode_server_at(&path, "x").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ \"mcp\": ");
    }

    /// The scan reads `{"mcp": {"servers": null}}` as "no servers", but the
    /// writer refuses it. The multi-app commands remove a server from its old
    /// agents before adding it to new ones, so the preflight they run first
    /// must refuse exactly what the writer refuses — or a move to OpenCode
    /// strips the server everywhere and then fails to add it.
    #[test]
    fn the_opencode_preflight_refuses_exactly_what_the_writer_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        assert!(preflight_opencode_upsert_at(&path).is_ok(), "no file yet");
        for (doc, refused) in [
            (r#"{ "mcp": { "servers": null } }"#, true),
            (r#"{ "mcp": { "servers": [] } }"#, true),
            (r#"{ "mcp": 5 }"#, true),
            // A 1.x server named `servers`, which OpenCode runs as one.
            (
                r#"{ "mcp": { "servers": { "type": "local", "command": ["x"] } } }"#,
                true,
            ),
            ("{ \"mcp\": ", true),
            (r#"{ "mcp": { "servers": {} } }"#, false),
            (
                r#"{ "mcp": { "old": { "type": "local", "command": ["o"] } } }"#,
                false,
            ),
            (r#"{ "model": "a/b" }"#, false),
        ] {
            write(&path, doc);
            assert!(read_opencode_servers_at(&path).is_ok() || doc == "{ \"mcp\": ");
            assert_eq!(
                preflight_opencode_upsert_at(&path).is_err(),
                refused,
                "preflight disagrees about {doc}"
            );
            let written = upsert_opencode_server_at(&path, "x", &stdio("x", &[]));
            assert_eq!(written.is_err(), refused, "writer disagrees about {doc}");
            if refused {
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    doc,
                    "refused edit wrote"
                );
            }
        }

        // OpenCode is preflighted only as a target: a config it would refuse
        // must not block a save that never mentions it.
        assert!(preflight_opencode_upsert(&BTreeSet::from([McpAppType::ClaudeCode])).is_ok());
    }

    #[test]
    fn upsert_writes_a_native_entry_into_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        upsert_opencode_server_at(
            &path,
            "fs",
            &json!({ "type": "stdio", "command": "npx", "args": ["-y", "fs-mcp"], "env": { "ROOT": "/tmp" }, "cwd": "/srv" }),
        )
        .unwrap();
        upsert_opencode_server_at(
            &path,
            "web",
            &json!({ "type": "http", "url": "https://h/mcp", "headers": { "Authorization": "Bearer x" } }),
        )
        .unwrap();
        assert_eq!(
            read_value(&path),
            json!({ "mcp": { "servers": {
                "fs": { "type": "local", "command": ["npx", "-y", "fs-mcp"], "environment": { "ROOT": "/tmp" }, "cwd": "/srv" },
                "web": { "type": "remote", "url": "https://h/mcp", "headers": { "Authorization": "Bearer x" } }
            } } })
        );
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("enabled"), "{text}");
    }

    /// A save is Heph Work wanting the server ON: `disabled` goes, the keys Heph Work
    /// decides follow the spec, and what the user set beyond them stays.
    #[test]
    fn upsert_updates_an_existing_entry_in_place_and_keeps_what_heph_work_does_not_manage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        write(
            &path,
            r#"{
  "mcp": {
    "servers": {
      "fs": {
        "type": "local",
        "command": ["old"],
        "environment": { "OLD": "1" },
        "cwd": "/kept",
        "disabled": true,
        "enabled": true,
        "codemode": false,
        "timeout": { "execution": 60000 },
        "protocol": "auto"
      }
    }
  }
}"#,
        );
        upsert_opencode_server_at(&path, "fs", &stdio("npx", &["fs-mcp"])).unwrap();
        assert_eq!(
            read_value(&path)["mcp"]["servers"]["fs"],
            json!({
                "type": "local",
                "command": ["npx", "fs-mcp"],
                "cwd": "/kept",
                "codemode": false,
                "timeout": { "execution": 60000 },
                "protocol": "auto"
            })
        );

        // Switching transport drops the other transport's keys only.
        upsert_opencode_server_at(
            &path,
            "fs",
            &json!({ "type": "http", "url": "https://h/mcp" }),
        )
        .unwrap();
        assert_eq!(
            read_value(&path)["mcp"]["servers"]["fs"],
            json!({
                "type": "remote",
                "url": "https://h/mcp",
                "codemode": false,
                "timeout": { "execution": 60000 },
                "protocol": "auto"
            })
        );
        assert_eq!(
            read_opencode_servers_at(&path).unwrap()["fs"],
            json!({ "type": "http", "url": "https://h/mcp" })
        );
    }

    /// A 1.x entry of the same id goes in the same edit; its settings move to
    /// the native entry in OpenCode 2's shape, the way OpenCode converts them.
    #[test]
    fn upsert_replaces_a_legacy_entry_and_carries_its_settings_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        write(
            &path,
            &json!({ "mcp": {
                "remote": {
                    "type": "remote",
                    "url": "https://old/mcp",
                    "enabled": false,
                    "transport": "sse",
                    "codemode": false,
                    "timeout": 30000,
                    "oauth": { "clientId": "id", "callbackPort": 1234, "scope": "s" }
                },
                "other": { "type": "local", "command": ["untouched"] },
                "enabled-only": { "enabled": false }
            } })
            .to_string(),
        );
        upsert_opencode_server_at(
            &path,
            "remote",
            &json!({ "type": "http", "url": "https://new/mcp" }),
        )
        .unwrap();
        let mcp = read_value(&path)["mcp"].clone();
        assert!(mcp.get("remote").is_none(), "{mcp}");
        assert_eq!(
            mcp["other"],
            json!({ "type": "local", "command": ["untouched"] })
        );
        assert_eq!(mcp["enabled-only"], json!({ "enabled": false }));
        assert_eq!(
            mcp["servers"]["remote"],
            json!({
                "type": "remote",
                "url": "https://new/mcp",
                "codemode": false,
                "timeout": { "startup": 30000, "catalog": 30000, "execution": 30000 },
                "oauth": { "client_id": "id", "callback_port": 1234, "scope": "s" }
            })
        );
    }

    /// OpenCode 2 has no SSE client: the conversion fails with a message that
    /// says what to do, and nothing is written.
    #[test]
    fn sse_is_refused_for_opencode_with_an_actionable_error() {
        let sse = json!({ "type": "sse", "url": "https://h/sse" });
        let canonical = canonicalize_spec(&sse, "test").unwrap();
        assert!(!app_can_host_spec(McpAppType::OpenCode, &canonical));
        assert!(app_can_host_spec(
            McpAppType::OpenCode,
            &json!({ "type": "http", "url": "https://h/mcp" })
        ));

        let err = canonical_to_opencode_spec(&sse).unwrap_err();
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("errors.opencodeSseUnsupported")
        );
        assert!(err.message.contains("streamable HTTP"), "{}", err.message);

        // Picking OpenCode alone for an SSE server gets the same message.
        let err = no_hostable_app_error(&[McpAppType::OpenCode], &canonical);
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("errors.opencodeSseUnsupported")
        );
        let err = no_hostable_app_error(&[McpAppType::Codex], &canonical);
        assert!(err.i18n_key.is_none());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        assert!(upsert_opencode_server_at(&path, "s", &sse).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn remove_deletes_both_forms_and_never_takes_servers_or_timeout_for_an_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        let original = json!({ "mcp": {
            "timeout": { "catalog": 1000 },
            "servers": {
                "both": { "type": "local", "command": ["native"] },
                "servers": { "type": "local", "command": ["a server named servers"] },
                "off": { "type": "local", "command": ["off"], "disabled": true }
            },
            "both": { "type": "local", "command": ["legacy"] },
            "legacy-off": { "type": "local", "command": ["x"], "enabled": false }
        } });
        write(&path, &original.to_string());

        assert!(remove_opencode_server_at(&path, "both").unwrap());
        let mcp = read_value(&path)["mcp"].clone();
        assert!(
            mcp.get("both").is_none() && mcp["servers"].get("both").is_none(),
            "{mcp}"
        );

        // A server named `servers` is an entry of the map, never the map.
        assert!(remove_opencode_server_at(&path, "servers").unwrap());
        let mcp = read_value(&path)["mcp"].clone();
        assert!(mcp["servers"].get("servers").is_none(), "{mcp}");
        assert!(mcp["servers"].get("off").is_some(), "{mcp}");
        assert_eq!(mcp["timeout"], json!({ "catalog": 1000 }));

        // Switched-off entries are not assignments: removing leaves them be.
        assert!(!remove_opencode_server_at(&path, "off").unwrap());
        assert!(!remove_opencode_server_at(&path, "legacy-off").unwrap());
        assert!(!remove_opencode_server_at(&path, "timeout").unwrap());
        let mcp = read_value(&path)["mcp"].clone();
        assert_eq!(mcp["legacy-off"], original["mcp"]["legacy-off"]);
        assert!(mcp["servers"].get("off").is_some());
    }

    /// The user's comments and formatting outside the entry Heph Work writes
    /// survive both an upsert and a remove.
    #[test]
    fn upsert_and_remove_keep_comments_in_an_opencode_jsonc() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.jsonc");
        let original = r#"{
  // My OpenCode setup.
  "model": "anthropic/claude-sonnet-5-5", // default model
  "mcp": {
    /* servers I rely on */
    "servers": {
      "keep": {
        "type": "remote",
        "url": "https://keep/mcp", // keep this comment
      },
    },
  },
}
"#;
        write(&path, original);
        upsert_opencode_server_at(&path, "added", &stdio("npx", &["added-mcp"])).unwrap();
        let upserted = fs::read_to_string(&path).unwrap();
        for comment in [
            "// My OpenCode setup.",
            "// default model",
            "/* servers I rely on */",
            "// keep this comment",
        ] {
            assert!(upserted.contains(comment), "{comment} lost:\n{upserted}");
        }
        let servers = read_opencode_servers_at(&path).unwrap();
        assert_eq!(
            servers.keys().map(String::as_str).collect::<Vec<_>>(),
            ["added", "keep"]
        );

        assert!(remove_opencode_server_at(&path, "added").unwrap());
        let removed = fs::read_to_string(&path).unwrap();
        for comment in [
            "// My OpenCode setup.",
            "// default model",
            "/* servers I rely on */",
            "// keep this comment",
        ] {
            assert!(removed.contains(comment), "{comment} lost:\n{removed}");
        }
        let value = read_value(&path);
        assert_eq!(value["model"], "anthropic/claude-sonnet-5-5");
        assert_eq!(
            read_opencode_servers_at(&path)
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["keep"]
        );
    }

    /// The file is the one OpenCode reads: `$OPENCODE_CONFIG_DIR` over
    /// `$XDG_CONFIG_HOME/opencode`, `opencode.jsonc` over `opencode.json`.
    #[test]
    fn the_config_path_follows_opencode_config_dir_and_prefers_jsonc() {
        let dir = tempfile::tempdir().unwrap();
        let (xdg, own) = (dir.path().join("xdg"), dir.path().join("own"));
        temp_env::with_vars(
            [
                ("OPENCODE_CONFIG_DIR", None::<&Path>),
                ("XDG_CONFIG_HOME", Some(xdg.as_path())),
            ],
            || {
                assert_eq!(
                    opencode_config_path(),
                    xdg.join("opencode").join("opencode.json")
                )
            },
        );
        write(&own.join("opencode.jsonc"), "{}");
        temp_env::with_vars(
            [
                ("OPENCODE_CONFIG_DIR", Some(own.as_path())),
                ("XDG_CONFIG_HOME", Some(xdg.as_path())),
            ],
            || {
                assert_eq!(opencode_config_path(), own.join("opencode.jsonc"));
                upsert_opencode_server("fs", &json!({ "type": "stdio", "command": "fs-mcp" }))
                    .unwrap();
                assert!(read_opencode_servers().unwrap().contains_key("fs"));
                assert!(
                    !xdg.exists(),
                    "nothing lands in the directory OpenCode skips"
                );
            },
        );
    }
}
