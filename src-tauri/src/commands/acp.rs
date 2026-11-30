use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
#[cfg(feature = "tauri-runtime")]
use tauri::{Manager, State};

use crate::acp::binary_cache;
use crate::acp::custom_registry;
use crate::acp::error::AcpError;
use crate::acp::latest_release;
use crate::acp::manager::ConnectionManager;
use crate::acp::opencode_plugins::{self, PluginList};
use crate::acp::preflight::{self, PreflightResult};
use crate::acp::registry;
use crate::acp::types::{
    AcpAgentInfo, AgentDiagnosticsReport, AgentSkillContent, AgentSkillItem, AgentSkillLayout,
    AgentSkillLocation, AgentSkillScope, AgentSkillsListResult, CodexGranularApproval,
    CodexSandboxSettings, CodexSandboxStructuredConfig, CodexWorkspaceWrite, ConfigStaleKind,
    ConnectionStatus, DiagCheck, DiagLevel, DiagSection, DiagnosticsVerdict, GrokSettings,
    GrokStructuredConfig,
};
#[cfg(feature = "tauri-runtime")]
use crate::acp::types::{ConnectionInfo, ForkResultInfo, PromptInputBlock};
use crate::app_error::AppCommandError;
use crate::db::service::agent_setting_service;
use crate::db::service::model_provider_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

const ACP_AGENTS_UPDATED_EVENT: &str = "app://acp-agents-updated";
const NPM_PREFIX_TIMEOUT: Duration = Duration::from_millis(1500);

static NPM_GLOBAL_PREFIX_CACHE: tokio::sync::OnceCell<PathBuf> = tokio::sync::OnceCell::const_new();

#[derive(Serialize, Clone)]
#[serde(rename_all = "snake_case")]
struct AcpAgentsUpdatedEventPayload {
    reason: &'static str,
    agent_type: Option<AgentType>,
}

pub(crate) fn emit_acp_agents_updated(
    emitter: &EventEmitter,
    reason: &'static str,
    agent_type: Option<AgentType>,
) {
    crate::web::event_bridge::emit_event(
        emitter,
        ACP_AGENTS_UPDATED_EVENT,
        AcpAgentsUpdatedEventPayload { reason, agent_type },
    );
}

const AGENT_INSTALL_EVENT: &str = "app://agent-install";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentInstallEventKind {
    Started,
    Log,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct AgentInstallEvent {
    pub task_id: String,
    pub kind: AgentInstallEventKind,
    pub payload: String,
}

fn emit_agent_install_event(
    emitter: &EventEmitter,
    task_id: &str,
    kind: AgentInstallEventKind,
    payload: impl Into<String>,
) {
    crate::web::event_bridge::emit_event(
        emitter,
        AGENT_INSTALL_EVENT,
        AgentInstallEvent {
            task_id: task_id.to_string(),
            kind,
            payload: payload.into(),
        },
    );
}

fn is_version_like(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_digit()) && value.contains('.')
}

fn normalize_version_candidate(value: &str) -> Option<String> {
    let normalized = value.trim().trim_start_matches('v');
    if is_version_like(normalized) {
        Some(normalized.to_string())
    } else {
        None
    }
}

fn version_from_package_spec(package: &str) -> Option<String> {
    let (_, maybe_version) = package.rsplit_once('@')?;
    let version = maybe_version.trim();
    if version.is_empty() || version.eq_ignore_ascii_case("latest") {
        return None;
    }
    normalize_version_candidate(version)
}

pub(crate) fn package_name_from_spec(package: &str) -> String {
    let normalized = package.trim();
    if normalized.is_empty() {
        return String::new();
    }

    if let Some(index) = normalized.rfind('@') {
        if index > 0 {
            let version_part = normalized[index + 1..].trim();
            if !version_part.is_empty() {
                return normalized[..index].to_string();
            }
        }
    }

    normalized.to_string()
}

/// Validate and normalize a user-supplied custom version for install.
///
/// Stricter than [`normalize_version_candidate`]: tolerates a leading `v`/`V`,
/// then requires the first character to be a digit and the rest to be drawn from
/// `[0-9A-Za-z.-+]` (covers semver pre-release/build metadata and calendar
/// versions like `2026.5.20`). This rejects npm dist-tags (`latest`, `next`) and
/// anything containing whitespace, `@`, or path separators, so the result is
/// safe to interpolate into an npm package spec (`name@<v>`) and to substitute
/// into a binary download URL. Returns the version without the leading `v`.
pub(crate) fn sanitize_custom_version(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let normalized = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut chars = normalized.chars();
    if !chars.next()?.is_ascii_digit() {
        return None;
    }
    // Require a dotted version (e.g. `1.2.3`) so the validator agrees with the
    // detection fallback `version_from_package_spec`, which needs a `.` — and so
    // a "custom version" is a concrete version rather than an npm range (`2`).
    if !normalized.contains('.') {
        return None;
    }
    let all_allowed = normalized
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    all_allowed.then(|| normalized.to_string())
}

/// Build the `npm install -g` spec for an agent.
///
/// `version_override` of `None` or all-whitespace yields the registry-pinned
/// `package` spec unchanged (current behavior). A non-empty override is
/// validated via [`sanitize_custom_version`] and combined with the registry
/// package *name* (its pinned version is dropped) to form `name@<version>`. An
/// override that fails validation is rejected with an error.
fn build_npm_install_spec(
    package: &str,
    version_override: Option<&str>,
) -> Result<String, AcpError> {
    match version_override {
        Some(raw) if !raw.trim().is_empty() => {
            let version = sanitize_custom_version(raw).ok_or_else(|| {
                AcpError::protocol(format!("invalid custom version: {}", raw.trim()))
            })?;
            Ok(format!("{}@{version}", package_name_from_spec(package)))
        }
        _ => Ok(package.to_string()),
    }
}

/// Substitute a custom version into a registry binary download URL by replacing
/// every occurrence of the registry version string. The registry version is
/// embedded in the GitHub release URL (the path tag, and for some agents the
/// asset filename), so a plain replace yields the URL for the requested version
/// — assuming the upstream release reuses the same asset-naming convention.
pub(crate) fn apply_custom_version_to_url(
    url: &str,
    registry_version: &str,
    custom_version: &str,
) -> String {
    url.replace(registry_version, custom_version)
}

/// Check whether an NPX agent's command is spawnable, by the same lookup as
/// [`resolve_npx_command_for`]: PATH, then `~/.local/bin`, then the current npm
/// global prefix, then the agent vendor's own native install. The fallbacks
/// handle GUI environments that don't inherit the user's shell PATH.
///
/// Qoder on Windows resolves further at launch (see [`crate::acp::qoder`]): a
/// wrapper whose target the user overrode through Agent Settings env, or one
/// whose CLI went missing, passes this command-existence gate and reports the
/// specific problem at connect rather than reading as "not installed" here.
pub(crate) async fn is_cmd_available(agent_type: AgentType, cmd: &str) -> bool {
    resolve_npx_command_for(agent_type, cmd).await.is_some()
}

pub(crate) fn resolve_command_on_path(cmd: &str) -> Option<PathBuf> {
    which::which(cmd).ok()
}

/// Resolve a binary agent's user-installed CLI (e.g. `cursor-agent` from
/// Cursor's official install script, a brew `opencode`, or a custom agent's
/// own tool). Every binary agent may fall back to this when nothing is
/// cached — the managed cache always wins, the system CLI only fills the
/// gap, mirroring how npx agents already prefer a PATH install at launch.
/// Checks PATH first, then `~/.local/bin` — a common install-script target
/// a macOS GUI app's PATH typically lacks. [`resolve_npx_command`] runs these
/// same two steps before the npm global prefix, so an npx agent's official
/// installer copy (Hermes) is found the same way.
pub(crate) fn resolve_system_agent_binary(cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_command_on_path(cmd) {
        return Some(path);
    }
    let cand = home_dir_or_default()
        .join(".local")
        .join("bin")
        .join(binary_cache::executable_file_name(cmd));
    cand.is_file().then_some(cand)
}

/// [`resolve_system_agent_binary`] plus the agent's own installer directories
/// (see [`registry::binary_system_dirs`]).
///
/// The agent-aware form exists because a vendor installer can target a
/// directory that is neither on PATH nor `~/.local/bin` — OpenCode's is
/// `~/.opencode/bin` — and appending it to the shell rc does not help a desktop
/// app launched from Finder or the Dock. Ordered last, so a heph-work-managed copy
/// and anything genuinely on PATH still win.
pub(crate) fn resolve_system_agent_binary_for(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_system_agent_binary(cmd) {
        return Some(path);
    }
    resolve_system_agent_installer_binary(agent_type, cmd, &home_dir_or_default())
}

fn resolve_system_agent_installer_binary(
    agent_type: AgentType,
    cmd: &str,
    home: &Path,
) -> Option<PathBuf> {
    let exe = binary_cache::executable_file_name(cmd);
    registry::binary_system_dirs(agent_type)
        .iter()
        .find_map(|dir| {
            let cand = home.join(dir).join(&exe);
            if cand.is_file() {
                return Some(cand);
            }
            // The official Windows installer ships a cmd shim, not mcode.exe.
            // PATH/PATHEXT handles it above; GUI launches also need this fallback.
            #[cfg(windows)]
            if agent_type == AgentType::MiniMaxCode {
                let shim = home.join(dir).join("mcode.cmd");
                if shim.is_file() {
                    return Some(shim);
                }
            }
            None
        })
}

/// Resolve the VENDOR CLI wrapped by an ACP adapter agent (`claude`, `codex`
/// — see [`registry::acp_adapter_relation`]). Heph Work never launches this: it is
/// probed purely so preflight/diagnostics can say "we found your own CLI, but
/// it doesn't speak ACP" instead of a bare "not installed".
///
/// Widest resolution of the three probes, because a false negative here loses
/// the most convincing evidence: everything [`resolve_npx_command`] checks
/// (PATH, `~/.local/bin`, the npm global prefix), then the vendor installers'
/// own dirs.
pub(crate) async fn resolve_vendor_cli(cmd: &str, extra_dirs: &[&str]) -> Option<PathBuf> {
    if let Some(path) = resolve_npx_command(cmd).await {
        return Some(path);
    }
    let exe = if cfg!(windows) {
        format!("{cmd}.exe")
    } else {
        cmd.to_string()
    };
    let home = home_dir_or_default();
    extra_dirs.iter().find_map(|dir| {
        let cand = home.join(dir).join(&exe);
        cand.is_file().then_some(cand)
    })
}

/// Resolve the `uvx` (uv tool runner) executable used to launch Python ACP
/// agents (e.g. Hermes). Checks PATH first (respecting a user's own `uv`),
/// then Heph Work's managed uv cache, then the common install locations the
/// official `uv` installer / cargo use (`~/.local/bin`, `~/.cargo/bin`).
pub(crate) fn resolve_uvx_command() -> Option<PathBuf> {
    if let Some(path) = resolve_command_on_path("uvx") {
        return Some(path);
    }
    if let Some(path) = crate::acp::binary_cache::find_cached_uv_tool("uvx") {
        return Some(path);
    }
    let exe = if cfg!(windows) { "uvx.exe" } else { "uvx" };
    let home = home_dir_or_default();
    for dir in [home.join(".local").join("bin"), home.join(".cargo").join("bin")] {
        let cand = dir.join(exe);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Whether a `Uvx` agent can actually be launched on this machine right now:
/// the `uvx` runner is resolvable (Heph Work auto-provisions it on install, so this
/// holds post-prepare), or the agent's own CLI is on PATH (system fallback).
/// The connect gate (`verify_agent_installed`) and the Settings status/list
/// paths all use this so they agree on readiness. Note: the prepared-version
/// marker is deliberately NOT consulted here — it records what was fetched (for
/// the installed-version badge), not whether the launcher is currently present.
fn uvx_agent_launchable(system_cmd: Option<(&'static str, &'static [&'static str])>) -> bool {
    resolve_uvx_command().is_some()
        || system_cmd
            .map(|(c, _)| resolve_command_on_path(c).is_some())
            .unwrap_or(false)
}

/// The `uvx` flags that pin the interpreter for a `Uvx` agent, inserted before
/// `--from`. Returns `["--python", <ver>]` when the distribution sets a
/// `python` pin, else an empty vec. Centralizes the pin so every uvx invocation
/// (launch, prewarm, setup/model guidance) stays consistent.
pub(crate) fn uvx_python_args(python: Option<&str>) -> Vec<String> {
    match python {
        Some(ver) => vec!["--python".to_string(), ver.to_string()],
        None => Vec::new(),
    }
}

/// The version to display for a `Uvx` agent, shared by `detect_local_version`
/// and the status/list paths so they can't disagree: Heph Work's prepared marker
/// first, then the package's console script on PATH, then the system-fallback
/// command a launch would actually use (a pipx / `uv tool install` CLI).
async fn uvx_displayed_version(
    agent_type: AgentType,
    cmd: &str,
    system_cmd: Option<(&'static str, &'static [&'static str])>,
) -> Option<String> {
    let mut version = binary_cache::uvx_prepared_version(agent_type);
    if version.is_none() {
        let bin = resolve_command_on_path(cmd)
            .or_else(|| system_cmd.and_then(|(c, _)| resolve_command_on_path(c)));
        if let Some(bin) = bin {
            version = system_probed_version(agent_type, &bin, None).await;
        }
    }
    version
}

/// Pre-fetch a `Uvx` agent's pinned package into uvx's cache by running
/// `uvx --from <package> <cmd> --version`, so the first real connect doesn't
/// pay the download cost. Streams progress to the install event stream.
async fn prewarm_uvx_agent(
    agent_name: &str,
    package: &str,
    cmd: &str,
    python: Option<&str>,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    // uv must already be installed; provision it separately via the "Install
    // uv" preflight action. We deliberately do NOT auto-install it here so the
    // two steps stay separate — the Settings UI disables this agent-install
    // action until uv is ready, so a normal user never reaches this error.
    let uvx = resolve_uvx_command().ok_or_else(|| {
        AcpError::SdkNotInstalled("uv is not installed; install the uv runtime first".to_string())
    })?;
    let python_args = uvx_python_args(python);
    let python_display = if python_args.is_empty() {
        String::new()
    } else {
        format!("{} ", python_args.join(" "))
    };
    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("$ uvx {python_display}--from {package} {cmd} --version"),
    );
    let output = crate::process::tokio_command(&uvx)
        .args(&python_args)
        .arg("--from")
        .arg(package)
        .arg(cmd)
        .arg("--version")
        .output()
        .await
        .map_err(|e| AcpError::SpawnFailed(format!("failed to run uvx: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines().chain(stdout.lines()) {
        if !line.trim().is_empty() {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                line.to_string(),
            );
        }
    }
    if !output.status.success() {
        return Err(AcpError::protocol(format!(
            "uvx prepare for {agent_name} failed: {}",
            stderr.lines().last().unwrap_or("unknown error")
        )));
    }
    Ok(())
}

/// Resolve a command the way an npx agent's command resolves, short of the
/// agent-specific last step [`resolve_npx_command_for`] adds: PATH, then
/// `~/.local/bin` (both via [`resolve_system_agent_binary`]), then the current
/// npm global prefix.
///
/// Both fallbacks cover an app PATH that lacks the user's shell PATH.
/// `~/.local/bin` goes first on purpose: when neither copy is on the app's
/// PATH, a vendor's official installer copy (which targets `~/.local/bin`)
/// beats an npm copy, as it typically does in a terminal where the installer
/// put `~/.local/bin` first on PATH. See the Hermes "Launch preference" note
/// in `acp/registry.rs`. [`NpxCommandResolver::resolve_cmd`] must keep the
/// same order.
pub(crate) async fn resolve_npx_command(cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_system_agent_binary(cmd) {
        return Some(path);
    }
    resolve_npx_command_from_current_npm_prefix(cmd).await
}

/// [`resolve_npx_command`] plus the copy the agent vendor's own native
/// installer keeps in a directory of its own (see [`npx_native_install`]).
///
/// Connect, launch, status, list, diagnostics and version detection all take
/// an npx agent's command from here, so they agree on whether it is installed.
/// Ordered last, so anything on PATH, an official-installer copy in
/// `~/.local/bin` and the npm copy Heph Work manages all still win.
pub(crate) async fn resolve_npx_command_for(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_npx_command(cmd).await {
        return Some(path);
    }
    npx_native_install(agent_type, cmd)
}

/// The native-installer copy of an npx agent's command, for the agents whose
/// vendor also ships an installer of its own that puts the command where no
/// other probe looks.
fn npx_native_install(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    match agent_type {
        AgentType::Grok => grok_native_install(&home_dir_or_default(), cmd),
        _ => None,
    }
}

/// `grok` as Grok's own installers leave it: `x.ai/cli/install.sh` and
/// `install.ps1` put it in `~/.grok/bin`, then only add that directory to the
/// shell rc or the Windows user PATH. An app that was already running, or that
/// a launcher started with the environment from before the install, never sees
/// that PATH, and on Windows nothing lands in `~/.local/bin` either, so without
/// this a working native install reads as not installed.
///
/// `@xai-official/grok`'s npm package writes its binary to the same place, and
/// `npm uninstall -g` leaves that copy behind. An npm-installed Grok resolves
/// through the npm prefix like every other npx agent, and counting its copy
/// would keep Grok installed after Heph Work uninstalls it, so that copy does not
/// count here. Grok records which installer owns `~/.grok/bin` as
/// `[cli].installer` in the `config.toml` beside it: `"internal"` from its own
/// installers, `"npm"` from the npm package's postinstall. Where npm skipped
/// that postinstall (npm 12 blocks install scripts it was not told to allow,
/// and `ignore-scripts` skips them), the package's launcher unpacks the binary
/// on its first run and records nothing; with no record, the copy is told
/// apart by where its build lives ([`is_grok_npm_copy`]).
///
/// Only the default location is probed. A `GROK_BIN_DIR` or `GROK_HOME`
/// relocation is not followed.
fn grok_native_install(home: &Path, cmd: &str) -> Option<PathBuf> {
    let grok_dir = home.join(".grok");
    let bin_dir = grok_dir.join("bin");
    let cand = bin_dir.join(binary_cache::executable_file_name(cmd));
    if !cand.is_file() {
        return None;
    }
    let installer = fs::read_to_string(grok_dir.join("config.toml"))
        .ok()
        .and_then(|raw| raw.parse::<toml::Table>().ok())
        .and_then(|table| {
            table
                .get("cli")?
                .as_table()?
                .get("installer")?
                .as_str()
                .map(str::to_string)
        });
    let npm_copy = match installer.as_deref() {
        Some(installer) => installer == "npm",
        None => is_grok_npm_copy(&bin_dir, &cand, cmd),
    };
    (!npm_copy).then_some(cand)
}

/// Whether `cand`, `<cmd>` in `bin_dir` (`~/.grok/bin`), is laid out as
/// `@xai-official/grok`'s npm scripts leave it: they unpack the build beside it
/// as `<cmd>-<version>` (with `.exe` on Windows) and make `cand` a symlink to
/// that bare name, or on Windows a copy of that file. Grok's own installers and
/// its updater keep their builds in `~/.grok/downloads` and link or copy `cand`
/// from there.
fn is_grok_npm_copy(bin_dir: &Path, cand: &Path, cmd: &str) -> bool {
    let prefix = format!("{cmd}-");
    // As the npm scripts' own cleanup matches their builds: a digit right after
    // the prefix, which leaves out `grok-pager-<version>`.
    let is_build = |name: &std::ffi::OsStr| {
        name.to_str()
            .and_then(|name| name.strip_prefix(prefix.as_str()))
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    };
    if let Ok(target) = fs::read_link(cand) {
        let mut parts = target.components();
        return matches!(
            (parts.next(), parts.next()),
            (Some(std::path::Component::Normal(name)), None) if is_build(name)
        );
    }
    let Ok(len) = fs::metadata(cand).map(|meta| meta.len()) else {
        return false;
    };
    fs::read_dir(bin_dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            is_build(&entry.file_name())
                && entry
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == len)
        })
}

#[derive(Default)]
struct NpxCommandResolver {
    per_cmd_cache: HashMap<String, Option<PathBuf>>,
    request_npm_prefix: Option<Option<PathBuf>>,
}

impl NpxCommandResolver {
    /// [`resolve_npx_command_for`] for the list path, which asks about every
    /// npx agent at once: the npm prefix is probed at most once per request,
    /// and each command is resolved at most once.
    async fn resolve_for_list(&mut self, agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
        // Outside the per-command cache, which is keyed by the command alone:
        // whether a native-installer copy counts depends on the agent asking.
        self.resolve_cmd(cmd)
            .await
            .or_else(|| npx_native_install(agent_type, cmd))
    }

    async fn resolve_cmd(&mut self, cmd: &str) -> Option<PathBuf> {
        if let Some(cached) = self.per_cmd_cache.get(cmd) {
            return cached.clone();
        }

        let resolved = if let Some(path) = resolve_system_agent_binary(cmd) {
            Some(path)
        } else {
            let prefix = if let Some(prefix) = &self.request_npm_prefix {
                prefix.clone()
            } else {
                let resolved_prefix = cached_npm_global_prefix().await;
                self.request_npm_prefix = Some(resolved_prefix.clone());
                resolved_prefix
            };
            prefix.and_then(|p| resolve_npx_command_from_npm_prefix(cmd, &p))
        };

        self.per_cmd_cache.insert(cmd.to_string(), resolved.clone());
        resolved
    }
}

async fn resolve_npx_command_from_current_npm_prefix(cmd: &str) -> Option<PathBuf> {
    let prefix = cached_npm_global_prefix().await?;
    resolve_npx_command_from_npm_prefix(cmd, &prefix)
}

pub(crate) async fn cached_npm_global_prefix() -> Option<PathBuf> {
    cached_npm_global_prefix_with(&NPM_GLOBAL_PREFIX_CACHE, resolve_current_npm_global_prefix).await
}

async fn cached_npm_global_prefix_with<F, Fut>(
    cache: &tokio::sync::OnceCell<PathBuf>,
    resolve: F,
) -> Option<PathBuf>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<PathBuf>>,
{
    if let Some(prefix) = cache.get() {
        return Some(prefix.clone());
    }

    let resolved = resolve().await?;
    match cache.set(resolved.clone()) {
        Ok(()) => Some(resolved),
        Err(_) => cache.get().cloned(),
    }
}

async fn resolve_current_npm_global_prefix() -> Option<PathBuf> {
    let npm_path = which::which("npm").ok()?;
    let mut cmd = crate::process::tokio_command(npm_path);
    cmd.arg("prefix").arg("-g").kill_on_drop(true);
    let output = tokio::time::timeout(NPM_PREFIX_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    npm_global_prefix_from_stdout(&output.stdout)
}

fn npm_global_prefix_from_stdout(stdout: &[u8]) -> Option<PathBuf> {
    let stdout_text = String::from_utf8_lossy(stdout);
    let prefix = stdout_text.lines().next()?.trim();
    if prefix.is_empty() {
        return None;
    }
    Some(PathBuf::from(prefix))
}

fn npm_prefix_bin_dir(prefix: &Path) -> PathBuf {
    if cfg!(windows) {
        prefix.to_path_buf()
    } else {
        prefix.join("bin")
    }
}

fn resolve_npx_command_from_npm_prefix(cmd: &str, prefix: &Path) -> Option<PathBuf> {
    let bin_dir = npm_prefix_bin_dir(prefix);

    #[cfg(windows)]
    let candidates = [
        bin_dir.join(format!("{cmd}.cmd")),
        bin_dir.join(format!("{cmd}.exe")),
        bin_dir.join(cmd),
    ];

    #[cfg(not(windows))]
    let candidates = [bin_dir.join(cmd)];

    candidates
        .into_iter()
        .find(|path| is_npm_command_candidate(path))
}

#[cfg(windows)]
fn is_npm_command_candidate(path: &Path) -> bool {
    path.is_file()
}

#[cfg(not(windows))]
fn is_npm_command_candidate(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.is_file()
        && path
            .metadata()
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

/// The refusal every install / upgrade / uninstall entry point returns for a
/// [`registry::AgentDistribution::System`] agent. The Settings page never
/// offers those actions for one (it has no version card to hang them on), so
/// this is the backstop for a direct API call — and it names where the user
/// CAN manage the install instead of a bare "unsupported".
fn system_agent_is_user_managed(name: &str, install_url: &str) -> AcpError {
    AcpError::protocol(format!(
        "{name} is installed and updated by its own installer ({install_url}); \
         Heph Work launches that install and does not install, upgrade or remove it"
    ))
}

/// Verify that the agent SDK / binary is installed and usable.
///
/// This is the pre-spawn guard used by the session-page connect path:
/// the session page must NEVER trigger a download or install, so if the
/// agent isn't ready we return `AcpError::SdkNotInstalled` immediately
/// and let the frontend prompt the user to install from Agent Settings.
///
/// For NPX agents: checks the command is spawnable in this process environment.
/// For Binary agents: checks platform support and that the binary is
/// already cached locally.
pub(crate) async fn verify_agent_installed(agent_type: AgentType) -> Result<(), AcpError> {
    let meta = registry::get_agent_meta(agent_type);
    match meta.distribution {
        registry::AgentDistribution::Npx { cmd, .. } => {
            if !is_cmd_available(agent_type, cmd).await {
                // INVARIANT: the substring "is not installed" is matched
                // verbatim by the frontend catch block in
                // `src/contexts/acp-connections-context.tsx` to surface a
                // localized install prompt. Do not change the wording.
                return Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )));
            }
            Ok(())
        }
        registry::AgentDistribution::Binary { cmd, platforms, .. } => {
            let platform = registry::current_platform();
            if !platforms.iter().any(|p| p.platform == platform) {
                return Err(AcpError::PlatformNotSupported(format!(
                    "{} is not available on {platform}",
                    meta.name
                )));
            }
            // Accept any cached version — the Settings page will still
            // surface "upgrade available" for stale caches via its own
            // version-badge flow. A user-installed CLI also counts, the same
            // fallback `build_agent` launches with.
            let launchable = binary_cache::find_best_cached_binary_for_agent(agent_type, cmd)?
                .is_some()
                || resolve_system_agent_binary_for(agent_type, cmd).is_some();
            if !launchable {
                // INVARIANT: see note above — "is not installed" is a
                // stable substring the frontend matches against.
                return Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )));
            }
            Ok(())
        }
        registry::AgentDistribution::Uvx { system_cmd, .. } => {
            // Launchable when uvx is resolvable (Heph Work auto-provisions it on
            // install, so this holds post-prepare) or the agent's own CLI is on
            // PATH. Kept consistent with the Settings status/list paths via the
            // shared helper, so connect and the UI never disagree on readiness.
            if uvx_agent_launchable(system_cmd) {
                Ok(())
            } else {
                Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )))
            }
        }
        registry::AgentDistribution::System { cmd, .. } => {
            // The same resolution `build_agent` launches with; there is no
            // cache to consult. INVARIANT: see note above — "is not installed"
            // is a stable substring the frontend matches against.
            if resolve_system_agent_binary_for(agent_type, cmd).is_some() {
                Ok(())
            } else {
                Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )))
            }
        }
    }
}

/// Detect the actual installed version of an npm global package by running
/// `npm list -g <package_name> --json` and parsing the JSON output.
///
/// Checks both the system global prefix and the user-local prefix
/// (`~/.heph-work/npm-global/`) so packages installed via the EACCES fallback are
/// found as well.
///
/// `pub(crate)` so env diagnostics can report the installed version it sees
/// (which covers both prefixes, unlike the connect-gate `resolve_npx_command`).
pub(crate) async fn detect_npm_global_version(package_name: &str) -> Option<String> {
    let npm_path = which::which("npm").ok()?;

    // Try the default global prefix first.
    if let Some(v) = npm_list_version(&npm_path, package_name, None).await {
        return Some(v);
    }

    // Fallback: check the user-local prefix.
    if let Some(prefix) = crate::process::user_npm_prefix() {
        if prefix.exists() {
            return npm_list_version(&npm_path, package_name, Some(&prefix)).await;
        }
    }

    None
}

/// Run `npm list -g <package_name> --json [--prefix=<p>]` and extract the
/// installed version string.
async fn npm_list_version(
    npm_path: &std::path::Path,
    package_name: &str,
    prefix: Option<&std::path::Path>,
) -> Option<String> {
    let mut cmd = crate::process::tokio_command(npm_path);
    cmd.arg("list")
        .arg("-g")
        .arg(package_name)
        .arg("--json")
        .arg("--depth=0");
    if let Some(p) = prefix {
        cmd.arg(format!("--prefix={}", p.display()));
    }
    // `kill_on_drop` so a caller that bounds this with `tokio::time::timeout`
    // (e.g. env diagnostics) actually terminates a hung `npm list` child rather
    // than orphaning it. No effect on the normal path, which awaits to completion.
    cmd.kill_on_drop(true);
    let output = cmd.output().await.ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(&stdout).ok()?;
    let version = json
        .get("dependencies")?
        .get(package_name)?
        .get("version")?
        .as_str()?;
    normalize_version_candidate(version)
}

async fn detect_local_version(agent_type: AgentType) -> Option<String> {
    let meta = registry::get_agent_meta(agent_type);
    match meta.distribution {
        registry::AgentDistribution::Npx { cmd, package, .. } => {
            let resolved = resolve_npx_command_for(agent_type, cmd).await?;
            // Try `npm list -g <package_name> --json` to get the real installed version.
            let pkg_name = package_name_from_spec(package);
            let mut version = detect_npm_global_version(&pkg_name).await;
            // Same system-install probe the status/list paths run (covers
            // installs npm can't see: bun/pnpm globals, brew, …), so this
            // detection agrees with them (a disagreement here clears/flips
            // the persisted version back and forth).
            if version.is_none() {
                version = system_probed_version(agent_type, &resolved, Some(package)).await;
            }
            version
        }
        registry::AgentDistribution::Binary { cmd, dir_entry, .. } => {
            let cached = binary_cache::detect_installed_version(agent_type, cmd)
                .ok()
                .flatten();
            if cached.is_some() {
                return cached;
            }
            // A user-installed CLI (no Heph Work cache) still reports a version
            // via `<cmd> --version` (e.g. cursor-agent → "2026.07.20-8cc9c0b").
            // Mirrors the status/list paths — missing a fallback here would
            // CLEAR the persisted system version below and the next list
            // would write it back, churning events forever.
            if dir_entry.is_some() {
                return system_dir_agent_version(cmd).await;
            }
            let bin = resolve_system_agent_binary_for(agent_type, cmd)?;
            system_probed_version(agent_type, &bin, None).await
        }
        registry::AgentDistribution::Uvx {
            cmd, system_cmd, ..
        } => uvx_displayed_version(agent_type, cmd, system_cmd).await,
        registry::AgentDistribution::System { cmd, .. } => {
            let bin = resolve_system_agent_binary_for(agent_type, cmd)?;
            system_probed_version(agent_type, &bin, None).await
        }
    }
}

// ============================================================================
// Environment diagnostics (`acp_env_diagnostics`)
//
// Runs a set of READ-ONLY probes IN THE APP PROCESS (so they reflect the PATH
// the GUI app actually sees — which differs from the user's terminal PATH and
// is the root of most "installed but shows not-installed" reports). Never
// mutates PATH; never dumps arbitrary env (only a safe whitelist, redacted).
// Split into an impure `collect_diag_inputs` and a pure `build_report` so the
// verdict heuristic and rendering are unit-testable without shelling out.
// ============================================================================

/// Per-probe timeout for the external commands diagnostics runs.
const DIAG_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Env var keys whose *values* are safe to surface in a copyable report. Chosen
/// so none carry credentials; still run through [`redact_secret`] defensively.
const DIAG_SAFE_ENV_KEYS: &[&str] = &[
    "SHELL",
    "NVM_DIR",
    "FNM_DIR",
    "FNM_MULTISHELL_PATH",
    "VOLTA_HOME",
    "ASDF_DATA_DIR",
    "MISE_DATA_DIR",
    "N_PREFIX",
    "HOMEBREW_PREFIX",
    "npm_config_prefix",
    "LANG",
];

/// Mask a value that may contain a secret, keyed on the env var *name*. If the
/// name looks credential-bearing the value is partially masked; otherwise it is
/// returned verbatim. Multibyte-safe (masks by `char`, mirroring the approach in
/// `models::model_provider::mask_api_key`) so it never panics on a UTF-8 value.
fn redact_secret(key: &str, value: &str) -> String {
    let lower = key.to_ascii_lowercase();
    let secretish = ["key", "token", "secret", "password", "passwd", "auth", "credential"]
        .iter()
        .any(|needle| lower.contains(needle));
    if !secretish {
        return value.to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    if len == 0 {
        return String::new();
    }
    if len <= 8 {
        return "•".repeat(len);
    }
    let first: String = chars[..2].iter().collect();
    let last: String = chars[len - 2..].iter().collect();
    format!("{first}{}{last}", "•".repeat(len.saturating_sub(4).min(16)))
}

/// npm places a package's bin as `<cmd>.cmd` on Windows, bare `<cmd>` elsewhere.
fn diag_exe_name(cmd: &str) -> String {
    if cfg!(windows) {
        format!("{cmd}.cmd")
    } else {
        cmd.to_string()
    }
}

#[derive(Default, Clone)]
struct CmdProbe {
    /// Absolute path `which` resolved to, if any (same resolution the connect
    /// gate uses).
    path: Option<String>,
    /// First `--version`/`-v` output line, if the command ran.
    version: Option<String>,
}

#[derive(Default, Clone)]
struct AgentDiag {
    name: String,
    cmd: String,
    distribution: &'static str,
    package: Option<String>,
    node_required: Option<String>,
    /// Distribution-appropriate launchability, mirroring `verify_agent_installed`:
    /// npx → `resolve_npx_command`; binary → cached/system binary; uvx →
    /// `uvx_agent_launchable`. `None` = the agent cannot launch right now. This
    /// (NOT `resolve_npx`) is what the verdict uses for non-npx agents, so a
    /// working cached-binary / uvx agent is not misreported as node-missing.
    launchable: Option<String>,
    /// `resolve_npx_command(cmd)` — the resolution the new-session page gates on
    /// (npx agents only; `None` for binary/uvx).
    resolve_npx: Option<String>,
    /// `<npm prefix -g>/bin/<cmd>` when it exists.
    system_prefix_bin: Option<String>,
    /// `~/.heph-work/npm-global/bin/<cmd>` (EACCES fallback) when it exists.
    user_prefix_bin: Option<String>,
    /// Homebrew global bin (`/opt/homebrew/bin/<cmd>` etc.) when it exists (macOS).
    homebrew_bin: Option<String>,
    /// Version of the selected CLI for Windows Qoder; npm globals otherwise.
    detected_version: Option<String>,
    /// `agent_setting.installed_version` recorded in the DB.
    db_version: Option<String>,
    /// Set only for ACP *adapter* agents (Claude Code, Codex): the vendor CLI
    /// the user probably already installed, which Heph Work does NOT launch. See
    /// [`registry::acp_adapter_relation`].
    adapter: Option<AdapterProbe>,
}

/// The vendor CLI behind an adapter agent, probed so the report can say "we
/// found your own `claude`, but Heph Work launches `claude-agent-acp`" instead of a
/// bare "not installed" the user reads as plain wrong.
#[derive(Default, Clone)]
struct AdapterProbe {
    /// e.g. "claude".
    native_cmd: String,
    /// Where the vendor CLI resolved, if anywhere.
    native_path: Option<String>,
    /// First `--version` line of the vendor CLI (bounded probe).
    native_version: Option<String>,
    /// Config dir shared by the vendor CLI and the adapter.
    shared_config_dir: String,
}

#[derive(Default, Clone)]
struct TerminalProbe {
    /// The login-shell probe actually ran and produced output.
    ran: bool,
    /// Dirs in the login-shell PATH that are ABSENT from the app PATH — the
    /// smoking gun for a GUI PATH gap.
    extra_dirs: Vec<String>,
    /// `command -v <cmd>` result in the login shell.
    cmd_resolved: Option<String>,
    /// Why the probe didn't run (Windows / no `$SHELL` / timeout).
    note: Option<String>,
}

#[derive(Default, Clone)]
struct DiagInputs {
    os: String,
    arch: String,
    app_version: String,
    app_path: Vec<String>,
    path_logs: Vec<String>,
    node: CmdProbe,
    npm: CmdProbe,
    npx: CmdProbe,
    npm_prefix_g: Option<String>,
    npm_prefix_g_ms: u128,
    npm_root_g: Option<String>,
    npm_config_prefix: Option<String>,
    cached_prefix: Option<String>,
    /// (candidate bin dir, whether it contains a `node` binary).
    node_candidates: Vec<(String, bool)>,
    selected_node_dir: Option<String>,
    safe_env: Vec<(String, String)>,
    agent: Option<AgentDiag>,
    terminal: TerminalProbe,
}

/// Run a command with a timeout and return its first non-empty stdout line.
async fn diag_run(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = crate::process::tokio_command(program);
    cmd.args(args).kill_on_drop(true);
    let out = tokio::time::timeout(DIAG_PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().find_map(|l| {
        let t = l.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}

/// Resolve a command on the app PATH and probe its version.
async fn diag_cmd_probe(cmd: &str, version_args: &[&str]) -> CmdProbe {
    let path = resolve_command_on_path(cmd);
    let version = match &path {
        Some(p) => diag_run(p, version_args).await,
        None => None,
    };
    CmdProbe {
        path: path.map(|p| p.to_string_lossy().to_string()),
        version,
    }
}

/// Major version from `v20.11.1` / `20.11.1`.
fn parse_node_major(v: &str) -> Option<u64> {
    v.trim().trim_start_matches('v').split('.').next()?.parse().ok()
}

/// Whether the active Node.js `current` (`v20.11.1` / `20.11.1`) meets an
/// agent's floor `required`, or `None` when either version is unreadable.
///
/// Compared on the whole `major.minor.patch`, as the launch preflight does
/// (`acp::preflight::parse_node_version`), so the two never disagree. They did
/// when this read majors only: a floor inside a major — codex-acp 2.2's 20.3.0,
/// which is where `AbortSignal.any` (called on every prompt) first exists,
/// Kimi's 22.19.0, OpenClaw's 24.16.0 — passed Node 20.2 / 22.18 / 24.15 here
/// while preflight's `node_version` check failed them. Majors are only the
/// fallback for a version that does not parse whole.
fn node_meets_requirement(current: &str, required: &str) -> Option<bool> {
    use crate::acp::preflight::parse_node_version;
    if let (Some(cur), Some(req)) = (parse_node_version(current), parse_node_version(required)) {
        return Some(cur >= req);
    }
    Some(parse_node_major(current)? >= parse_node_major(required)?)
}

/// Compare the user's login-shell PATH against the app PATH. Unix-only; on
/// Windows it returns a note (npm bins there are `.cmd` in the prefix root and a
/// robust login-shell probe is out of scope for v1).
#[cfg(not(windows))]
async fn diag_terminal_probe(cmd: &str, app_path: &[String]) -> TerminalProbe {
    let mut probe = TerminalProbe::default();
    let shell = match std::env::var("SHELL") {
        Ok(s) if !s.trim().is_empty() => s,
        _ => {
            probe.note = Some("$SHELL not set".to_string());
            return probe;
        }
    };
    // `cmd` is a static registry command name — no shell metacharacters.
    let script =
        format!("printf 'HEPH_WORK_PATH=%s\\n' \"$PATH\"; command -v {cmd} 2>/dev/null || true");
    let mut c = crate::process::tokio_command(&shell);
    c.arg("-lic").arg(&script).kill_on_drop(true);
    let out = match tokio::time::timeout(DIAG_PROBE_TIMEOUT, c.output()).await {
        Ok(Ok(o)) => o,
        _ => {
            probe.note = Some("login shell probe timed out or failed".to_string());
            return probe;
        }
    };
    probe.ran = true;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut term_path: Option<String> = None;
    for line in stdout.lines() {
        if let Some(p) = line.strip_prefix("HEPH_WORK_PATH=") {
            term_path = Some(p.to_string());
        } else if line.starts_with('/') && probe.cmd_resolved.is_none() {
            probe.cmd_resolved = Some(line.trim().to_string());
        }
    }
    if let Some(tp) = term_path {
        let app_set: std::collections::HashSet<&str> = app_path.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        probe.extra_dirs = tp
            .split(':')
            .filter(|d| !d.is_empty() && !app_set.contains(*d))
            .filter(|d| seen.insert(d.to_string()))
            .map(String::from)
            .collect();
    }
    probe
}

#[cfg(windows)]
async fn diag_terminal_probe(_cmd: &str, _app_path: &[String]) -> TerminalProbe {
    TerminalProbe {
        note: Some("Windows: compare PATH manually in PowerShell".to_string()),
        ..Default::default()
    }
}

/// Per-agent resolution probes (the core signals for the not-installed symptom).
async fn collect_agent_diag(
    db: &AppDatabase,
    agent_type: AgentType,
    npm_prefix_g: Option<&str>,
) -> AgentDiag {
    let meta = registry::get_agent_meta(agent_type);

    let db_version = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .ok()
        .flatten()
        .and_then(|m| m.installed_version);

    let mut diag = AgentDiag {
        name: meta.name.to_string(),
        db_version,
        ..Default::default()
    };

    // Each distribution resolves launchability differently — mirror the exact
    // gates `verify_agent_installed` uses so the report agrees with connect.
    match meta.distribution {
        registry::AgentDistribution::Npx {
            cmd,
            package,
            node_required,
            ..
        } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "npx";
            diag.package = Some(package.to_string());
            diag.node_required = node_required.map(str::to_string);

            let resolve_npx = resolve_npx_command_for(agent_type, cmd)
                .await
                .map(|p| p.to_string_lossy().to_string());
            diag.launchable = resolve_npx.clone();

            diag.system_prefix_bin = npm_prefix_g.and_then(|p| {
                let cand = npm_prefix_bin_dir(Path::new(p)).join(diag_exe_name(cmd));
                cand.is_file().then(|| cand.to_string_lossy().to_string())
            });
            diag.user_prefix_bin = crate::process::user_npm_prefix().and_then(|prefix| {
                let cand = npm_prefix_bin_dir(&prefix).join(diag_exe_name(cmd));
                cand.is_file().then(|| cand.to_string_lossy().to_string())
            });
            diag.homebrew_bin = if cfg!(target_os = "macos") {
                ["/opt/homebrew/bin", "/usr/local/bin"].iter().find_map(|d| {
                    let cand = Path::new(d).join(diag_exe_name(cmd));
                    cand.is_file().then(|| cand.to_string_lossy().to_string())
                })
            } else {
                None
            };
            // `npm list` can hang on a stalled global prefix; bound it (the child
            // is killed on drop via `npm_list_version`'s `kill_on_drop`).
            diag.detected_version = tokio::time::timeout(
                DIAG_PROBE_TIMEOUT,
                detect_npm_global_version(&package_name_from_spec(package)),
            )
            .await
            .ok()
            .flatten();

            // Adapter agents only: locate the vendor CLI the user installed
            // themselves. Unlike preflight (path-only, runs on every Settings
            // open) this report is on demand, so it can afford `--version` —
            // naming the exact build is what makes "we DID see your CLI" land.
            if let Some(relation) = registry::acp_adapter_relation(agent_type) {
                let native_path = resolve_vendor_cli(relation.native_cmd, relation.extra_dirs).await;
                let native_version = match &native_path {
                    Some(p) => diag_run(p, &["--version"]).await,
                    None => None,
                };
                diag.adapter = Some(AdapterProbe {
                    native_cmd: relation.native_cmd.to_string(),
                    native_path: native_path.map(|p| p.to_string_lossy().to_string()),
                    native_version,
                    shared_config_dir: relation.shared_config_dir.to_string(),
                });
            }
        }
        registry::AgentDistribution::Binary { cmd, platforms, .. } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "binary";
            // Mirror verify_agent_installed exactly: it first rejects unsupported
            // platforms, then evaluates
            // `find_best_cached_binary_for_agent(..)?.is_some() || system`. So
            // an unsupported platform — and a cache-read *error* — both FAIL
            // the gate (the latter propagated via `?`) rather than falling
            // through to the system binary. Reflect both here so diagnostics
            // never reports "ok" for a case where connect errors out.
            let supported = platforms
                .iter()
                .any(|p| p.platform == registry::current_platform());
            diag.launchable = if !supported {
                None
            } else {
                match binary_cache::find_best_cached_binary_for_agent(agent_type, cmd) {
                    Ok(Some((path, _version))) => Some(path),
                    Ok(None) => resolve_system_agent_binary_for(agent_type, cmd),
                    Err(_) => None,
                }
                .map(|p| p.to_string_lossy().to_string())
            };
        }
        registry::AgentDistribution::Uvx {
            cmd,
            package,
            system_cmd,
            ..
        } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "uvx";
            diag.package = Some(package.to_string());
            diag.launchable = uvx_agent_launchable(system_cmd).then(|| {
                resolve_uvx_command()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| format!("{cmd} (system CLI on PATH)"))
            });
        }
        registry::AgentDistribution::System { cmd, .. } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "system";
            // Mirrors `verify_agent_installed`: the system resolution is the
            // whole gate.
            diag.launchable = resolve_system_agent_binary_for(agent_type, cmd)
                .map(|p| p.to_string_lossy().to_string());
        }
    }

    diag
}

/// Gather all diagnostics signals (impure: runs commands / reads env, fs, DB).
async fn collect_diag_inputs(db: &AppDatabase, agent_type: Option<AgentType>) -> DiagInputs {
    let mut inp = DiagInputs {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        ..Default::default()
    };

    if let Some(path_os) = std::env::var_os("PATH") {
        inp.app_path = std::env::split_paths(&path_os)
            .map(|p| p.to_string_lossy().to_string())
            .collect();
    }

    inp.path_logs = crate::commands::logging::get_recent_logs_core(20, None, Some("[PATH]"))
        .into_iter()
        .map(|r| r.message)
        .collect();

    inp.node = diag_cmd_probe("node", &["-v"]).await;
    inp.npm = diag_cmd_probe("npm", &["-v"]).await;
    inp.npx = diag_cmd_probe("npx", &["-v"]).await;

    if let Some(npm_path) = resolve_command_on_path("npm") {
        let start = std::time::Instant::now();
        inp.npm_prefix_g = diag_run(&npm_path, &["prefix", "-g"]).await;
        inp.npm_prefix_g_ms = start.elapsed().as_millis();
        inp.npm_root_g = diag_run(&npm_path, &["root", "-g"]).await;
        inp.npm_config_prefix = diag_run(&npm_path, &["config", "get", "prefix"]).await;
    }
    inp.cached_prefix = cached_npm_global_prefix()
        .await
        .map(|p| p.to_string_lossy().to_string());

    let home = home_dir_or_default();
    let node_bin = if cfg!(windows) { "node.exe" } else { "node" };
    for dir in crate::process::node_bin_dir_candidates(Some(home.as_path())) {
        let has_node = dir.join(node_bin).is_file();
        let dir_str = dir.to_string_lossy().to_string();
        if has_node && inp.selected_node_dir.is_none() {
            inp.selected_node_dir = Some(dir_str.clone());
        }
        inp.node_candidates.push((dir_str, has_node));
    }

    for &key in DIAG_SAFE_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() {
                inp.safe_env.push((key.to_string(), redact_secret(key, &val)));
            }
        }
    }

    if let Some(at) = agent_type {
        let agent = collect_agent_diag(db, at, inp.npm_prefix_g.as_deref()).await;
        inp.terminal = diag_terminal_probe(&agent.cmd, &inp.app_path).await;
        inp.agent = Some(agent);
    }

    inp
}

fn diag_check(label: &str, value: &str, status: DiagLevel, hint: Option<&str>) -> DiagCheck {
    DiagCheck {
        label: label.to_string(),
        value: value.to_string(),
        status,
        hint: hint.map(str::to_string),
    }
}

fn diag_verdict(level: DiagLevel, code: &str, summary: &str) -> DiagnosticsVerdict {
    DiagnosticsVerdict {
        level,
        code: code.to_string(),
        summary: summary.to_string(),
    }
}

/// Pure: derive the one-line "likely cause" from gathered inputs.
fn compute_verdict(inp: &DiagInputs) -> DiagnosticsVerdict {
    let agent = match &inp.agent {
        None => {
            // Base environment report — Node/npm health only.
            if inp.node.path.is_none() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "node_missing",
                    "Node.js was not found on the app's PATH.",
                );
            }
            if inp.npm.path.is_none() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "npm_missing",
                    "npm was not found on the app's PATH.",
                );
            }
            return diag_verdict(
                DiagLevel::Ok,
                "ok",
                "The base Node.js environment looks healthy.",
            );
        }
        Some(a) => a,
    };

    // Binary/Uvx agents do not depend on Node/npm — judge them by their own
    // launch gate so a working cached-binary / uvx agent is never misreported.
    if agent.distribution != "npx" {
        if agent.launchable.is_some() {
            return diag_verdict(
                DiagLevel::Ok,
                "ok",
                "The agent is launchable — the environment looks healthy.",
            );
        }
        if agent.db_version.is_some() {
            return diag_verdict(
                DiagLevel::Fail,
                "installed_but_unresolved",
                "The agent is recorded as installed, but the app cannot locate its runtime.",
            );
        }
        return diag_verdict(
            DiagLevel::Info,
            "not_installed",
            "This agent does not appear to be installed.",
        );
    }

    // NPX agents: Node/npm-aware heuristic.
    if inp.node.path.is_none() {
        return diag_verdict(
            DiagLevel::Fail,
            "node_missing",
            "Node.js was not found on the app's PATH.",
        );
    }
    if inp.npm.path.is_none() {
        return diag_verdict(
            DiagLevel::Fail,
            "npm_missing",
            "npm was not found on the app's PATH.",
        );
    }

    if let (Some(req), Some(ver)) = (agent.node_required.as_deref(), inp.node.version.as_deref()) {
        if node_meets_requirement(ver, req) == Some(false) {
            return diag_verdict(
                DiagLevel::Fail,
                "node_too_old",
                "The active Node.js is older than this agent requires.",
            );
        }
    }

    if agent.resolve_npx.is_none() {
        if agent.db_version.is_none()
            && agent.detected_version.is_none()
            && inp.terminal.cmd_resolved.is_some()
        {
            return diag_verdict(
                DiagLevel::Fail,
                "terminal_only_path",
                "The command resolves in your terminal but not in the app process — a GUI PATH gap.",
            );
        }
        // An ACP adapter agent that was never installed is the single most
        // reported "bug": the user has the vendor CLI and reads "not installed"
        // as Heph Work failing to see it. Answer the question they're actually
        // asking, before the generic not-installed verdict. Node problems above
        // still win — those block the adapter install itself.
        if let Some(adapter) = &agent.adapter {
            if agent.db_version.is_none() && agent.detected_version.is_none() {
                return if adapter.native_path.is_some() {
                    diag_verdict(
                        DiagLevel::Info,
                        "adapter_missing_native_present",
                        "Your own vendor CLI is installed, but Heph Work launches a separate ACP adapter, which is not.",
                    )
                } else {
                    diag_verdict(
                        DiagLevel::Info,
                        "adapter_missing",
                        "Heph Work launches a separate ACP adapter for this agent, which is not installed.",
                    )
                };
            }
        }
        if agent.db_version.is_some() || agent.detected_version.is_some() {
            if agent.user_prefix_bin.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "user_prefix_not_on_path",
                    "Installed into the EACCES fallback prefix (~/.heph-work/npm-global), which is not on the app's PATH.",
                );
            }
            if agent.homebrew_bin.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "homebrew_bin_not_on_path",
                    "Installed under Homebrew's bin, which is not on the app's PATH (Apple Silicon keg split).",
                );
            }
            if inp.terminal.cmd_resolved.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "terminal_only_path",
                    "The command resolves in your terminal but not in the app process — a GUI PATH gap.",
                );
            }
            if inp.npm_prefix_g_ms > NPM_PREFIX_TIMEOUT.as_millis() {
                return diag_verdict(
                    DiagLevel::Warn,
                    "npm_prefix_timeout",
                    "`npm prefix -g` exceeded the 1.5s probe timeout, so fallback resolution was skipped.",
                );
            }
            return diag_verdict(
                DiagLevel::Fail,
                "installed_but_unresolved",
                "The agent is recorded as installed, but the app cannot locate its executable.",
            );
        }
        return diag_verdict(
            DiagLevel::Info,
            "not_installed",
            "This agent does not appear to be installed.",
        );
    }


    diag_verdict(
        DiagLevel::Ok,
        "ok",
        "The agent's command resolves — the environment looks healthy.",
    )
}

/// Pure: turn gathered inputs into the structured sections + a copyable text
/// blob. `generated_at` is injected so the output is deterministic in tests.
fn build_report(
    inp: &DiagInputs,
    generated_at: String,
    agent_type: Option<AgentType>,
) -> AgentDiagnosticsReport {
    let verdict = compute_verdict(inp);
    let mut sections: Vec<DiagSection> = Vec::new();

    // 1. Runtime
    let mut runtime = vec![
        diag_check("os / arch", &format!("{} / {}", inp.os, inp.arch), DiagLevel::Info, None),
        diag_check("app version", &inp.app_version, DiagLevel::Info, None),
    ];
    let fix_failed = inp.path_logs.iter().any(|l| l.contains("fix_path_env failed"));
    runtime.push(diag_check(
        "fix_path_env",
        if fix_failed { "failed at startup" } else { "no failure logged" },
        if fix_failed { DiagLevel::Warn } else { DiagLevel::Info },
        Some("app imports the login-shell PATH at startup; a failure leaves a narrow GUI PATH"),
    ));
    for (k, v) in &inp.safe_env {
        runtime.push(diag_check(k, v, DiagLevel::Info, None));
    }
    runtime.push(diag_check(
        "PATH",
        &format!("{} entries (full list in copied text)", inp.app_path.len()),
        DiagLevel::Info,
        None,
    ));
    sections.push(DiagSection { title: "Runtime".to_string(), checks: runtime });

    // 2. Node / npm / npx
    let node_status = |p: &CmdProbe| if p.path.is_some() { DiagLevel::Ok } else { DiagLevel::Fail };
    let cmd_value = |p: &CmdProbe| match (&p.path, &p.version) {
        (Some(path), Some(ver)) => format!("{ver}  ({path})"),
        (Some(path), None) => path.clone(),
        _ => "NOT FOUND".to_string(),
    };
    sections.push(DiagSection {
        title: "Node / npm".to_string(),
        checks: vec![
            diag_check("node", &cmd_value(&inp.node), node_status(&inp.node), None),
            diag_check("npm", &cmd_value(&inp.npm), node_status(&inp.npm), None),
            diag_check("npx", &cmd_value(&inp.npx), node_status(&inp.npx), None),
        ],
    });

    // 3. npm global prefix
    let prefix_slow = inp.npm_prefix_g_ms > NPM_PREFIX_TIMEOUT.as_millis();
    sections.push(DiagSection {
        title: "npm global prefix".to_string(),
        checks: vec![
            diag_check(
                "npm prefix -g",
                &format!(
                    "{}  ({} ms)",
                    inp.npm_prefix_g.as_deref().unwrap_or("N/A"),
                    inp.npm_prefix_g_ms
                ),
                if prefix_slow { DiagLevel::Warn } else { DiagLevel::Info },
                prefix_slow.then_some("exceeds the 1.5s gate used at detection time"),
            ),
            diag_check("npm root -g", inp.npm_root_g.as_deref().unwrap_or("N/A"), DiagLevel::Info, None),
            diag_check(
                "npm config get prefix",
                inp.npm_config_prefix.as_deref().unwrap_or("N/A"),
                DiagLevel::Info,
                None,
            ),
            diag_check("cached prefix", inp.cached_prefix.as_deref().unwrap_or("N/A"), DiagLevel::Info, None),
        ],
    });

    // 4. Target agent — launchability keyed to its distribution.
    if let Some(a) = &inp.agent {
        let launch_label = match a.distribution {
            "npx" => format!("{} (resolve_npx_command)", a.cmd),
            "binary" => format!("{} (cached / system binary)", a.cmd),
            "system" => format!("{} (system CLI: PATH / ~/.local/bin)", a.cmd),
            _ => format!("{} (uvx launchable)", a.cmd),
        };
        let mut checks = vec![diag_check(
            &launch_label,
            a.launchable.as_deref().unwrap_or("NOT RESOLVED"),
            if a.launchable.is_some() { DiagLevel::Ok } else { DiagLevel::Fail },
            (a.distribution == "npx").then_some("this is exactly what the new-session page checks"),
        )];
        if let Some(p) = &a.package {
            checks.push(diag_check("package", p, DiagLevel::Info, None));
        }
        // npm-prefix detail only applies to npx agents.
        if a.distribution == "npx" {
            checks.push(diag_check(
                "<npm prefix -g>/bin/<cmd>",
                a.system_prefix_bin.as_deref().unwrap_or("absent"),
                if a.system_prefix_bin.is_some() { DiagLevel::Ok } else { DiagLevel::Info },
                None,
            ));
            checks.push(diag_check(
                "~/.heph-work/npm-global/bin/<cmd>",
                a.user_prefix_bin.as_deref().unwrap_or("absent"),
                if a.user_prefix_bin.is_some() { DiagLevel::Warn } else { DiagLevel::Info },
                a.user_prefix_bin.as_ref().map(|_| "EACCES fallback dir — reached by the connect gate only if it's on PATH"),
            ));
            if cfg!(target_os = "macos") {
                checks.push(diag_check(
                    "homebrew bin/<cmd>",
                    a.homebrew_bin.as_deref().unwrap_or("absent"),
                    if a.homebrew_bin.is_some() { DiagLevel::Warn } else { DiagLevel::Info },
                    None,
                ));
            }
            checks.push(diag_check(
                "detect_npm_global_version",
                a.detected_version.as_deref().unwrap_or("none"),
                DiagLevel::Info,
                Some("covers both prefixes — what the Settings badge uses"),
            ));
        }
        // Adapter agents: show the vendor CLI next to the adapter it is NOT.
        // Both rows land in `plain_text` too, so a pasted report answers the
        // "but I have claude installed" question without a round trip.
        if let Some(ad) = &a.adapter {
            checks.push(diag_check(
                &format!("{} (your own CLI)", ad.native_cmd),
                &match (&ad.native_path, &ad.native_version) {
                    (Some(path), Some(ver)) => format!("{ver}  ({path})"),
                    (Some(path), None) => path.clone(),
                    _ => "not found".to_string(),
                },
                DiagLevel::Info,
                Some(
                    "Heph Work never launches this — it launches the ACP adapter above, \
                     a separate package that shares the same config dir",
                ),
            ));
            checks.push(diag_check(
                "shared config dir",
                &ad.shared_config_dir,
                DiagLevel::Info,
                Some("read by BOTH your CLI and the adapter — no second login"),
            ));
        }
        checks.push(diag_check(
            "DB installed_version",
            a.db_version.as_deref().unwrap_or("none"),
            DiagLevel::Info,
            None,
        ));
        if let Some(req) = &a.node_required {
            let ok = inp
                .node
                .version
                .as_deref()
                .and_then(|ver| node_meets_requirement(ver, req))
                .unwrap_or(true);
            checks.push(diag_check(
                "node_required",
                &format!("≥ {req}"),
                if ok { DiagLevel::Ok } else { DiagLevel::Fail },
                (!ok).then_some("the active Node.js is older than required"),
            ));
        }
        sections.push(DiagSection {
            title: format!("Agent: {} ({})", a.name, a.distribution),
            checks,
        });
    }

    // 5. Node version managers (candidate bin dirs)
    if !inp.node_candidates.is_empty() {
        let checks = inp
            .node_candidates
            .iter()
            .map(|(dir, has)| {
                let selected = inp.selected_node_dir.as_deref() == Some(dir.as_str());
                diag_check(
                    "candidate",
                    dir,
                    if *has { DiagLevel::Ok } else { DiagLevel::Info },
                    selected.then_some("← selected (first with a node binary)"),
                )
            })
            .collect();
        sections.push(DiagSection {
            title: "Node version-manager candidates".to_string(),
            checks,
        });
    }

    // 6. Terminal comparison
    let term_checks = if inp.terminal.ran {
        vec![
            diag_check(
                "command -v <cmd> (login shell)",
                inp.terminal.cmd_resolved.as_deref().unwrap_or("not found"),
                DiagLevel::Info,
                None,
            ),
            diag_check(
                "PATH dirs in terminal but not app",
                &if inp.terminal.extra_dirs.is_empty() {
                    "none".to_string()
                } else {
                    format!("{} (see copied text)", inp.terminal.extra_dirs.len())
                },
                if inp.terminal.extra_dirs.is_empty() { DiagLevel::Ok } else { DiagLevel::Warn },
                (!inp.terminal.extra_dirs.is_empty())
                    .then_some("the app can't see these dirs — the likely GUI PATH gap"),
            ),
        ]
    } else {
        vec![diag_check(
            "login shell probe",
            inp.terminal.note.as_deref().unwrap_or("did not run"),
            DiagLevel::Info,
            None,
        )]
    };
    sections.push(DiagSection { title: "Terminal comparison".to_string(), checks: term_checks });

    let plain_text = render_plain_text(inp, &verdict, &sections, &generated_at, agent_type);

    AgentDiagnosticsReport {
        generated_at,
        agent_type,
        verdict,
        sections,
        plain_text,
    }
}

/// Pure: render a copyable text report (structured checks + verbose appendices
/// that are summarized in the UI).
fn render_plain_text(
    inp: &DiagInputs,
    verdict: &DiagnosticsVerdict,
    sections: &[DiagSection],
    generated_at: &str,
    agent_type: Option<AgentType>,
) -> String {
    let glyph = |s: DiagLevel| match s {
        DiagLevel::Ok => "OK  ",
        DiagLevel::Warn => "WARN",
        DiagLevel::Fail => "FAIL",
        DiagLevel::Info => "--  ",
    };
    let mut out = String::new();
    out.push_str("===== Heph Work environment diagnostics =====\n");
    out.push_str(&format!("generated: {generated_at}\n"));
    if let Some(at) = agent_type {
        out.push_str(&format!("agent: {at:?}\n"));
    }
    out.push_str(&format!("verdict [{}]: {}\n", verdict.code, verdict.summary));
    for sec in sections {
        out.push_str(&format!("\n## {}\n", sec.title));
        for c in &sec.checks {
            out.push_str(&format!("  [{}] {}: {}\n", glyph(c.status), c.label, c.value));
            if let Some(h) = &c.hint {
                out.push_str(&format!("        ↳ {h}\n"));
            }
        }
    }
    // Appendices (verbose lists shown only summarized in the UI).
    out.push_str("\n## PATH (app process, in order)\n");
    for d in &inp.app_path {
        out.push_str(&format!("  {d}\n"));
    }
    if !inp.terminal.extra_dirs.is_empty() {
        out.push_str("\n## PATH dirs in terminal but NOT in app\n");
        for d in &inp.terminal.extra_dirs {
            out.push_str(&format!("  {d}\n"));
        }
    }
    if !inp.path_logs.is_empty() {
        out.push_str("\n## recent [PATH] logs\n");
        for l in &inp.path_logs {
            out.push_str(&format!("  {l}\n"));
        }
    }
    out.push_str("===== end =====\n");
    out
}

/// Gather environment-diagnostics for the given agent (or a base env report when
/// `agent_type` is `None`). Read-only; safe to call from the session page.
pub(crate) async fn acp_env_diagnostics_core(
    db: &AppDatabase,
    agent_type: Option<AgentType>,
) -> Result<AgentDiagnosticsReport, AcpError> {
    let inputs = collect_diag_inputs(db, agent_type).await;
    let generated_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z").to_string();
    Ok(build_report(&inputs, generated_at, agent_type))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_env_diagnostics(
    agent_type: Option<AgentType>,
    db: State<'_, AppDatabase>,
) -> Result<AgentDiagnosticsReport, AcpError> {
    acp_env_diagnostics_core(&db, agent_type).await
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;

    fn base_inputs() -> DiagInputs {
        DiagInputs {
            node: CmdProbe {
                path: Some("/usr/bin/node".to_string()),
                version: Some("v20.11.1".to_string()),
            },
            npm: CmdProbe {
                path: Some("/usr/bin/npm".to_string()),
                version: Some("10.2.4".to_string()),
            },
            ..Default::default()
        }
    }

    fn agent_installed_unresolved() -> AgentDiag {
        AgentDiag {
            name: "Codex CLI".to_string(),
            cmd: "codex-acp".to_string(),
            distribution: "npx",
            db_version: Some("1.1.2".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn redact_only_masks_secretish_keys() {
        assert_eq!(redact_secret("NVM_DIR", "/home/u/.nvm"), "/home/u/.nvm");
        assert_eq!(redact_secret("SHELL", "/bin/zsh"), "/bin/zsh");
        // secret-ish key → masked, and multibyte-safe (no panic / no split).
        let masked = redact_secret("XAI_API_KEY", "sk-测试secret-1234567890");
        assert!(masked.contains('•'));
        assert!(!masked.contains("secret"));
        assert_eq!(redact_secret("MY_TOKEN", "abcd"), "••••");
    }

    #[test]
    fn verdict_node_missing() {
        let inp = DiagInputs::default();
        assert_eq!(compute_verdict(&inp).code, "node_missing");
    }

    #[test]
    fn verdict_ok_without_agent() {
        assert_eq!(compute_verdict(&base_inputs()).code, "ok");
    }

    #[test]
    fn verdict_user_prefix_not_on_path() {
        let mut inp = base_inputs();
        let mut a = agent_installed_unresolved();
        a.user_prefix_bin = Some("/home/u/.heph-work/npm-global/bin/codex-acp".to_string());
        inp.agent = Some(a);
        let v = compute_verdict(&inp);
        assert_eq!(v.code, "user_prefix_not_on_path");
        assert_eq!(v.level, DiagLevel::Fail);
    }

    #[test]
    fn verdict_homebrew_bin_not_on_path() {
        let mut inp = base_inputs();
        let mut a = agent_installed_unresolved();
        a.homebrew_bin = Some("/opt/homebrew/bin/codex-acp".to_string());
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "homebrew_bin_not_on_path");
    }

    #[test]
    fn verdict_terminal_only_path() {
        let mut inp = base_inputs();
        let mut a = agent_installed_unresolved();
        a.detected_version = Some("1.1.2".to_string());
        inp.agent = Some(a);
        inp.terminal.cmd_resolved = Some("/Users/u/.nvm/versions/node/v20/bin/codex-acp".to_string());
        assert_eq!(compute_verdict(&inp).code, "terminal_only_path");
    }

    #[test]
    fn verdict_terminal_only_path_without_npm_evidence() {
        let mut inp = base_inputs();
        inp.agent = Some(AgentDiag {
            name: "Hermes Agent".to_string(),
            cmd: "hermes".to_string(),
            distribution: "npx",
            ..Default::default()
        });
        inp.terminal.cmd_resolved = Some("/Users/u/.local/bin/hermes".to_string());
        let v = compute_verdict(&inp);
        assert_eq!(v.code, "terminal_only_path");
        assert_eq!(v.level, DiagLevel::Fail);
    }

    // That no-record check sits after the Node checks, so Node problems are
    // still reported first, as for every npx agent...
    #[test]
    fn verdict_node_missing_outranks_terminal_only_path() {
        let mut inp = DiagInputs {
            agent: Some(AgentDiag {
                name: "Hermes Agent".to_string(),
                cmd: "hermes".to_string(),
                distribution: "npx",
                ..Default::default()
            }),
            ..Default::default()
        };
        inp.terminal.cmd_resolved = Some("/Users/u/.local/bin/hermes".to_string());
        assert_eq!(compute_verdict(&inp).code, "node_missing");
    }

    // ...and before the adapter explainer: when the adapter's OWN command
    // resolves in the login shell, the adapter is installed, so "the adapter
    // is not installed" would be wrong.
    #[test]
    fn verdict_terminal_only_path_outranks_adapter_explainer() {
        let mut inp = base_inputs();
        inp.agent = Some(adapter_agent_never_installed(Some(
            "/opt/homebrew/bin/codex",
        )));
        inp.terminal.cmd_resolved = Some("/Users/u/bin/codex-acp".to_string());
        assert_eq!(compute_verdict(&inp).code, "terminal_only_path");
    }

    #[test]
    fn verdict_node_too_old() {
        let mut inp = base_inputs();
        inp.node.version = Some("v18.19.0".to_string());
        let mut a = agent_installed_unresolved();
        a.node_required = Some("20.0.0".to_string());
        a.resolve_npx = Some("/x/codex-acp".to_string()); // resolves, but node too old
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "node_too_old");
    }

    // The floor is a full version, and diagnostics must read it the way the
    // launch preflight does: codex-acp 2.2 needs 20.3.0 (`AbortSignal.any`),
    // so a Node 20.2 that resolves the command is still too old.
    #[test]
    fn verdict_node_too_old_within_the_required_major() {
        let mut inp = base_inputs();
        inp.node.version = Some("v20.2.0".to_string());
        let mut a = agent_installed_unresolved();
        a.node_required = Some("20.3.0".to_string());
        a.resolve_npx = Some("/x/codex-acp".to_string());
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "node_too_old");

        inp.node.version = Some("v20.3.0".to_string());
        assert_eq!(compute_verdict(&inp).code, "ok");
    }

    #[test]
    fn node_requirement_compares_whole_versions() {
        assert_eq!(node_meets_requirement("v20.2.0", "20.3.0"), Some(false));
        assert_eq!(node_meets_requirement("v20.3.0", "20.3.0"), Some(true));
        assert_eq!(node_meets_requirement("v20.19.1", "20.3.0"), Some(true));
        assert_eq!(node_meets_requirement("v22.18.0", "22.19.0"), Some(false));
        assert_eq!(node_meets_requirement("v24.0.0", "22.19.0"), Some(true));
        assert_eq!(
            node_meets_requirement("v22.0.0-nightly", "22.0.0"),
            Some(true)
        );
        // A version without its patch still compares by major.
        assert_eq!(node_meets_requirement("v20", "20.3.0"), Some(true));
        assert_eq!(node_meets_requirement("v18", "20.3.0"), Some(false));
        assert_eq!(node_meets_requirement("unknown", "20.3.0"), None);
    }

    #[test]
    fn verdict_ok_when_resolved() {
        let mut inp = base_inputs();
        let mut a = agent_installed_unresolved();
        a.resolve_npx = Some("/usr/local/bin/codex-acp".to_string());
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "ok");
    }

    #[test]
    fn verdict_not_installed_when_nothing_recorded() {
        let mut inp = base_inputs();
        inp.agent = Some(AgentDiag {
            cmd: "codex-acp".to_string(),
            distribution: "npx",
            ..Default::default()
        });
        assert_eq!(compute_verdict(&inp).code, "not_installed");
    }

    #[test]
    fn verdict_binary_launchable_ignores_node() {
        // Binary agents (e.g. Cursor) do not need Node; a launchable cached/system
        // binary must read "ok" even with no node/npm on PATH — regression guard
        // against the npx model being applied to every distribution.
        // node & npm absent
        let inp = DiagInputs {
            agent: Some(AgentDiag {
                name: "Cursor".to_string(),
                cmd: "cursor-agent".to_string(),
                distribution: "binary",
                launchable: Some("/Users/u/.local/bin/cursor-agent".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(compute_verdict(&inp).code, "ok");
    }

    #[test]
    fn verdict_binary_recorded_but_unresolved() {
        let inp = DiagInputs {
            agent: Some(AgentDiag {
                cmd: "cursor-agent".to_string(),
                distribution: "binary",
                db_version: Some("2026.07.16".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(compute_verdict(&inp).code, "installed_but_unresolved");
    }

    #[test]
    fn verdict_uvx_launchable_ok_else_not_installed() {
        let ok = DiagInputs {
            agent: Some(AgentDiag {
                cmd: "hermes".to_string(),
                distribution: "uvx",
                launchable: Some("/Users/u/.local/bin/uvx".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(compute_verdict(&ok).code, "ok");

        let missing = DiagInputs {
            agent: Some(AgentDiag {
                cmd: "hermes".to_string(),
                distribution: "uvx",
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(compute_verdict(&missing).code, "not_installed");
    }

    fn adapter_agent_never_installed(native_path: Option<&str>) -> AgentDiag {
        AgentDiag {
            name: "Codex CLI".to_string(),
            cmd: "codex-acp".to_string(),
            distribution: "npx",
            adapter: Some(AdapterProbe {
                native_cmd: "codex".to_string(),
                native_path: native_path.map(str::to_string),
                native_version: native_path.map(|_| "codex-cli 0.145.0".to_string()),
                shared_config_dir: "~/.codex".to_string(),
            }),
            ..Default::default()
        }
    }

    // The canonical support ticket: `codex` is on the machine, the adapter is
    // not. The generic "not installed" verdict reads as Heph Work being wrong, so
    // this case gets its own code.
    #[test]
    fn verdict_adapter_missing_while_vendor_cli_present() {
        let mut inp = base_inputs();
        inp.agent = Some(adapter_agent_never_installed(Some("/opt/homebrew/bin/codex")));
        let v = compute_verdict(&inp);
        assert_eq!(v.code, "adapter_missing_native_present");
        assert_eq!(v.level, DiagLevel::Info);
    }

    #[test]
    fn verdict_adapter_missing_without_vendor_cli() {
        let mut inp = base_inputs();
        inp.agent = Some(adapter_agent_never_installed(None));
        assert_eq!(compute_verdict(&inp).code, "adapter_missing");
    }

    // Node problems still win: they block installing the adapter in the first
    // place, so explaining the adapter split there would bury the real fix.
    #[test]
    fn verdict_node_missing_outranks_adapter_missing() {
        let inp = DiagInputs {
            agent: Some(adapter_agent_never_installed(Some(
                "/opt/homebrew/bin/codex",
            ))),
            ..Default::default()
        };
        assert_eq!(compute_verdict(&inp).code, "node_missing");
    }

    // Once the adapter resolves the split is irrelevant — plain ok, no special
    // casing that would leave an adapter agent permanently "explaining itself".
    #[test]
    fn verdict_ok_when_adapter_resolves_even_with_vendor_cli() {
        let mut inp = base_inputs();
        let mut a = adapter_agent_never_installed(Some("/opt/homebrew/bin/codex"));
        a.resolve_npx = Some("/usr/local/bin/codex-acp".to_string());
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "ok");
    }

    // A previously-installed adapter that stopped resolving is a PATH problem,
    // not an explainer case — the adapter branch must not swallow it.
    #[test]
    fn verdict_installed_but_unresolved_still_wins_for_adapter_agents() {
        let mut inp = base_inputs();
        let mut a = adapter_agent_never_installed(Some("/opt/homebrew/bin/codex"));
        a.db_version = Some("1.1.7".to_string());
        inp.agent = Some(a);
        assert_eq!(compute_verdict(&inp).code, "installed_but_unresolved");
    }

    // The pasted report has to answer "but I have codex installed" on its own.
    #[test]
    fn report_names_the_vendor_cli_and_shared_config_dir() {
        let mut inp = base_inputs();
        inp.agent = Some(adapter_agent_never_installed(Some("/opt/homebrew/bin/codex")));
        let r = build_report(&inp, "FIXED-TS".to_string(), Some(AgentType::Codex));
        assert!(r.plain_text.contains("codex (your own CLI)"));
        assert!(r.plain_text.contains("/opt/homebrew/bin/codex"));
        assert!(r.plain_text.contains("~/.codex"));
        assert!(r.plain_text.contains("verdict [adapter_missing_native_present]"));
    }

    // Non-adapter agents keep the old shape exactly — no stray rows.
    #[test]
    fn report_omits_adapter_rows_for_plain_agents() {
        let mut inp = base_inputs();
        inp.agent = Some(AgentDiag {
            name: "Grok Build".to_string(),
            cmd: "grok".to_string(),
            distribution: "npx",
            resolve_npx: Some("/usr/local/bin/grok".to_string()),
            ..Default::default()
        });
        let r = build_report(&inp, "FIXED-TS".to_string(), Some(AgentType::Grok));
        assert!(!r.plain_text.contains("your own CLI"));
        assert!(!r.plain_text.contains("shared config dir"));
    }

    #[test]
    fn build_report_is_deterministic_and_includes_plain_text() {
        let inp = base_inputs();
        let r = build_report(&inp, "FIXED-TS".to_string(), None);
        assert_eq!(r.generated_at, "FIXED-TS");
        assert!(r.plain_text.contains("Heph Work environment diagnostics"));
        assert!(r.plain_text.contains("verdict [ok]"));
        assert!(!r.sections.is_empty());
    }
}

/// Process-local cache for dir-tree agents' system-binary `--version` probes,
/// keyed by (path, mtime) so an upgrade re-probes but the status/list paths
/// don't spawn a subprocess on every call.
static SYSTEM_BINARY_VERSION_CACHE: std::sync::Mutex<
    Option<(PathBuf, std::time::SystemTime, String)>,
> = std::sync::Mutex::new(None);

/// Version of a dir-tree agent's user-installed CLI (PATH / ~/.local/bin),
/// via a cached `--version` probe. `None` when no system install exists or
/// the probe fails.
pub(crate) async fn system_dir_agent_version(cmd: &str) -> Option<String> {
    let bin = resolve_system_agent_binary(cmd)?;
    let mtime = std::fs::metadata(&bin).ok()?.modified().ok()?;
    if let Some((cached_bin, cached_mtime, version)) =
        SYSTEM_BINARY_VERSION_CACHE.lock().ok()?.as_ref()
    {
        if *cached_bin == bin && *cached_mtime == mtime {
            return Some(version.clone());
        }
    }
    let version = probe_binary_version(&bin).await?;
    if let Ok(mut cache) = SYSTEM_BINARY_VERSION_CACHE.lock() {
        *cache = Some((bin, mtime, version.clone()));
    }
    Some(version)
}

/// Process-local cache for system-CLI version probes, keyed by the agent
/// command's resolved path and invalidated by its mtime. Failures are cached
/// too — a CLI that does not understand `--version` must not be re-spawned on
/// every settings refresh — and unlike the single-slot dir-tree cache above,
/// this one holds an entry per agent so several agents don't evict each other.
/// One probe result: the binary's mtime when probed, and the version it
/// reported (`None` = the probe failed, cached so it isn't retried until the
/// binary changes).
type ProbeCacheEntry = (std::time::SystemTime, Option<String>);

/// Cache key for a system version probe. The binary path alone is NOT
/// enough: the declared probe command is editable, so an edit must be a cache
/// miss rather than a stale hit until the binary's mtime changes — and two
/// agents sharing a launcher path must not read each other's results when
/// their probes or npm packages differ.
#[derive(Debug, PartialEq, Eq, Hash)]
struct ProbeCacheKey {
    bin: PathBuf,
    /// The declared `version_probe` in force when the entry was written.
    probe: Option<String>,
    /// The npm package the npm-list step consults. Part of the key even when
    /// a probe is declared — a failing probe falls back to the package
    /// conventions, so the package still shapes the result.
    package: Option<String>,
}

fn probe_cache_key(
    resolved_bin: &std::path::Path,
    declared_probe: Option<&str>,
    npm_package: Option<&str>,
) -> ProbeCacheKey {
    ProbeCacheKey {
        bin: resolved_bin.to_path_buf(),
        probe: declared_probe.map(str::to_string),
        package: npm_package.map(str::to_string),
    }
}

static SYSTEM_PROBE_CACHE: std::sync::Mutex<Option<HashMap<ProbeCacheKey, ProbeCacheEntry>>> =
    std::sync::Mutex::new(None);

/// First version-looking token in probe output: starts with a digit (a leading
/// `v` is tolerated and stripped), is dotted, and is drawn from the semver /
/// calendar-version alphabet. Whitespace tokens are additionally split on `/`
/// and `@` so `name/version` banners (curl-style `omp/17.1.7`) and npm-style
/// `package@1.2.3` match; URL-shaped tokens are skipped entirely so a help
/// link's path segment never reads as a version. Scans lines top-down so a
/// banner's real version wins over trailing build metadata.
fn extract_version_token(text: &str) -> Option<String> {
    fn version_candidate(piece: &str) -> Option<String> {
        let piece = piece.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | ':'));
        let candidate = piece
            .strip_prefix('v')
            .or_else(|| piece.strip_prefix('V'))
            .unwrap_or(piece);
        let starts_digit = candidate
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
        (starts_digit
            && candidate.contains('.')
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')))
        .then(|| candidate.to_string())
    }
    for line in text.lines() {
        for token in line.split_whitespace() {
            if token.contains("://") {
                continue;
            }
            if let Some(version) = token.split(['/', '@']).find_map(version_candidate) {
                return Some(version);
            }
        }
    }
    None
}

/// Run a CLI with version args and extract a version token from stdout, then
/// stderr (some CLIs print their banner there). Bounded like every other
/// status-path probe.
async fn probe_cli_version_token(bin: &std::path::Path, args: &[String]) -> Option<String> {
    let mut cmd = crate::process::tokio_command(bin);
    cmd.args(args).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    extract_version_token(&String::from_utf8_lossy(&output.stdout))
        .or_else(|| extract_version_token(&String::from_utf8_lossy(&output.stderr)))
}

/// Version of an agent's SYSTEM install (the user's own `npm -g`, bun, brew,
/// installer script, …), for the status/list paths when Heph Work has no managed
/// install record. Works for built-ins and custom agents alike — a declared
/// `version_probe` only exists on custom definitions, so built-ins always
/// take the convention path. Cached per (binary, probe, package) (see
/// [`SYSTEM_PROBE_CACHE`]).
pub(crate) async fn system_probed_version(
    agent_type: AgentType,
    resolved_bin: &std::path::Path,
    npm_package: Option<&str>,
) -> Option<String> {
    let declared_probe = agent_type
        .custom_id()
        .and_then(crate::acp::custom_registry::version_probe_of);
    system_probed_version_with(declared_probe, resolved_bin, npm_package).await
}

/// What [`system_probed_version`] last read for `resolved_bin`, while the
/// binary is unchanged since; `None` when it has not been asked. Runs
/// nothing: for a caller that must not start the agent's CLI.
pub(crate) fn known_system_probed_version(
    agent_type: AgentType,
    resolved_bin: &std::path::Path,
) -> Option<String> {
    let declared_probe = agent_type
        .custom_id()
        .and_then(crate::acp::custom_registry::version_probe_of);
    let mtime = std::fs::metadata(resolved_bin).ok()?.modified().ok()?;
    let key = probe_cache_key(resolved_bin, declared_probe, None);
    let cache = SYSTEM_PROBE_CACHE.lock().ok()?;
    match cache.as_ref()?.get(&key) {
        Some((cached_mtime, version)) if *cached_mtime == mtime => version.clone(),
        _ => None,
    }
}

/// Probe order: the declared `version_probe` command wins when it yields a
/// version; then `npm list -g` for npx packages (exact installed version,
/// both prefixes); then the near-universal `<cmd> --version` convention. A
/// declared probe that fails (unknown flag, unparsable banner) falls through
/// to the conventions rather than reading as "not installed".
async fn system_probed_version_with(
    declared_probe: Option<&str>,
    resolved_bin: &std::path::Path,
    npm_package: Option<&str>,
) -> Option<String> {
    let mtime = std::fs::metadata(resolved_bin).ok()?.modified().ok()?;
    let key = probe_cache_key(resolved_bin, declared_probe, npm_package);
    if let Ok(cache) = SYSTEM_PROBE_CACHE.lock() {
        if let Some((cached_mtime, version)) = cache.as_ref().and_then(|map| map.get(&key)) {
            if *cached_mtime == mtime {
                return version.clone();
            }
        }
    }

    let mut version = None;
    if let Some(probe) = declared_probe {
        // The declared probe is a full command line (`agent-cli --version`);
        // its program resolves like an agent command (PATH, then
        // `~/.local/bin`, then npm prefix).
        let mut parts = probe.split_whitespace();
        if let Some(program) = parts.next() {
            let args: Vec<String> = parts.map(str::to_string).collect();
            if let Some(path) = resolve_npx_command(program).await {
                version = probe_cli_version_token(&path, &args).await;
            }
        }
    }
    if version.is_none() {
        if let Some(package) = npm_package {
            version = detect_npm_global_version(&package_name_from_spec(package)).await;
        }
    }
    if version.is_none() {
        version = probe_cli_version_token(resolved_bin, &["--version".to_string()]).await;
    }

    if let Ok(mut cache) = SYSTEM_PROBE_CACHE.lock() {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(key, (mtime, version.clone()));
    }
    version
}

/// Run `<binary> --version` and return the first non-empty stdout line.
/// Bounded by a timeout so a wedged binary can't stall the status endpoint.
async fn probe_binary_version(bin: &std::path::Path) -> Option<String> {
    let mut cmd = crate::process::tokio_command(bin);
    cmd.arg("--version");
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Official npm registry URL – used to bypass local mirror configurations that
/// may not have synced niche packages like `@agentclientprotocol/*`.
pub(crate) const NPM_OFFICIAL_REGISTRY: &str = "https://registry.npmjs.org";

/// Force npm to install platform-specific `optionalDependencies`. Several agents
/// ship their native CLI as a per-platform optional package — e.g.
/// `@agentclientprotocol/claude-agent-acp` pulls in `@anthropic-ai/claude-agent-sdk`,
/// whose runtime binary lives in optional deps like
/// `@anthropic-ai/claude-agent-sdk-win32-x64`. npm includes optional deps by
/// default, but a machine with `omit=optional` in its `.npmrc` (or `npm_config_omit`
/// in the environment) silently skips them, so the install "succeeds" yet the agent
/// fails at launch with "native binary not found for <platform>". `--include` wins
/// over `--omit` regardless of order and a CLI flag outranks any `.npmrc`, so passing
/// it unconditionally guarantees the native binary lands no matter how npm is
/// configured. Harmless for agents without optional deps.
const NPM_INCLUDE_OPTIONAL: &str = "--include=optional";
/// npm ≥7 hides lifecycle-script output by default. hermes-agent's postinstall
/// runs a multi-minute runtime bootstrap (pinned upstream checkout + isolated
/// venv sync); without this flag the install log goes silent for the whole
/// bootstrap, which reads as a hang (Heph Work imposes no timeout on npm). Grok's
/// postinstall only unpacks its binary and other agents' packages have no
/// meaningful install scripts, so for them this adds a few lines at most.
const NPM_FOREGROUND_SCRIPTS: &str = "--foreground-scripts";
/// CLI override forcing lifecycle scripts ON. A user-level
/// `ignore-scripts=true` (.npmrc or npm_config_ignore_scripts) makes `npm
/// install` "succeed" while silently skipping postinstall — for hermes-agent
/// the postinstall IS the install (pinned upstream checkout + isolated venv),
/// so the result is a `hermes` shim with no runtime behind it, recorded as
/// installed. CLI config outranks .npmrc/env (verified empirically), and the
/// user's explicit Install action for THIS package is consent to run its
/// install process. Applied only to packages that need it
/// (`npm_package_requires_scripts`), so every other agent keeps honoring the
/// user's global script policy.
const NPM_RUN_SCRIPTS_OVERRIDE: &str = "--ignore-scripts=false";

/// The flags that let `package`'s own install scripts run, for the packages
/// whose install needs those scripts ([`npm_package_requires_scripts`]); none
/// for any other package.
///
/// [`NPM_RUN_SCRIPTS_OVERRIDE`] stopped being enough with npm 12, which runs no
/// install script it was not told to: npm 12.2.1 skipped hermes-agent's
/// postinstall under `--ignore-scripts=false` ("install scripts blocked
/// because they are not covered by allowScripts"). A global install or an
/// `npx` run has no project `package.json` to hold an `allowScripts` policy,
/// so npm takes `--allow-scripts=<name>` for those, matched against the
/// package's resolved registry identity: it covers the package being
/// installed and none of its dependencies. npm 9.6.7, 10.2.4, 10.8.2 and
/// 11.17.0 accept the flag without a warning and run the script as before
/// (11.17.0 and 12.2.2 likewise for a scoped name, `@xai-official/grok`).
fn npm_run_scripts_args(package: &str) -> Vec<String> {
    if !npm_package_requires_scripts(package) {
        return Vec::new();
    }
    vec![
        NPM_RUN_SCRIPTS_OVERRIDE.to_string(),
        format!("--allow-scripts={}", package_name_from_spec(package)),
    ]
}

/// Env var that makes Node's own `fetch` read `HTTP_PROXY`/`HTTPS_PROXY`/
/// `NO_PROXY` (Node ≥24; earlier runtimes ignore an unknown variable).
///
/// Node's `fetch` (undici) is the one hop of an install that ignores the proxy
/// environment — npm, git and uv all read it. hermes-agent's postinstall
/// downloads its pinned uv binary with `fetch`, so behind a proxy the whole
/// bootstrap dies on `Downloading uv ...` with a bare `fetch failed` while
/// every other step of it would have gone through. Set only when the
/// environment doesn't already carry the variable, so a user who set it (either
/// way) still decides.
const NODE_ENV_PROXY_VAR: &str = "NODE_USE_ENV_PROXY";

/// Whether an npm package's lifecycle scripts are load-bearing for the
/// install, so Heph Work's install lets them run ([`npm_run_scripts_args`]):
///
/// - `@xai-official/grok`: only its postinstall points `~/.grok/bin/grok` at
///   the build just installed and records that copy as npm's (see
///   [`grok_native_install`]). Skipping it leaves the package's launcher to
///   unpack a build there on its first run and to run whatever
///   `~/.grok/bin/grok` is from then on, so an upgrade never reaches it (on
///   npm 12.2.2, an upgrade from 1.0.70 to 1.0.77 still ran 1.0.70), and the
///   copy `npm uninstall -g` leaves records no installer.
fn npm_package_requires_scripts(package: &str) -> bool {
    package_name_from_spec(package) == "@xai-official/grok"
}
/// `-e`, a shell export) that the startup contract leaves untouched.
fn annotate_npm_proxy_url_failure(err: AcpError) -> AcpError {
    let AcpError::Protocol(message) = &err else {
        return err;
    };
    if !message.contains("ERR_INVALID_URL") && !message.contains("Invalid URL") {
        return err;
    }
    let offenders = crate::network::proxy::proxy_env_vars_missing_scheme();
    if offenders.is_empty() {
        return err;
    }
    AcpError::Protocol(format!(
        "{message}\n\nnpm could not parse the proxy address in {} — it has no scheme. \
         npm requires one (Heph Work's own HTTP client does not, which is why updates still \
         work). Set it to a full URL, e.g. `http://127.0.0.1:7890`.",
        offenders.join(", ")
    ))
}

/// Run an npm command with piped stdout/stderr, streaming each line as a log event.
/// Returns (success: bool, collected_stderr: String) so callers can inspect errors.
async fn run_npm_streaming(
    args: &[&str],
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(bool, String), AcpError> {
    use tokio::io::BufReader;

    let mut cmd = crate::process::tokio_command("npm");
    for arg in args {
        cmd.arg(arg);
    }
    if std::env::var_os(NODE_ENV_PROXY_VAR).is_none() {
        cmd.env(NODE_ENV_PROXY_VAR, "1");
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| AcpError::protocol(format!("failed to spawn npm: {e}")))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let emitter_clone = emitter.clone();
    let task_id_owned = task_id.to_string();

    // `collect_lines_lossy` (not `Lines`/`next_line()`) matters here: npm can
    // emit OEM-codepage bytes (e.g. GBK on a zh-CN Windows) for localized
    // OS-level error text, which `next_line()` chokes on and silently drops —
    // truncating both the live install log and the stderr this function
    // returns for the caller's error message.
    let stdout_handle = tokio::spawn({
        let emitter = emitter_clone.clone();
        let task_id = task_id_owned.clone();
        async move {
            if let Some(out) = stdout {
                crate::process::collect_lines_lossy(BufReader::new(out), |line| {
                    emit_agent_install_event(&emitter, &task_id, AgentInstallEventKind::Log, line);
                })
                .await;
            }
        }
    });

    let stderr_handle = tokio::spawn({
        let emitter = emitter_clone;
        let task_id = task_id_owned;
        async move {
            match stderr {
                Some(err) => {
                    crate::process::collect_lines_lossy(BufReader::new(err), |line| {
                        emit_agent_install_event(
                            &emitter,
                            &task_id,
                            AgentInstallEventKind::Log,
                            line,
                        );
                    })
                    .await
                }
                None => String::new(),
            }
        }
    });

    let (_, stderr_result) = tokio::join!(stdout_handle, stderr_handle);
    let collected_stderr = stderr_result.unwrap_or_default();

    let status = child
        .wait()
        .await
        .map_err(|e| AcpError::protocol(format!("failed to wait for npm process: {e}")))?;

    Ok((status.success(), collected_stderr))
}

/// Install an npm package globally, streaming progress, with the proxy
/// diagnostic attached to every failure.
///
/// The annotation lives here rather than at the call sites so it covers each
/// entry point — the pinned npx agents and the `pi` binary prerequisite alike —
/// and cannot be forgotten by the next one.
async fn install_npm_global_package_streaming(
    package: &str,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    install_npm_global_package_streaming_inner(package, task_id, emitter)
        .await
        .map_err(annotate_npm_proxy_url_failure)
}

async fn install_npm_global_package_streaming_inner(
    package: &str,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let registry_arg = format!("--registry={NPM_OFFICIAL_REGISTRY}");
    let script_args = npm_run_scripts_args(package);

    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("$ npm install -g {NPM_INCLUDE_OPTIONAL} {package}"),
    );

    let mut args = vec!["install", "-g", NPM_INCLUDE_OPTIONAL, NPM_FOREGROUND_SCRIPTS];
    args.extend(script_args.iter().map(String::as_str));
    args.push(&registry_arg);
    args.push(package);
    let (success, stderr) = run_npm_streaming(&args, task_id, emitter).await?;

    if !success {
        // EACCES: permission denied — retry with a user-local --prefix so
        // we don't require root/sudo on macOS / Linux.
        if stderr.contains("EACCES") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "Permission denied, retrying with user prefix...",
            );
            return install_npm_to_user_prefix_streaming(package, &registry_arg, task_id, emitter)
                .await;
        }

        // EEXIST: file conflict — retry with --force to overwrite
        if stderr.contains("EEXIST") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "File conflict, retrying with --force...",
            );
            let mut retry_args = vec![
                "install",
                "-g",
                "--force",
                NPM_INCLUDE_OPTIONAL,
                NPM_FOREGROUND_SCRIPTS,
            ];
            retry_args.extend(script_args.iter().map(String::as_str));
            retry_args.push(&registry_arg);
            retry_args.push(package);
            let (retry_success, retry_stderr) =
                run_npm_streaming(&retry_args, task_id, emitter).await?;
            if !retry_success {
                if retry_stderr.contains("EACCES") {
                    emit_agent_install_event(
                        emitter,
                        task_id,
                        AgentInstallEventKind::Log,
                        "Permission denied on --force retry, falling back to user prefix...",
                    );
                    return install_npm_to_user_prefix_streaming(
                        package,
                        &registry_arg,
                        task_id,
                        emitter,
                    )
                    .await;
                }
                let err = retry_stderr.trim().to_string();
                let msg = if err.is_empty() {
                    "failed to install npm package globally (with --force)".to_string()
                } else {
                    format!("failed to install npm package globally (with --force): {err}")
                };
                return Err(AcpError::protocol(msg));
            }
            return Ok(());
        }

        let err = stderr.trim().to_string();
        let msg = if err.is_empty() {
            "failed to install npm package globally".to_string()
        } else {
            format!("failed to install npm package globally: {err}")
        };
        return Err(AcpError::protocol(msg));
    }

    Ok(())
}

/// Fallback: install an npm package into a user-local prefix (`~/.heph-work/npm-global/`)
/// when the system global prefix is not writable (EACCES).
async fn install_npm_to_user_prefix_streaming(
    package: &str,
    registry_arg: &str,
    task_id: &str,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let prefix = crate::process::user_npm_prefix().ok_or_else(|| {
        AcpError::protocol(
            "npm install -g failed with EACCES and could not determine home directory for fallback"
                .to_string(),
        )
    })?;

    // Ensure the prefix directory exists.
    tokio::fs::create_dir_all(&prefix).await.map_err(|e| {
        AcpError::protocol(format!(
            "failed to create user npm prefix {}: {e}",
            prefix.display()
        ))
    })?;

    let prefix_arg = format!("--prefix={}", prefix.display());
    let script_args = npm_run_scripts_args(package);

    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!(
            "$ npm install -g {NPM_INCLUDE_OPTIONAL} --prefix={} {package}",
            prefix.display()
        ),
    );

    let mut args = vec!["install", "-g", NPM_INCLUDE_OPTIONAL, NPM_FOREGROUND_SCRIPTS];
    args.extend(script_args.iter().map(String::as_str));
    args.push(&prefix_arg);
    args.push(registry_arg);
    args.push(package);
    let (success, stderr) = run_npm_streaming(&args, task_id, emitter).await?;

    if !success {
        // EEXIST in the user prefix: retry with --force to overwrite stale files
        // from a previous installation.
        if stderr.contains("EEXIST") {
            emit_agent_install_event(
                emitter,
                task_id,
                AgentInstallEventKind::Log,
                "File conflict in user prefix, retrying with --force...",
            );
            let mut force_args = vec![
                "install",
                "-g",
                "--force",
                NPM_INCLUDE_OPTIONAL,
                NPM_FOREGROUND_SCRIPTS,
            ];
            force_args.extend(script_args.iter().map(String::as_str));
            force_args.push(&prefix_arg);
            force_args.push(registry_arg);
            force_args.push(package);
            let (force_success, force_stderr) =
                run_npm_streaming(&force_args, task_id, emitter).await?;
            if !force_success {
                let err = force_stderr.trim().to_string();
                let msg = if err.is_empty() {
                    format!(
                        "failed to install npm package (user prefix {}, --force)",
                        prefix.display()
                    )
                } else {
                    format!(
                        "failed to install npm package (user prefix {}, --force): {err}",
                        prefix.display()
                    )
                };
                return Err(AcpError::protocol(msg));
            }
            // --force succeeded, fall through to PATH setup below.
        } else {
            let err = stderr.trim().to_string();
            let msg = if err.is_empty() {
                format!(
                    "failed to install npm package globally (user prefix {})",
                    prefix.display()
                )
            } else {
                format!(
                    "failed to install npm package globally (user prefix {}): {err}",
                    prefix.display()
                )
            };
            return Err(AcpError::protocol(msg));
        }
    }

    // Make sure the user prefix bin dir is in PATH for subsequent `which` lookups.
    crate::process::ensure_user_npm_prefix_in_path();

    Ok(())
}

async fn uninstall_npm_global_package(package: &str) -> Result<(), AcpError> {
    let package_name = package_name_from_spec(package);

    if !package_name.is_empty() {
        // Try uninstalling from the default global prefix.
        let output = crate::process::tokio_command("npm")
            .arg("uninstall")
            .arg("-g")
            .arg(&package_name)
            .output()
            .await
            .map_err(|e| AcpError::protocol(format!("failed to run npm uninstall -g: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // EACCES: the package may have been installed to the user-local
            // prefix via the EACCES fallback — try uninstalling from there.
            if stderr.contains("EACCES") {
                return uninstall_npm_from_user_prefix(&package_name).await;
            }
            let err = stderr.trim().to_string();
            let msg = if err.is_empty() {
                "failed to uninstall npm package globally".to_string()
            } else {
                format!("failed to uninstall npm package globally: {err}")
            };
            return Err(AcpError::protocol(msg));
        }

        // Also try removing from the user prefix (best-effort) in case the
        // package was installed in both locations.
        let _ = uninstall_npm_from_user_prefix(&package_name).await;
    }

    Ok(())
}

/// Uninstall an npm package from the user-local prefix (`~/.heph-work/npm-global/`).
async fn uninstall_npm_from_user_prefix(package_name: &str) -> Result<(), AcpError> {
    let prefix = match crate::process::user_npm_prefix() {
        Some(p) if p.exists() => p,
        _ => return Ok(()),
    };

    let prefix_arg = format!("--prefix={}", prefix.display());
    let output = crate::process::tokio_command("npm")
        .arg("uninstall")
        .arg("-g")
        .arg(&prefix_arg)
        .arg(package_name)
        .output()
        .await
        .map_err(|e| {
            AcpError::protocol(format!(
                "failed to run npm uninstall -g with user prefix: {e}"
            ))
        })?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if err.is_empty() {
            format!(
                "failed to uninstall npm package from user prefix (exit code {})",
                output.status.code().unwrap_or(-1)
            )
        } else {
            format!("failed to uninstall npm package from user prefix: {err}")
        };
        return Err(AcpError::protocol(msg));
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillStorageKind {
    SkillDirectoryOnly,
    SkillDirectoryOrMarkdownFile,
}

#[derive(Debug, Clone)]
pub(crate) struct SkillStorageSpec {
    pub kind: SkillStorageKind,
    pub global_dirs: Vec<PathBuf>,
    pub project_rel_dirs: Vec<&'static str>,
}

fn home_dir_or_default() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn codex_home_dir() -> PathBuf {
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

fn codex_config_toml_path() -> PathBuf {
    codex_home_dir().join("config.toml")
}

fn codex_auth_json_path() -> PathBuf {
    codex_home_dir().join("auth.json")
}

/// OpenCode 2's global config file: the `opencode.jsonc` or `opencode.json`
/// that wins in its config directory (`OPENCODE_CONFIG_DIR`, else
/// `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`; see
/// `acp::opencode_config`). 1.x's `config.json` is not read by OpenCode 2, so it
/// is no fallback.
fn resolve_opencode_config_path() -> PathBuf {
    crate::acp::opencode_config::config_file().unwrap_or_else(|| {
        home_dir_or_default()
            .join(".config")
            .join("opencode")
            .join(crate::acp::opencode_config::CONFIG_FILE_NAMES[0])
    })
}

/// OpenCode's config as the user wrote it — comments, trailing commas and
/// formatting included — so the panel's raw editor round-trips it and its
/// structured editors change single keys in place. Text that does not parse is
/// handed over as well: the panel shows it and refuses structured edits, where
/// an empty config would invite a save that replaces the user's file.
fn load_opencode_config_text() -> Option<String> {
    let raw = fs::read_to_string(resolve_opencode_config_path()).ok()?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    (!raw.trim().is_empty()).then(|| raw.to_string())
}

/// The MCP write lock, for the settings writers below that replace a file
/// the MCP page also edits — `mcpServers` lives in Qoder's and Gemini's
/// `settings.json`, `[mcp_servers]` in Grok's `config.toml`, `mcp_servers`
/// in Hermes' `config.yaml`, `mcp.servers` in OpenCode's config, and Claude
/// Code's `settings.json` holds the `enabledPlugins` the MCP engine keeps in
/// step. One writer at a time keeps a save here from landing in the middle
/// of an `mcp_apply` (see `commands::mcp_engine::lock`).
///
/// Taken by each writer for its own read-modify-write, never around a call
/// to another one that takes it: the lock is not re-entrant.
fn mcp_write_lock() -> Result<crate::commands::mcp_engine::lock::McpWriteGuard, AcpError> {
    crate::commands::mcp_engine::lock::acquire_blocking()
        .map_err(|e| AcpError::protocol(e.to_string()))
}

/// Write the panel's OpenCode config text as is, once it parses as OpenCode
/// would parse it (JSON with comments and trailing commas, an object at the
/// root). Written atomically, so OpenCode never reads a half-written file.
fn persist_opencode_config_text(text: &str) -> Result<(), AcpError> {
    crate::acp::opencode_config::parse_object(text)
        .map_err(|e| AcpError::protocol(format!("invalid OpenCode config: {e}")))?;
    let text = if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    };
    // `mcp.servers` lives in this file.
    let _mcp_lock = mcp_write_lock()?;
    crate::acp::opencode_config::write_atomic(&resolve_opencode_config_path(), &text)
        .map_err(|e| AcpError::protocol(format!("write OpenCode config failed: {e}")))
}

fn load_codex_auth_json_raw() -> Option<String> {
    fs::read_to_string(codex_auth_json_path()).ok()
}

fn load_codex_config_toml_raw() -> Option<String> {
    fs::read_to_string(codex_config_toml_path()).ok()
}

/// Read the compact codex model-catalog *source* sidecar (written next to the
/// generated catalog) so the structured editor can round-trip the list in
/// api-key mode, where no DB provider owns it.
fn load_codex_model_catalog_source_raw() -> Option<String> {
    let home = codex_home_dir();
    // 1. Heph Work's own source sidecar → an exact, byte-stable round-trip.
    if let Ok(raw) = fs::read_to_string(home.join(crate::acp::codex_model_catalog::SOURCE_REL)) {
        return Some(raw);
    }
    // 2. No sidecar: adopt a pre-existing `model_catalog_json` the user (or an
    //    older Heph Work) wrote by hand, so the editor shows those models instead of
    //    appearing empty — and the next save reproduces them rather than dropping
    //    the reference.
    import_existing_codex_catalog_source(&home)
}

/// Resolve a `model_catalog_json` value into an absolute path the way codex does:
/// `~/…` against the home dir, absolute paths verbatim, and everything else
/// relative to `CODEX_HOME`.
fn resolve_codex_home_relative(value: &str, codex_home: &Path) -> PathBuf {
    if value == "~" {
        return home_dir_or_default();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home_dir_or_default().join(rest);
    }
    let p = Path::new(value);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        codex_home.join(value)
    }
}

/// Read a pre-existing `model_catalog_json` catalog referenced by
/// `~/.codex/config.toml` and project it into Heph Work's compact source shape.
/// Returns `None` when there is no reference, the file is missing/oversized/not
/// valid JSON, or it yields no usable models.
fn import_existing_codex_catalog_source(codex_home: &Path) -> Option<String> {
    let toml_value = fs::read_to_string(codex_home.join("config.toml"))
        .ok()?
        .parse::<toml::Value>()
        .ok()?;
    let rel = toml_value
        .get("model_catalog_json")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let catalog_path = resolve_codex_home_relative(rel, codex_home);
    // Guard against pathological files (the shape is a small models array).
    let meta = fs::metadata(&catalog_path).ok()?;
    if meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let catalog: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&catalog_path).ok()?).ok()?;

    let root_model = toml_value.get("model").and_then(toml::Value::as_str);
    let snapshot = crate::acp::codex_catalog_source::cached_or_bundled_snapshot();
    let config = crate::acp::codex_model_catalog::import_catalog(&catalog, root_model, &snapshot);
    if crate::acp::codex_model_catalog::is_effectively_empty(&config, &snapshot) {
        return None;
    }
    serde_json::to_string(&config).ok()
}

/// Project codex `config.toml` text into the launch-relevant config map shared
/// by the settings read-back and the staleness fingerprint. Pure (no I/O) so it
/// is unit-testable; [`load_codex_local_config_json`] is the on-disk wrapper
/// that also folds in the api key from `auth.json`.
///
/// `apiBaseUrl` / `model` / `env` mirror back into the codex runtime env via
/// [`build_runtime_env_from_setting`] (they map to `OPENAI_*`); `modelProvider`
/// deliberately does NOT (it is not an `AgentRuntimeConfig` field). It is still
/// included so a provider switch is visible to the fingerprint even when the
/// resolved `base_url` is unchanged — two providers can share one endpoint yet
/// differ in `wire_api` / auth. Before codex-acp 1.0.1 this was caught only
/// incidentally by the injected `MODEL_PROVIDER` launch env; that injection is
/// gone now that resume reads `model_provider` from config.toml (#224), so the
/// fingerprint must carry the name itself.
fn codex_config_projection_from_toml(raw_toml: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut merged = serde_json::Map::new();
    let Ok(value) = raw_toml.parse::<toml::Value>() else {
        return merged;
    };

    if let Some(model) = value
        .get("model")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        merged.insert(
            "model".to_string(),
            serde_json::Value::String(model.to_string()),
        );
    }

    let model_provider = value
        .get("model_provider")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string);

    if let Some(provider) = &model_provider {
        merged.insert(
            "modelProvider".to_string(),
            serde_json::Value::String(provider.clone()),
        );
    }

    let mut api_base_url: Option<String> = None;
    if let Some(provider) = &model_provider {
        api_base_url = value
            .get("model_providers")
            .and_then(|table| table.get(provider.as_str()))
            .and_then(|table| table.get("base_url"))
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string);
    }
    if api_base_url.is_none() {
        api_base_url = value
            .get("model_providers")
            .and_then(|table| table.as_table())
            .and_then(|providers| {
                providers.values().find_map(|item| {
                    item.get("base_url")
                        .and_then(|base| base.as_str())
                        .map(str::trim)
                        .filter(|base| !base.is_empty())
                        .map(str::to_string)
                })
            });
    }
    if let Some(base_url) = api_base_url {
        merged.insert(
            "apiBaseUrl".to_string(),
            serde_json::Value::String(base_url),
        );
    }

    if let Some(env) = value.get("env").and_then(|item| item.as_table()) {
        let mut env_map = serde_json::Map::new();
        for (key, item) in env {
            let Some(raw) = item.as_str() else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            env_map.insert(
                key.to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
        if !env_map.is_empty() {
            merged.insert("env".to_string(), serde_json::Value::Object(env_map));
        }
    }

    // `[features].default_mode_request_user_input` — the flag that lets codex
    // call `request_user_input` outside Plan mode, i.e. whether Heph Work's
    // question cards can appear in an ordinary turn at all
    // (openai/codex#24750). Feature flags are resolved when the thread is
    // created, so flipping this only reaches a session that starts afterwards;
    // folding it into the fingerprint is what tells the user their RUNNING
    // sessions need a restart. Same false-is-default rule as the sandbox keys
    // below: absent and `false` both stay out, so a config nobody touched keeps
    // its historical fingerprint.
    if value
        .get("features")
        .and_then(|table| table.get("default_mode_request_user_input"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
    {
        merged.insert(
            "defaultModeRequestUserInput".to_string(),
            serde_json::Value::Bool(true),
        );
    }

    // Sandbox / approval keys. codex reads these when a thread is created
    // (`thread/start`), never mid-session, so a panel edit must mark running
    // sessions restart-required — and the fingerprint is the only channel that
    // does that. Like `modelProvider` above, they deliberately do NOT mirror
    // into the runtime env; `AgentRuntimeConfig` simply ignores them (it has no
    // `deny_unknown_fields`). Only non-default values are folded in so an
    // untouched config keeps its historical fingerprint.
    let sandbox = parse_codex_sandbox_settings(raw_toml);
    if let Some(policy) = sandbox.approval_policy {
        merged.insert(
            "approvalPolicy".to_string(),
            serde_json::Value::String(policy),
        );
    }
    if let Some(granular) = sandbox.granular {
        if let Ok(value) = serde_json::to_value(granular) {
            merged.insert("approvalGranular".to_string(), value);
        }
    }
    if let Some(mode) = sandbox.sandbox_mode {
        merged.insert("sandboxMode".to_string(), serde_json::Value::String(mode));
    }
    let ws = sandbox.workspace_write;
    if !ws.writable_roots.is_empty()
        || ws.network_access
        || ws.exclude_tmpdir_env_var
        || ws.exclude_slash_tmp
    {
        if let Ok(value) = serde_json::to_value(&ws) {
            merged.insert("sandboxWorkspaceWrite".to_string(), value);
        }
    }

    merged
}

fn load_codex_local_config_json() -> Option<String> {
    let mut merged = match fs::read_to_string(codex_config_toml_path()) {
        Ok(raw_toml) => codex_config_projection_from_toml(&raw_toml),
        Err(_) => serde_json::Map::new(),
    };

    if let Ok(raw_auth) = fs::read_to_string(codex_auth_json_path()) {
        if let Ok(auth) = serde_json::from_str::<serde_json::Value>(&raw_auth) {
            if let Some(api_key) = auth
                .get("OPENAI_API_KEY")
                .and_then(|item| item.as_str())
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                merged.insert(
                    "apiKey".to_string(),
                    serde_json::Value::String(api_key.to_string()),
                );
            }
        }
    }

    if merged.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(merged)).ok()
}

/// The plain-string `approval_policy` values codex accepts.
/// `AskForApproval` also has a `Granular(GranularApprovalConfig)` variant, which
/// is a TOML *table* rather than a string and is handled separately.
const CODEX_APPROVAL_POLICIES: &[&str] = &["on-request", "never"];

/// The string `approval_policy` codex retired: from 0.160 at the latest, a
/// config.toml carrying it makes codex refuse to load the config at all
/// ("approval_policy = \"untrusted\" is no longer supported; remove this
/// setting"), so no Codex session starts — in Heph Work or in the Codex CLI.
/// Still READ, so the panel can show the value it found and say it has to go;
/// never written.
const CODEX_RETIRED_APPROVAL_POLICY: &str = "untrusted";

/// `SandboxMode` — the complete upstream vocabulary.
const CODEX_SANDBOX_MODES: &[&str] = &["read-only", "workspace-write", "danger-full-access"];

/// Parse the sandbox / approval keys backing the Codex panel's structured
/// controls from a raw `~/.codex/config.toml`. Read-only; uses the `toml` crate
/// so inline tables (`approval_policy = { granular = { … } }`), dotted keys and
/// arrays all read correctly. A malformed file yields defaults — the panel then
/// shows "unset" and the raw editor below it is where the user fixes the syntax.
fn parse_codex_sandbox_settings(raw_toml: &str) -> CodexSandboxSettings {
    let Ok(table) = raw_toml.parse::<toml::Table>() else {
        return CodexSandboxSettings::default();
    };

    // `approval_policy` is an externally tagged enum: a bare string for the unit
    // variants, or a single-key table for `granular`. `on-failure` is a serde
    // alias of `on-request` upstream, so it is folded here rather than shown as
    // a fourth option the panel would have to round-trip.
    let approval_item = table.get("approval_policy");
    let approval_policy = approval_item
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .map(|value| match value {
            "on-failure" => "on-request",
            other => other,
        })
        .filter(|value| {
            CODEX_APPROVAL_POLICIES.contains(value) || *value == CODEX_RETIRED_APPROVAL_POLICY
        })
        .map(str::to_string);
    let granular = approval_item
        .and_then(toml::Value::as_table)
        .and_then(|policy| policy.get("granular"))
        .and_then(toml::Value::as_table)
        .map(|granular| {
            let flag = |key: &str| {
                granular
                    .get(key)
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(false)
            };
            CodexGranularApproval {
                sandbox_approval: flag("sandbox_approval"),
                rules: flag("rules"),
                skill_approval: flag("skill_approval"),
                request_permissions: flag("request_permissions"),
                mcp_elicitations: flag("mcp_elicitations"),
            }
        });

    let sandbox_mode = table
        .get("sandbox_mode")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| CODEX_SANDBOX_MODES.contains(value))
        .map(str::to_string);

    let ws = table
        .get("sandbox_workspace_write")
        .and_then(toml::Value::as_table);
    let ws_flag = |key: &str| {
        ws.and_then(|t| t.get(key))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    };
    let writable_roots = ws
        .and_then(|t| t.get("writable_roots"))
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    CodexSandboxSettings {
        approval_policy,
        granular,
        sandbox_mode,
        workspace_write: CodexWorkspaceWrite {
            writable_roots,
            network_access: ws_flag("network_access"),
            exclude_tmpdir_env_var: ws_flag("exclude_tmpdir_env_var"),
            exclude_slash_tmp: ws_flag("exclude_slash_tmp"),
        },
        shadowed_by_default_permissions: table.contains_key("default_permissions"),
        has_permissions_table: table
            .get("permissions")
            .and_then(toml::Value::as_table)
            .is_some_and(|profiles| !profiles.is_empty()),
    }
}

/// A `writable_roots` entry codex will accept as-is. Upstream types the field as
/// `AbsolutePathBuf`, but a relative entry does NOT error — it is resolved
/// against `CODEX_HOME`, so `"rel/dir"` silently becomes `~/.codex/rel/dir`.
/// Rejecting it here is the only way the user learns their path was not what
/// they meant. Both POSIX (`/x`) and Windows (`C:\x`, `\\server\share`) shapes
/// are accepted regardless of the host, since the config file is portable.
fn is_absolute_config_path(value: &str) -> bool {
    let value = value.trim();
    if value.starts_with('/') || value.starts_with("\\\\") {
        return true;
    }
    let mut chars = value.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(drive), Some(':'), Some('\\' | '/')) => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Apply the Codex panel's sandbox / approval PATCH to the raw config.toml text,
/// format-preservingly (comments and unmanaged keys are kept). Values are
/// validated against the upstream vocabularies first, so a UI bug can never
/// write a config codex refuses to load.
///
/// Only the fields the patch actually carries are touched — see
/// [`CodexSandboxStructuredConfig`] for why that matters. Within a carried
/// field the removal rules match codex's own defaults: an unset approval/sandbox
/// drops its key; a `false` flag or empty `writable_roots` drops that key; and a
/// `[sandbox_workspace_write]` left with no keys at all drops the section.
pub(crate) fn apply_codex_sandbox_config(
    base_toml: &str,
    settings: &CodexSandboxStructuredConfig,
) -> Result<String, AcpError> {
    let mut doc = base_toml
        .parse::<toml_edit::Document>()
        .map_err(|e| AcpError::protocol(format!("invalid codex config.toml: {e}")))?;

    // `approval_policy` is one externally tagged key, so the preset and the
    // granular table travel together: either both absent (leave the key alone)
    // or both present with at most one carrying a value.
    let approval = settings
        .approval_policy
        .as_ref()
        .map(|policy| policy.as_deref());
    let granular = settings.granular;
    if approval.is_some() || granular.is_some() {
        let preset = approval.flatten();
        let granular = granular.flatten();
        if preset.is_some() && granular.is_some() {
            return Err(AcpError::protocol(
                "approval_policy cannot be both a preset and a granular table",
            ));
        }
        match (preset, granular) {
            (Some(policy), _) => {
                let policy = policy.trim();
                if !CODEX_APPROVAL_POLICIES.contains(&policy) {
                    return Err(AcpError::protocol(
                        if policy == CODEX_RETIRED_APPROVAL_POLICY {
                            "codex no longer accepts approval_policy = \"untrusted\": \
                             it refuses to start with it"
                                .to_string()
                        } else {
                            format!("unsupported codex approval_policy: {policy}")
                        },
                    ));
                }
                // Assigning a value over an existing `[approval_policy.granular]`
                // table replaces the whole item, which is what switching away
                // from granular must do — an emptied table would fail to
                // deserialize.
                doc["approval_policy"] = toml_edit::value(policy);
            }
            (None, Some(granular)) => {
                // All five keys are always written: `sandbox_approval`, `rules`
                // and `mcp_elicitations` have no upstream default, so a partial
                // table makes codex refuse to load the config.
                let mut table = toml_edit::Table::new();
                table.insert(
                    "sandbox_approval",
                    toml_edit::value(granular.sandbox_approval),
                );
                table.insert("rules", toml_edit::value(granular.rules));
                table.insert("skill_approval", toml_edit::value(granular.skill_approval));
                table.insert(
                    "request_permissions",
                    toml_edit::value(granular.request_permissions),
                );
                table.insert(
                    "mcp_elicitations",
                    toml_edit::value(granular.mcp_elicitations),
                );
                let mut parent = toml_edit::Table::new();
                parent.insert("granular", toml_edit::Item::Table(table));
                doc["approval_policy"] = toml_edit::Item::Table(parent);
            }
            (None, None) => {
                doc.remove("approval_policy");
            }
        }
    }

    if let Some(mode) = settings.sandbox_mode.as_ref() {
        match mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(mode) => {
                if !CODEX_SANDBOX_MODES.contains(&mode) {
                    return Err(AcpError::protocol(format!(
                        "unsupported codex sandbox_mode: {mode}"
                    )));
                }
                doc["sandbox_mode"] = toml_edit::value(mode);
            }
            None => {
                doc.remove("sandbox_mode");
            }
        }
    }

    let roots = match settings.writable_roots.as_ref() {
        Some(roots) => {
            let roots: Vec<String> = roots
                .iter()
                .map(|root| root.trim().to_string())
                .filter(|root| !root.is_empty())
                .collect();
            if let Some(bad) = roots.iter().find(|root| !is_absolute_config_path(root)) {
                return Err(AcpError::protocol(format!(
                    "writable_roots entries must be absolute paths (codex resolves relative entries against CODEX_HOME): {bad}"
                )));
            }
            Some(roots)
        }
        None => None,
    };
    let ws_flags = [
        ("network_access", settings.network_access),
        ("exclude_tmpdir_env_var", settings.exclude_tmpdir_env_var),
        ("exclude_slash_tmp", settings.exclude_slash_tmp),
    ];
    if roots.is_some() || ws_flags.iter().any(|(_, flag)| flag.is_some()) {
        let item = &mut doc["sandbox_workspace_write"];
        if item.is_none() {
            *item = toml_edit::Item::Table(toml_edit::Table::new());
        } else if item.as_table_like_mut().is_none() {
            return Err(AcpError::protocol(
                "cannot set [sandbox_workspace_write]: it exists but is not a table",
            ));
        }
        if let Some(table) = item.as_table_like_mut() {
            if let Some(roots) = roots {
                if roots.is_empty() {
                    table.remove("writable_roots");
                } else {
                    let mut array = toml_edit::Array::new();
                    for root in &roots {
                        array.push(root.as_str());
                    }
                    table.insert("writable_roots", toml_edit::value(array));
                }
            }
            for (key, flag) in ws_flags {
                match flag {
                    Some(true) => {
                        table.insert(key, toml_edit::value(true));
                    }
                    // `false` is codex's own default for every flag here, so
                    // removing the key and writing `= false` are equivalent —
                    // removing keeps the file minimal.
                    Some(false) => {
                        table.remove(key);
                    }
                    None => {}
                }
            }
        }
        // Prune a section the patch just emptied — including one that was
        // already empty in the base — so no bare `[sandbox_workspace_write]`
        // header is left behind.
        if doc
            .get("sandbox_workspace_write")
            .and_then(|item| item.as_table_like())
            .is_some_and(|table| table.is_empty())
        {
            doc.remove("sandbox_workspace_write");
        }
    }

    Ok(doc.to_string())
}

/// Read the raw `~/.grok/config.toml` for the Grok settings panel's config-file
/// editor. `GROK_HOME` is honored via `resolve_grok_home_dir`. Returns `None`
/// when the file is absent (Grok writes it lazily on first `grok login`/run).
fn load_grok_config_toml_raw() -> Option<String> {
    fs::read_to_string(crate::parsers::grok::resolve_grok_home_dir().join("config.toml")).ok()
}

/// Read `~/.grok/config.toml` for use as the base of a structured merge. A
/// missing file yields an empty base (the merge then creates it), but any OTHER
/// read error is propagated rather than collapsed to `""` — collapsing would let
/// a transient failure clobber the user's real config with a 2-key file.
fn read_grok_config_or_empty() -> Result<String, AcpError> {
    let path = crate::parsers::grok::resolve_grok_home_dir().join("config.toml");
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(AcpError::protocol(format!(
            "read grok config.toml failed: {e}"
        ))),
    }
}

/// Persist the Grok settings panel's edited `~/.grok/config.toml` back to disk.
/// Validates it parses as TOML first so a malformed edit never truncates the
/// user's real config. Unlike Codex there is no companion auth.json — Grok auth
/// lives in `~/.grok/auth.json` written by `grok login`, untouched here.
fn persist_grok_native_config_files(grok_config_toml: Option<&str>) -> Result<(), AcpError> {
    if let Some(raw_toml) = grok_config_toml {
        toml::from_str::<toml::Table>(raw_toml)
            .map_err(|e| AcpError::protocol(format!("invalid grok config.toml: {e}")))?;
        let path = crate::parsers::grok::resolve_grok_home_dir().join("config.toml");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AcpError::protocol(format!("create grok directory failed: {e}")))?;
        }
        fs::write(&path, raw_toml)
            .map_err(|e| AcpError::protocol(format!("write grok config.toml failed: {e}")))?;
    }

    Ok(())
}

/// Parse the scalar keys that back the Grok settings panel's structured controls
/// from a raw `~/.grok/config.toml`. Read-only; uses the `toml` crate. Absent
/// keys (or a malformed file) yield `None` fields — the panel then shows the
/// "unset / default" option. Keys mirror docs.x.ai/build/settings/reference.
fn parse_grok_settings(raw_toml: &str) -> GrokSettings {
    let table = raw_toml.parse::<toml::Table>().ok();
    let get = |section: &str, key: &str| -> Option<String> {
        // `as_table` here also matches TOML inline tables, so
        // `models = { default_reasoning_effort = "high" }` reads correctly too.
        table
            .as_ref()?
            .get(section)?
            .as_table()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };

    // Read a scalar / integer from a `[model.<id>]` block for a given id.
    let model_str = |id: &str, key: &str| -> Option<String> {
        table
            .as_ref()?
            .get("model")?
            .as_table()?
            .get(id)?
            .as_table()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    };
    let model_int = |id: &str, key: &str| -> Option<i64> {
        table
            .as_ref()?
            .get("model")?
            .as_table()?
            .get(id)?
            .as_table()?
            .get(key)?
            .as_integer()
    };

    // The heph-work-managed custom model = `[models].default`, but only when a
    // matching `[model.<default>]` table exists — a hand-set stock default that
    // has no `[model.*]` block is left untracked (the panel shows it empty).
    let custom_model_id = get("models", "default").filter(|id| {
        table
            .as_ref()
            .and_then(|t| t.get("model"))
            .and_then(|m| m.as_table())
            .and_then(|m| m.get(id.as_str()))
            .and_then(|entry| entry.as_table())
            .is_some()
    });

    let (custom_base_url, custom_api_key, custom_api_backend, custom_context_window) =
        match custom_model_id.as_deref() {
            Some(id) => (
                model_str(id, "base_url"),
                model_str(id, "api_key"),
                model_str(id, "api_backend"),
                model_int(id, "context_window"),
            ),
            None => (None, None, None, None),
        };
    let custom_reasoning_efforts = custom_model_id
        .as_deref()
        .and_then(|id| {
            table
                .as_ref()?
                .get("model")?
                .as_table()?
                .get(id)?
                .as_table()?
                .get(GROK_REASONING_EFFORTS_KEY)?
                .as_array()
        })
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| match entry {
                    toml::Value::String(level) => grok_effort_level(level),
                    toml::Value::Table(t) => grok_effort_level(t.get("value")?.as_str()?),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let auto_compact_threshold_percent = table
        .as_ref()
        .and_then(|t| t.get("session"))
        .and_then(|s| s.as_table())
        .and_then(|s| s.get("auto_compact_threshold_percent"))
        .and_then(|v| v.as_integer());

    let custom_extra_models = match custom_model_id.as_deref() {
        Some(main) => table
            .as_ref()
            .and_then(|t| t.get("model"))
            .and_then(|m| m.as_table())
            .map(|models| {
                models
                    .iter()
                    .filter(|(key, entry)| {
                        key.as_str() != main
                            && entry.get("model_provider").and_then(|v| v.as_str())
                                == Some(GROK_HEPH_WORK_PROVIDER)
                    })
                    .map(|(key, _)| key.clone())
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };

    GrokSettings {
        default_reasoning_effort: get("models", "default_reasoning_effort"),
        permission_mode: get("ui", "permission_mode")
            .map(|v| migrate_grok_permission_mode(&v).to_string()),
        custom_model_id,
        custom_base_url,
        custom_api_key,
        custom_api_backend,
        custom_context_window,
        custom_reasoning_efforts,
        custom_extra_models,
        auto_compact_threshold_percent,
    }
}

/// `[model.<id>].reasoning_efforts` — the per-model reasoning-effort levels
/// (Grok's config reference: "Allowed reasoning-effort values for this model.
/// When omitted, the menu comes from the endpoint's `/v1/models` row"). That
/// endpoint is Grok's model catalog (xAI's, or `[endpoints].models_base_url`),
/// matched by model id: grok 1.0.62, 1.0.70 and 1.0.77 never fetch the list of
/// a model's own `base_url`, so a custom model the catalog lacks has levels
/// only from here.
const GROK_REASONING_EFFORTS_KEY: &str = "reasoning_efforts";

/// One `reasoning_efforts` level as the panel compares it: trimmed and
/// lowercased, since Grok parses levels case-insensitively. `None` for an empty
/// string, which no level can be.
fn grok_effort_level(raw: &str) -> Option<String> {
    let level = raw.trim().to_ascii_lowercase();
    (!level.is_empty()).then_some(level)
}

/// grok's real `--permission-mode` enum (docs.x.ai / verified against the
/// 0.2.99 binary). Heph Work historically wrote a heph-work-invented
/// `permission_mode = "always-approve"` / `"ask"` into `~/.grok/config.toml`,
/// neither of which grok accepts — `grok --permission-mode always-approve`
/// errors out. `migrate_grok_permission_mode` maps those legacy markers onto the
/// real modes so the settings dropdown, the launch flag, and grok's own TUI all
/// agree.
const GROK_PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "auto",
    "dontAsk",
    "bypassPermissions",
    "plan",
];

/// Legacy → real `permission_mode` value mapping (see [`GROK_PERMISSION_MODES`]).
/// Unknown values pass through untouched (a user hand-editing config.toml to a
/// real grok mode is preserved).
fn migrate_grok_permission_mode(value: &str) -> &str {
    match value {
        "always-approve" => "bypassPermissions",
        "ask" => "default",
        other => other,
    }
}

/// Pure helper: the `--permission-mode` value this Grok `config.toml` should hand
/// the ACP launch, or `None` to pass no flag. `default` (grok's own default —
/// ACP permission requests flow to Heph Work's UI) and unset/unrecognized values map
/// to `None`, preserving the historical "ask" behaviour where Heph Work prompts.
fn grok_config_permission_mode(config_toml: &str) -> Option<String> {
    parse_grok_settings(config_toml)
        .permission_mode
        .filter(|m| m != "default" && GROK_PERMISSION_MODES.contains(&m.as_str()))
}

/// The `--permission-mode <value>` Grok's ACP launch should carry, read from the
/// global `~/.grok/config.toml` `[ui].permission_mode` (legacy-migrated by
/// `parse_grok_settings`). Best-effort: a missing/unreadable/`default` config
/// yields `None`, so the default preserves Heph Work's ability to prompt for approvals.
pub(crate) fn grok_launch_permission_mode() -> Option<String> {
    load_grok_config_toml_raw().and_then(|raw| grok_config_permission_mode(&raw))
}

/// Map a `~/.codex/config.toml` sandbox/approval pair onto the `INITIAL_AGENT_MODE`
/// preset id codex-acp accepts (`read-only` / `workspace-write` / `agent` /
/// `agent-full-access`).
///
/// ## Why this mapping has to exist at all
///
/// codex-acp re-sends its OWN `approvalPolicy` + `sandboxPolicy` on every
/// `runTurn`, taken from an `AgentMode` seeded once per session from
/// `INITIAL_AGENT_MODE` (default `agent` = `on-request` + `workspace-write`).
/// So `approval_policy` / `sandbox_mode` in `config.toml` are **dead** for any
/// Heph Work session — chat and work task alike — even though Heph Work's Codex panel
/// reads, writes and fingerprints them (#442). This env var is the only
/// launch-time channel that makes the user's own config mean anything, exactly
/// like [`grok_launch_permission_mode`] above.
///
/// ## What the presets mean, per adapter generation
///
/// | preset | ≤1.6.2 | 1.7.0–1.13.x | ≥2.0.0 |
/// |---|---|---|---|
/// | `read-only` | read-only | workspace-write, reviewer `user` | read-only, reviewer `user` |
/// | `workspace-write` | — | — | workspace-write, reviewer `user` |
/// | `agent` (DEFAULT) | workspace-write | workspace-write, reviewer `auto_review` | same |
/// | `agent-full-access` | danger-full-access, `never` | same | same |
///
/// codex-acp 2.0.0 (#480, "restore read-only mode") puts the read-only sandbox
/// back under `read-only` ("Read-only") and moves the 1.7.0 meaning of that id —
/// a writable workspace whose every escalation goes to the user — to a NEW id,
/// `workspace-write` ("Workspace access"). That new preset is the exact image
/// of the codex CLI default (`sandbox_mode = "workspace-write"` with an
/// on-request approval policy the user adjudicates), which none of 1.7.0's
/// three presets was. An id an adapter does not know is not an error:
/// `AgentMode.getInitialAgentMode` falls back to the DEFAULT (`agent`) on every
/// version, so injecting `workspace-write` into a ≤1.13.x adapter yields exactly
/// what this mapping chose before 2.0.0 existed.
///
/// 1.7.0 redefined these. `read-only` used to carry a genuinely read-only
/// sandbox; it now carries `workspaceWrite` like `agent`, and the two are
/// separated by a new `approvalsReviewer` axis instead — `user` routes every
/// escalation to the person, `auto_review` puts codex's Guardian model in front
/// of it and only forwards what that judges unsafe (verified in the `@openai/
/// codex` 0.148 binary: an `ApprovalsReviewer` enum plus a `guardian_*`
/// telemetry surface carrying `risk_level` / `user_authorization`; codex's own
/// `AskForApproval` vocabulary lists `on_request` and `on_request_auto_review`
/// as DISTINCT policies).
///
/// ## Why it keys off the sandbox
///
/// The sandbox is the only axis where guessing wrong ENLARGES access, so it
/// alone selects the preset; `approval_policy` is demoted to a gate that can
/// only PREVENT choosing full-access. Invariants:
///
/// 1. never widen the sandbox — the result is identical or tighter;
/// 2. never select `never` (no approvals at all) unless the config already says
///    exactly that.
///
/// ## Why the reviewer axis is NOT used to select
///
/// It is tempting to answer 1.7.0's redefinition by injecting `read-only` (the
/// only user-reviewed preset) whenever the config asks to be consulted. That is
/// wrong for two independent reasons:
///
/// - **It breaks older adapters.** `supports_custom_version()` is true for npx
///   agents, so a user may pin codex-acp ≤1.6.2, where `read-only` is still a
///   genuinely READ-ONLY sandbox. Injecting it for a `workspace-write` config
///   would leave that agent unable to write any file — a silent, hard break.
///   No preset injection is version-stable across the 1.6/1.7 boundary
///   (`read-only` changed sandbox, `agent` changed reviewer), and
///   `INITIAL_AGENT_MODE` is decided BEFORE launch, so the adapter's real
///   version is not knowable here without an `npm list -g` spawn on the connect
///   path.
/// - **It could not help the majority anyway.** This mapping only fires when
///   the user wrote a `sandbox_mode`. Everyone else gets no injection and so
///   lands on the adapter's default `agent` — i.e. `auto_review` — regardless.
///   Overriding the vendor's consent default for the minority who happened to
///   write a sandbox key, while breaking their older pins, is not a coherent
///   trade.
///
/// So the reviewer change is treated as what it is: an upstream default that
/// every ACP client now inherits. Heph Work DISCLOSES it in the Codex panel, and the
/// composer's approval-preset selector remains the first-class, per-session
/// control for a user who wants to adjudicate directly.
///
/// 2.0.0 dissolves that dilemma for the WRITABLE case, which is why a
/// `workspace-write` config now maps to the new `workspace-write` preset: that id
/// means "writable workspace, user-reviewed" on the one generation that has it,
/// and nothing at all — hence the `agent` default, the old answer — on every
/// other. Unlike `read-only`, there is no version on which it narrows the
/// sandbox, so the first objection above does not apply to it.
///
/// ## What is deliberately NOT preserved
///
/// `untrusted` is not in codex-acp's vocabulary and cannot be preserved, so it
/// lands on `on-request`. That is a RELAXATION, not a tightening: `untrusted`
/// asks for everything outside its safe-list, whereas `on-request` lets the
/// model decide when to escalate, so a sandbox-permitted write stops asking.
/// The loss is inherent to the three presets and is NOT introduced here —
/// injecting nothing (the previous behavior) yields `agent`, i.e. the same
/// `on-request` PLUS a widened sandbox. Mapping is therefore strictly better on
/// the sandbox axis and neutral on the approval axis. It is also moot on the
/// codex Heph Work pins: codex retired `untrusted` and refuses a config carrying it
/// ([`CODEX_RETIRED_APPROVAL_POLICY`]), so no session starts with it at all,
/// and the panel says the value has to go rather than describing a fallback.
///
/// **The read-only sandbox, on codex-acp 1.7.0–1.13.x.** No preset carries one
/// there, and the adapter re-sends the selected preset's `sandboxPolicy` on
/// every `runTurn`, so neither `config.toml` nor the `CODEX_CONFIG`
/// session-config channel can put it back. `read-only` is still the right
/// target for a read-only config — it is the tightest preset on every adapter
/// generation, and 2.0.0 made it a real read-only sandbox again — but on
/// 1.7.0–1.13.x the session really is workspace-writable, which the panel says
/// out loud rather than papering over.
fn codex_initial_agent_mode(settings: &CodexSandboxSettings) -> Option<&'static str> {
    // `default_permissions` makes codex resolve everything through that named
    // profile and IGNORE the root sandbox/approval keys entirely (the panel
    // already warns about this). Those keys are therefore not the effective
    // policy, and mapping them would be reading a source codex itself discards:
    //
    //     approval_policy = "never"
    //     sandbox_mode = "danger-full-access"
    //     default_permissions = ":read-only"
    //
    // codex runs that read-only, but the root keys alone say "full access, no
    // approvals" — and because codex-acp re-sends the preset's policy on every
    // turn, injecting `agent-full-access` here would actually GRANT it. Decline
    // instead. Heph Work cannot resolve the profile, so it must not guess: this
    // leaves codex-acp's own default preset, i.e. exactly the behavior that
    // existed before this mapping (the residual gap between that default and a
    // stricter profile is pre-existing and not something Heph Work can close without
    // implementing codex's whole `[permissions]` resolution).
    if settings.shadowed_by_default_permissions {
        return None;
    }
    // `parse_codex_sandbox_settings` has already folded `on-failure` into
    // `on-request` and dropped anything outside `CODEX_APPROVAL_POLICIES` and
    // the retired `untrusted`.
    let never = settings.approval_policy.as_deref() == Some("never");
    match settings.sandbox_mode.as_deref() {
        // The tightest preset on EVERY adapter generation: a real read-only
        // sandbox on ≤1.6.2 and again from 2.0.0, and workspace-write with
        // user-adjudicated approvals on 1.7.0–1.13.x (see the table above).
        Some("read-only") => Some("read-only"),
        // A writable workspace. With an approval policy that wants the user,
        // 2.0.0's `workspace-write` is the exact image (user-reviewed
        // escalations); an older adapter does not know the id and starts in
        // `agent`, which is what this arm used to pick for everyone. A config
        // that asks for NO approvals has no exact preset on any version:
        // `agent` (a model screens escalations) is the nearest one that does
        // not widen the sandbox.
        Some("workspace-write") if never => Some("agent"),
        Some("workspace-write") => Some("workspace-write"),
        // Full access is the one preset that removes approvals entirely, so it
        // requires the config to say BOTH halves. A danger-full-access sandbox
        // paired with any approval-requiring policy tightens to a writable
        // workspace instead — narrower sandbox, and approvals still happen,
        // routed to the user where the adapter can (`workspace-write`, falling
        // back to `agent` before 2.0.0).
        Some("danger-full-access") if never => Some("agent-full-access"),
        Some("danger-full-access") => Some("workspace-write"),
        // No sandbox expressed → nothing to preserve, so stay out of the way and
        // let codex-acp's own default stand. (codex-acp always sends an explicit
        // sandboxPolicy anyway, so config.toml's sandbox DEFAULT never applies.)
        _ => None,
    }
}

/// The `INITIAL_AGENT_MODE` value codex-acp's launch should carry, derived from
/// the global `~/.codex/config.toml`. Best-effort: a missing/unreadable/
/// unmappable config yields `None`, leaving codex-acp's default preset in place.
pub(crate) fn codex_launch_initial_agent_mode() -> Option<String> {
    let raw = load_codex_config_toml_raw()?;
    let settings = parse_codex_sandbox_settings(&raw);
    codex_initial_agent_mode(&settings).map(str::to_string)
}

/// Merge the Grok panel's structured control values into the raw config.toml
/// text, format-preservingly (comments/layout of unmanaged keys are kept). Each
/// `Some(value)` sets its documented key; each `None` removes it. Returns the
/// new TOML text (still validated on the way to disk by
/// `persist_grok_native_config_files`).
fn apply_grok_structured_config(
    base_toml: &str,
    settings: &GrokStructuredConfig,
) -> Result<String, AcpError> {
    let mut doc = base_toml
        .parse::<toml_edit::Document>()
        .map_err(|e| AcpError::protocol(format!("invalid grok config.toml: {e}")))?;
    set_or_remove_grok_key(
        &mut doc,
        "ui",
        "permission_mode",
        settings.permission_mode.as_deref(),
    )?;
    set_or_remove_grok_key(
        &mut doc,
        "models",
        "default_reasoning_effort",
        settings.default_reasoning_effort.as_deref(),
    )?;
    apply_grok_custom_model(&mut doc, settings)?;
    // `[session].auto_compact_threshold_percent` — clamp to the documented 0–100
    // range so an out-of-band value can never write an invalid config.
    set_or_remove_grok_number(
        &mut doc,
        "session",
        "auto_compact_threshold_percent",
        settings
            .auto_compact_threshold_percent
            .map(|n| n.clamp(0, 100)),
    )?;
    Ok(doc.to_string())
}

/// Write / rename / remove the heph-work-managed custom Grok model. The managed block
/// is anchored as "the `[model.<id>]` whose id equals `[models].default`":
///  - a non-empty `custom_model_id` writes (or renames the previous managed block
///    to) `[model.<id>]` and points `[models].default` at it;
///  - an empty / absent id removes the previously-managed block and, when it still
///    points there, `[models].default`.
///
/// Within an active block `model = "<id>"` is always set and each empty sub-field
/// OMITS its key (empty `base_url` ⇒ Grok's official endpoint). Unmanaged keys the
/// user hand-added to the block are preserved; a rename starts a fresh block,
/// into which a `reasoning_efforts` the panel left alone (`None`) moves along.
/// How the levels are written otherwise: [`grok_tbl_set_reasoning_efforts`].
fn apply_grok_custom_model(
    doc: &mut toml_edit::Document,
    settings: &GrokStructuredConfig,
) -> Result<(), AcpError> {
    // Previously-managed id = current `[models].default`, but only when a matching
    // `[model.<default>]` table exists (so a hand-set stock default is never
    // mistaken for a Heph Work block and removed).
    let prev_id = doc
        .get("models")
        .and_then(|m| m.as_table_like())
        .and_then(|m| m.get("default"))
        .and_then(|d| d.as_str())
        .filter(|id| grok_model_block_exists(doc, id))
        .map(str::to_string);

    let target_id = settings
        .custom_model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match target_id {
        Some(id) => {
            // A rename removes the stale block before writing the new one. Levels
            // the panel left alone (`None`) move to the new block instead of
            // going with the old one.
            let mut carried_efforts = None;
            if let Some(prev) = prev_id.as_deref() {
                if prev != id {
                    if settings.custom_reasoning_efforts.is_none() {
                        carried_efforts =
                            grok_model_block_value(doc, prev, GROK_REASONING_EFFORTS_KEY);
                    }
                    remove_grok_model_block(doc, prev);
                }
            }
            {
                let tbl = grok_model_table_mut(doc, id)?;
                // `model` is the id sent to the API; always kept in sync with <id>.
                grok_tbl_set_str(tbl, "model", Some(id));
                grok_tbl_set_str(tbl, "base_url", trimmed_opt(settings.custom_base_url.as_deref()));
                grok_tbl_set_str(tbl, "api_key", trimmed_opt(settings.custom_api_key.as_deref()));
                grok_tbl_set_str(
                    tbl,
                    "api_backend",
                    trimmed_opt(settings.custom_api_backend.as_deref()),
                );
                grok_tbl_set_int(
                    tbl,
                    "context_window",
                    settings.custom_context_window.filter(|n| *n > 0),
                );
                grok_tbl_set_reasoning_efforts(tbl, settings.custom_reasoning_efforts.as_deref());
                // A block renamed onto keeps a list of its own.
                if let Some(levels) = carried_efforts {
                    if tbl.get(GROK_REASONING_EFFORTS_KEY).is_none() {
                        tbl.insert(GROK_REASONING_EFFORTS_KEY, levels);
                    }
                }
                // The managed model carries its endpoint itself; one that was
                // an extra before stops leaning on Heph Work's provider.
                if tbl.get("model_provider").and_then(|v| v.as_str()) == Some(GROK_HEPH_WORK_PROVIDER) {
                    tbl.remove("model_provider");
                }
            }
            // Make the managed model the default for new sessions.
            set_or_remove_grok_key(doc, "models", "default", Some(id))?;
            apply_grok_extra_models(doc, id, settings)?;
        }
        None => {
            remove_grok_extra_models(doc);
            if let Some(prev) = prev_id.as_deref() {
                remove_grok_model_block(doc, prev);
                // Clear the default only when it still points at the removed block.
                let default_still_points_here = doc
                    .get("models")
                    .and_then(|m| m.as_table_like())
                    .and_then(|m| m.get("default"))
                    .and_then(|d| d.as_str())
                    == Some(prev);
                if default_still_points_here {
                    set_or_remove_grok_key(doc, "models", "default", None)?;
                }
            }
        }
    }
    Ok(())
}

/// The provider Heph Work's extra Grok models point at: `[model_providers.heph-work]`,
/// holding the managed model's endpoint, key and backend. A `[model.<id>]`
/// naming it is one Heph Work added, and the only kind Heph Work removes again.
const GROK_HEPH_WORK_PROVIDER: &str = "heph-work";

/// The `[model.<id>]` tables Heph Work added for the endpoint's other models.
fn grok_heph_work_extra_ids(doc: &toml_edit::Document) -> Vec<String> {
    doc.get("model")
        .and_then(|m| m.as_table_like())
        .map(|models| {
            models
                .iter()
                .filter(|(_, entry)| {
                    entry
                        .as_table_like()
                        .and_then(|t| t.get("model_provider"))
                        .and_then(|v| v.as_str())
                        == Some(GROK_HEPH_WORK_PROVIDER)
                })
                .map(|(key, _)| key.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Make Heph Work's extra models those `settings` asks for (beside the managed
/// model `main_id`), on a `[model_providers.heph-work]` that follows the managed
/// endpoint. A `[model.<id>]` of the user's own is never taken over.
fn apply_grok_extra_models(
    doc: &mut toml_edit::Document,
    main_id: &str,
    settings: &GrokStructuredConfig,
) -> Result<(), AcpError> {
    let owned = grok_heph_work_extra_ids(doc);
    let mut wanted: Vec<String> = Vec::new();
    let source: Vec<&str> = match settings.custom_extra_models.as_deref() {
        Some(ids) => ids.iter().map(|id| id.trim()).collect(),
        None => owned.iter().map(String::as_str).collect(),
    };
    for id in source {
        if !id.is_empty() && id != main_id && !wanted.iter().any(|w| w == id) {
            wanted.push(id.to_string());
        }
    }
    for id in owned.iter().filter(|id| id.as_str() != main_id) {
        if !wanted.contains(id) {
            remove_grok_model_block(doc, id);
        }
    }
    // A name the user's own table already holds stays theirs.
    wanted.retain(|id| owned.contains(id) || !grok_model_block_exists(doc, id));
    if wanted.is_empty() {
        remove_grok_heph_work_provider(doc);
        return Ok(());
    }
    {
        let provider = grok_heph_work_provider_table_mut(doc)?;
        grok_tbl_set_str(provider, "base_url", trimmed_opt(settings.custom_base_url.as_deref()));
        grok_tbl_set_str(provider, "api_key", trimmed_opt(settings.custom_api_key.as_deref()));
        grok_tbl_set_str(
            provider,
            "api_backend",
            trimmed_opt(settings.custom_api_backend.as_deref()),
        );
    }
    for id in &wanted {
        let tbl = grok_model_table_mut(doc, id)?;
        grok_tbl_set_str(tbl, "model", Some(id));
        grok_tbl_set_str(tbl, "model_provider", Some(GROK_HEPH_WORK_PROVIDER));
    }
    Ok(())
}

/// Remove every extra model Heph Work added, and its provider.
fn remove_grok_extra_models(doc: &mut toml_edit::Document) {
    for id in grok_heph_work_extra_ids(doc) {
        remove_grok_model_block(doc, &id);
    }
    remove_grok_heph_work_provider(doc);
}

/// Mutable handle to `[model_providers.heph-work]`, creating it (under an implicit
/// `[model_providers]`) as needed.
fn grok_heph_work_provider_table_mut(
    doc: &mut toml_edit::Document,
) -> Result<&mut dyn toml_edit::TableLike, AcpError> {
    let providers = &mut doc["model_providers"];
    if providers.is_none() {
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        *providers = toml_edit::Item::Table(parent);
    }
    let parent = providers.as_table_like_mut().ok_or_else(|| {
        AcpError::protocol("cannot write [model_providers.heph-work]: [model_providers] is not a table")
    })?;
    if parent.get(GROK_HEPH_WORK_PROVIDER).is_none() {
        parent.insert(GROK_HEPH_WORK_PROVIDER, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(GROK_HEPH_WORK_PROVIDER)
        .and_then(|entry| entry.as_table_like_mut())
        .ok_or_else(|| {
            AcpError::protocol("cannot write [model_providers.heph-work]: it exists but is not a table")
        })
}

/// What Heph Work writes in `[model_providers.heph-work]`, and takes back once no
/// extra model rides it.
const GROK_HEPH_WORK_PROVIDER_KEYS: [&str; 3] = ["base_url", "api_key", "api_backend"];

/// Take Heph Work's endpoint and key back out of its provider, and drop the
/// table once nothing else is in it. A key the user added
/// (`max_request_bytes`, `extra_headers`, …) stays for the next time Heph Work's
/// extras ride the provider: Grok accepts a provider no model names, and none
/// does once Heph Work's extras are gone.
fn remove_grok_heph_work_provider(doc: &mut toml_edit::Document) {
    let Some(parent) = doc
        .get_mut("model_providers")
        .and_then(|m| m.as_table_like_mut())
    else {
        return;
    };
    let Some(table) = parent
        .get_mut(GROK_HEPH_WORK_PROVIDER)
        .and_then(|entry| entry.as_table_like_mut())
    else {
        return;
    };
    for key in GROK_HEPH_WORK_PROVIDER_KEYS {
        table.remove(key);
    }
    if table.iter().next().is_some() {
        return;
    }
    parent.remove(GROK_HEPH_WORK_PROVIDER);
    if parent.iter().next().is_none() {
        doc.remove("model_providers");
    }
}

/// `[model.<id>].<key>` as a plain value item (an array of tables becomes an
/// inline array), so it can move into another block whatever its layout.
fn grok_model_block_value(
    doc: &toml_edit::Document,
    id: &str,
    key: &str,
) -> Option<toml_edit::Item> {
    let item = doc
        .get("model")?
        .as_table_like()?
        .get(id)?
        .as_table_like()?
        .get(key)?
        .clone();
    item.into_value().ok().map(toml_edit::Item::Value)
}

/// True when `[model.<id>]` exists as a table (standard or inline).
fn grok_model_block_exists(doc: &toml_edit::Document, id: &str) -> bool {
    doc.get("model")
        .and_then(|m| m.as_table_like())
        .and_then(|m| m.get(id))
        .map(|entry| entry.as_table_like().is_some())
        .unwrap_or(false)
}

/// Mutable handle to `[model.<id>]`, creating the implicit `[model]` parent and
/// the `<id>` sub-table as needed. Errors (rather than clobbering) if either
/// exists but is not a table.
fn grok_model_table_mut<'a>(
    doc: &'a mut toml_edit::Document,
    id: &str,
) -> Result<&'a mut dyn toml_edit::TableLike, AcpError> {
    let model = &mut doc["model"];
    if model.is_none() {
        // Implicit so a `[model]` header is never emitted for the sub-tables.
        let mut parent = toml_edit::Table::new();
        parent.set_implicit(true);
        *model = toml_edit::Item::Table(parent);
    }
    let parent = model.as_table_like_mut().ok_or_else(|| {
        AcpError::protocol("cannot write [model.<id>]: [model] exists but is not a table")
    })?;
    if parent.get(id).is_none() {
        parent.insert(id, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(id)
        .and_then(|entry| entry.as_table_like_mut())
        .ok_or_else(|| {
            AcpError::protocol(format!(
                "cannot write [model.{id}]: it exists but is not a table"
            ))
        })
}

/// Remove `[model.<id>]`; drop the now-empty `[model]` parent so no stray header
/// lingers.
fn remove_grok_model_block(doc: &mut toml_edit::Document, id: &str) {
    let Some(parent) = doc.get_mut("model").and_then(|m| m.as_table_like_mut()) else {
        return;
    };
    parent.remove(id);
    if parent.iter().next().is_none() {
        doc.remove("model");
    }
}

/// Set (`Some`) / remove (`None`) a scalar string key in a table.
fn grok_tbl_set_str(tbl: &mut dyn toml_edit::TableLike, key: &str, value: Option<&str>) {
    match value {
        Some(v) => {
            tbl.insert(key, toml_edit::value(v));
        }
        None => {
            tbl.remove(key);
        }
    }
}

/// Set (`Some`) / remove (`None`) an integer key in a table.
fn grok_tbl_set_int(tbl: &mut dyn toml_edit::TableLike, key: &str, value: Option<i64>) {
    match value {
        Some(v) => {
            tbl.insert(key, toml_edit::value(v));
        }
        None => {
            tbl.remove(key);
        }
    }
}

/// Write the custom model's `reasoning_efforts` from the panel's level list.
/// Without it a model Grok's catalog doesn't describe advertises no effort
/// support over ACP, so the composer offers no effort selector for it.
///
///  - `None` leaves the key as it is (see `GrokStructuredConfig`; a rename
///    carries it over in [`apply_grok_custom_model`]);
///  - an empty list removes it, handing the levels back to Grok's catalog (see
///    [`GROK_REASONING_EFFORTS_KEY`]);
///  - a list that already matches the file level for level is left exactly as
///    written, so a save that never touched the levels cannot reformat a
///    hand-written `reasoning_efforts`;
///  - otherwise the key becomes one inline array in which each level still
///    listed keeps its existing entry verbatim (a table with its own `id` /
///    `label` / `description` / `default` stays that table), and each new level
///    is a bare string, which Grok gives its own id and label.
///
/// No per-entry `default` is written: `[models].default_reasoning_effort`, which
/// the panel already sets, outranks it for the default model, and this managed
/// model always is the default. Left unset, Grok starts on the first level.
fn grok_tbl_set_reasoning_efforts(tbl: &mut dyn toml_edit::TableLike, levels: Option<&[String]>) {
    let Some(levels) = levels else {
        return;
    };
    let wanted: Vec<String> = levels
        .iter()
        .filter_map(|level| grok_effort_level(level))
        .collect();
    if wanted.is_empty() {
        tbl.remove(GROK_REASONING_EFFORTS_KEY);
        return;
    }
    // The current entries, each paired with the level it declares (`None` when
    // unreadable — such an entry is never kept by a rewrite).
    let mut existing: Vec<(Option<String>, Option<toml_edit::Value>)> =
        match tbl.get(GROK_REASONING_EFFORTS_KEY) {
            Some(toml_edit::Item::Value(toml_edit::Value::Array(entries))) => entries
                .iter()
                .map(|entry| (grok_edit_effort_level(entry), Some(entry.clone())))
                .collect(),
            Some(toml_edit::Item::ArrayOfTables(entries)) => entries
                .iter()
                .map(|entry| {
                    let entry = toml_edit::Value::InlineTable(entry.clone().into_inline_table());
                    (grok_edit_effort_level(&entry), Some(entry))
                })
                .collect(),
            _ => Vec::new(),
        };
    if existing
        .iter()
        .filter_map(|(level, _)| level.as_deref())
        .eq(wanted.iter().map(String::as_str))
    {
        return;
    }
    let mut entries = toml_edit::Array::new();
    for level in &wanted {
        let kept = existing
            .iter_mut()
            .find(|(existing_level, entry)| {
                entry.is_some() && existing_level.as_deref() == Some(level.as_str())
            })
            .and_then(|(_, entry)| entry.take());
        match kept {
            Some(entry) => entries.push(entry),
            None => entries.push(level.as_str()),
        }
    }
    tbl.insert(GROK_REASONING_EFFORTS_KEY, toml_edit::value(entries));
}

/// The level one `reasoning_efforts` entry declares, read the way Grok does: a
/// bare string is its own level, a table declares its `value`.
fn grok_edit_effort_level(entry: &toml_edit::Value) -> Option<String> {
    if let Some(level) = entry.as_str() {
        return grok_effort_level(level);
    }
    grok_effort_level(entry.as_inline_table()?.get("value")?.as_str()?)
}

/// `Some(trimmed)` only when non-empty after trimming, else `None` (so an empty
/// field omits its key rather than writing `""`).
fn trimmed_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Set (`Some`) or remove (`None`) a scalar `[section].key` in a `toml_edit`
/// document. Uses the table-LIKE accessor so a standard `[section]` table AND an
/// inline `section = { … }` table are both edited in place (preserving their
/// other keys) rather than clobbered. A missing section is auto-created as a
/// table; a section that exists but is a scalar/array (incompatible) is an error
/// rather than a silent overwrite that would drop the user's value. The section
/// table itself is never removed — an empty `[ui]`/`[models]` is harmless.
fn set_or_remove_grok_key(
    doc: &mut toml_edit::Document,
    section: &str,
    key: &str,
    value: Option<&str>,
) -> Result<(), AcpError> {
    match value {
        Some(v) => {
            let item = &mut doc[section];
            if item.is_none() {
                *item = toml_edit::Item::Table(toml_edit::Table::new());
            } else if item.as_table_like_mut().is_none() {
                return Err(AcpError::protocol(format!(
                    "cannot set [{section}].{key}: [{section}] exists but is not a table"
                )));
            }
            if let Some(table) = item.as_table_like_mut() {
                table.insert(key, toml_edit::value(v));
            }
        }
        None => {
            if let Some(table) = doc.get_mut(section).and_then(|item| item.as_table_like_mut())
            {
                table.remove(key);
            }
        }
    }
    Ok(())
}

/// Integer twin of [`set_or_remove_grok_key`], for numeric `[section].key`s such
/// as `[session].auto_compact_threshold_percent`. Same table-like handling: a
/// missing section is auto-created; an incompatible non-table section errors
/// rather than being clobbered.
fn set_or_remove_grok_number(
    doc: &mut toml_edit::Document,
    section: &str,
    key: &str,
    value: Option<i64>,
) -> Result<(), AcpError> {
    match value {
        Some(v) => {
            let item = &mut doc[section];
            if item.is_none() {
                *item = toml_edit::Item::Table(toml_edit::Table::new());
            } else if item.as_table_like_mut().is_none() {
                return Err(AcpError::protocol(format!(
                    "cannot set [{section}].{key}: [{section}] exists but is not a table"
                )));
            }
            if let Some(table) = item.as_table_like_mut() {
                table.insert(key, toml_edit::value(v));
            }
        }
        None => {
            if let Some(table) = doc.get_mut(section).and_then(|item| item.as_table_like_mut())
            {
                table.remove(key);
            }
        }
    }
    Ok(())
}


// ---------------------------------------------------------------------------
// Kimi Code config helpers
//
// IMPORTANT — how `kimi acp` actually authenticates (reverse-engineered &
// empirically verified against @moonshot-ai/kimi-code 0.19.1; still the exact
// behaviour on 0.39.0, where the managed block + seeded token below were driven
// through a real `session/new` + `session/prompt` again):
//
// `kimi acp` gates EVERY `session/new` on an OAuth-style token: it calls
// `harnessIsAuthed`, which is true iff `~/.kimi-code/credentials/kimi-code.json`
// holds a token whose `access_token` is non-empty. It NEVER validates that token
// for the gate (no network, no signature check). API keys — whether injected via
// the `KIMI_MODEL_*` env family OR written into `config.toml` `[providers].api_key`
// — do NOT create this token, so on their own they yield `Authentication
// required`. The only advertised ACP auth method is a terminal device-code login
// (`kimi acp --login`), which requires a Kimi *subscription* account.
//
// To support plain API-key users, Heph Work therefore manages BOTH halves:
//   1. `config.toml` — a heph-work-managed `[providers."heph-work"]` + `[models."heph-work-managed"]`
//      + `default_model` block that ROUTES INFERENCE to the user's API key
//      (any of the six native interface types: kimi / openai / openai_responses /
//      anthropic / google-genai / vertexai).
//   2. `credentials/kimi-code.json` — a synthetic gate token Heph Work seeds so the
//      ACP session opens. It is purely local: because `default_model` points at
//      the API-key provider, the managed/OAuth endpoint is never called and this
//      token is never transmitted. It carries a `_heph_work_synthetic` marker so we
//      only ever remove OUR token, never a real login the user performed.
//
// The heph-work-managed block is keyed by the fixed names `heph-work` / `heph-work-managed`
// so it is recognizable and removable without disturbing any provider/model the
// user added by hand. The raw config.toml editor is the comment/format escape
// hatch. A stale `KIMI_MODEL_*` env override would silently win over config.toml,
// so every save also clears it.
// ---------------------------------------------------------------------------

const KIMI_MANAGED_PROVIDER: &str = "heph-work";
const KIMI_MANAGED_MODEL_ALIAS: &str = "heph-work-managed";
const KIMI_MODEL_API_KEY_ENV: &str = "KIMI_MODEL_API_KEY";
const KIMI_MODEL_BASE_URL_ENV: &str = "KIMI_MODEL_BASE_URL";
const KIMI_MODEL_NAME_ENV: &str = "KIMI_MODEL_NAME";
/// Sentinel `access_token` value (and `_heph_work_synthetic` marker) identifying the
/// gate token Heph Work seeds, so we never clobber a real OAuth login.
const KIMI_SYNTHETIC_TOKEN_ACCESS: &str = "heph-work-local-gate";
/// Fallback context window for the managed model. Kimi's config schema **requires**
/// `[models.<alias>].max_context_size` to be a positive integer — omitting it makes
/// kimi discard the whole model block ("Ignored invalid config … models.heph-work-managed"),
/// which leaves `default_model` dangling and every prompt ends with no reply. So we
/// always write one, defaulting to the kimi-k2 256K window when the user leaves it blank.
///
/// This deliberately does NOT track `parsers::infer_context_window_max_tokens`, which
/// puts `kimi-k3` on a 1M lane. The two answer different questions: that one reads a
/// past session's model id to draw a gauge, while this one is the budget Heph Work DECLARES
/// for a bring-your-own provider whose model is unknown — the managed block routes to
/// any of the six interface types, so the model behind it may be GPT or Claude, not a
/// Kimi model at all. Kimi spends the declared number rather than checking it: a live
/// run with this default reports `usage_update {size: 262144}`, so it is the
/// compaction budget, not a fact about the model. Up to 2.1.1 Kimi also turned it
/// into the request's output cap (`llm.request.maxTokens = 262144`), which an
/// OpenAI-compatible server rejects when it is above the model's own output limit.
/// From 2.2.0 it no longer sets the cap: an `openai` / `openai_responses` block
/// sends none, and a `kimi` block caps output at this window minus the context in
/// use. Users on a bigger window raise it in the config panel.
const KIMI_DEFAULT_MAX_CONTEXT_SIZE: i64 = 262_144;
/// The six native provider `type` values Kimi accepts in `[providers.<name>]`.
const KIMI_INTERFACE_TYPES: &[&str] = &[
    "kimi",
    "openai",
    "openai_responses",
    "anthropic",
    "google-genai",
    "vertexai",
];

fn kimi_code_config_toml_path() -> PathBuf {
    crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("config.toml")
}

/// The synthetic-gate-token file `kimi acp` checks to decide a session is
/// authenticated (`<KIMI_CODE_HOME>/credentials/kimi-code.json`).
fn kimi_code_credentials_token_path() -> PathBuf {
    crate::parsers::kimi_code::resolve_kimi_code_home_dir()
        .join("credentials")
        .join("kimi-code.json")
}

/// The `[providers.<name>].env` variable Kimi reads each interface type's API key
/// from when the user picks "env sub-table" auth. `None` for vertexai, whose
/// credentials come from GCP Application Default Credentials (no inline key).
fn kimi_provider_key_env_var(interface_type: &str) -> Option<&'static str> {
    match interface_type {
        "kimi" => Some("KIMI_API_KEY"),
        "openai" | "openai_responses" => Some("OPENAI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "google-genai" => Some("GOOGLE_API_KEY"),
        _ => None,
    }
}

/// The resolved heph-work-managed provider/model block to write into config.toml.
struct KimiManagedSpec {
    interface_type: String,
    base_url: Option<String>,
    /// Direct `api_key` field (when the user picks "direct key" auth).
    api_key: Option<String>,
    /// `[providers.heph-work.env]` sub-table entries — the env-sub-table API key, or
    /// Vertex's `GOOGLE_CLOUD_PROJECT` / `GOOGLE_CLOUD_LOCATION`.
    env: BTreeMap<String, String>,
    model: String,
    max_context_size: Option<i64>,
    /// `[models.<alias>].capabilities`. Empty ⇒ omit the key entirely, which is
    /// what "reasoning off" means — see `KIMI_BASE_CAPABILITIES`.
    capabilities: Vec<String>,
    /// `[models.<alias>].support_efforts` — the reasoning levels the composer's
    /// Thinking picker offers. Empty ⇒ omit (kimi degrades to an Off/On toggle).
    support_efforts: Vec<String>,
    /// `[models.<alias>].default_effort`. Only written when it is one of
    /// `support_efforts`; kimi otherwise falls back to the middle entry anyway.
    default_effort: Option<String>,
}

/// Input modalities always declared alongside a thinking capability.
///
/// kimi reads capabilities permissively — `if (capabilities === undefined) return true`
/// — so an ABSENT key allows everything, but a PRESENT array allows only what it
/// lists. Declaring `thinking` therefore has to re-declare the modalities that
/// were implicitly allowed before, or enabling reasoning would silently revoke
/// image/video input. `tool_use` mirrors kimi's own `capabilitiesForModel`,
/// which defaults it on (`model.supportsToolUse ?? true`). Users who need a
/// narrower set can hand-edit config.toml.
const KIMI_BASE_CAPABILITIES: &[&str] = &["image_in", "video_in", "tool_use"];
/// Capability that makes kimi advertise the Thinking picker over ACP at all
/// (`supportsThinking` = capabilities ∋ thinking | always_thinking).
const KIMI_CAPABILITY_THINKING: &str = "thinking";
/// Same, but kimi drops the `Off` row: the model cannot stop reasoning.
const KIMI_CAPABILITY_ALWAYS_THINKING: &str = "always_thinking";

/// Upsert (`Some`) or remove (`None`) the heph-work-managed `[providers.heph-work]` +
/// `[models.heph-work-managed]` block in a parsed config.toml document, preserving
/// every other section the user authored. Removal also resets `default_model`
/// only when it points at our managed alias.
fn apply_kimi_managed_block(
    toml_value: &mut toml::Value,
    spec: Option<&KimiManagedSpec>,
) -> Result<(), AcpError> {
    let table = toml_value
        .as_table_mut()
        .ok_or_else(|| AcpError::protocol("kimi config root must be a TOML table"))?;
    match spec {
        Some(spec) => {
            let providers = table
                .entry("providers".to_string())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !providers.is_table() {
                *providers = toml::Value::Table(toml::map::Map::new());
            }
            let providers = providers.as_table_mut().expect("providers set to table");
            let mut provider_table = toml::map::Map::new();
            provider_table.insert(
                "type".to_string(),
                toml::Value::String(spec.interface_type.clone()),
            );
            if let Some(url) = spec.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                provider_table.insert("base_url".to_string(), toml::Value::String(url.to_string()));
            }
            if let Some(key) = spec.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                provider_table.insert("api_key".to_string(), toml::Value::String(key.to_string()));
            }
            if !spec.env.is_empty() {
                let mut env_table = toml::map::Map::new();
                for (k, v) in &spec.env {
                    let trimmed = v.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env_table.insert(k.clone(), toml::Value::String(trimmed.to_string()));
                }
                if !env_table.is_empty() {
                    provider_table.insert("env".to_string(), toml::Value::Table(env_table));
                }
            }
            providers.insert(
                KIMI_MANAGED_PROVIDER.to_string(),
                toml::Value::Table(provider_table),
            );

            let models = table
                .entry("models".to_string())
                .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
            if !models.is_table() {
                *models = toml::Value::Table(toml::map::Map::new());
            }
            let models = models.as_table_mut().expect("models set to table");
            let mut model_table = toml::map::Map::new();
            model_table.insert(
                "provider".to_string(),
                toml::Value::String(KIMI_MANAGED_PROVIDER.to_string()),
            );
            model_table.insert("model".to_string(), toml::Value::String(spec.model.clone()));
            // Always emit a positive `max_context_size`: kimi's schema requires it and
            // silently drops the entire model block otherwise (→ empty turns). Fall back
            // to the default window when the user did not specify one.
            let ctx = spec
                .max_context_size
                .filter(|c| *c > 0)
                .unwrap_or(KIMI_DEFAULT_MAX_CONTEXT_SIZE);
            model_table.insert("max_context_size".to_string(), toml::Value::Integer(ctx));
            // Reasoning metadata. Each key is omitted when empty so the block
            // stays byte-identical to the pre-reasoning shape when the feature
            // is off — kimi treats an absent `capabilities` as "allow all" and
            // an absent `support_efforts` as "no effort levels".
            if !spec.capabilities.is_empty() {
                model_table.insert(
                    "capabilities".to_string(),
                    toml::Value::Array(
                        spec.capabilities
                            .iter()
                            .map(|c| toml::Value::String(c.clone()))
                            .collect(),
                    ),
                );
            }
            if !spec.support_efforts.is_empty() {
                model_table.insert(
                    "support_efforts".to_string(),
                    toml::Value::Array(
                        spec.support_efforts
                            .iter()
                            .map(|e| toml::Value::String(e.clone()))
                            .collect(),
                    ),
                );
            }
            if let Some(effort) = &spec.default_effort {
                model_table.insert(
                    "default_effort".to_string(),
                    toml::Value::String(effort.clone()),
                );
            }
            models.insert(
                KIMI_MANAGED_MODEL_ALIAS.to_string(),
                toml::Value::Table(model_table),
            );

            table.insert(
                "default_model".to_string(),
                toml::Value::String(KIMI_MANAGED_MODEL_ALIAS.to_string()),
            );
        }
        None => {
            let providers_empty = if let Some(providers) =
                table.get_mut("providers").and_then(toml::Value::as_table_mut)
            {
                providers.remove(KIMI_MANAGED_PROVIDER);
                providers.is_empty()
            } else {
                false
            };
            if providers_empty {
                table.remove("providers");
            }
            let models_empty = if let Some(models) =
                table.get_mut("models").and_then(toml::Value::as_table_mut)
            {
                models.remove(KIMI_MANAGED_MODEL_ALIAS);
                models.is_empty()
            } else {
                false
            };
            if models_empty {
                table.remove("models");
            }
            if table.get("default_model").and_then(toml::Value::as_str) == Some(KIMI_MANAGED_MODEL_ALIAS)
            {
                table.remove("default_model");
            }
        }
    }
    Ok(())
}

/// Read-modify-write `config.toml`, upserting (`Some`) or clearing (`None`) the
/// heph-work-managed block. A clear on a non-existent file is a no-op (never creates
/// an empty file). Reuses the existing `toml` crate: data in other sections is
/// preserved; comments/formatting are not (the raw editor covers that).
fn mutate_kimi_config_toml(spec: Option<&KimiManagedSpec>) -> Result<(), AcpError> {
    let path = kimi_code_config_toml_path();
    if spec.is_none() && !path.exists() {
        return Ok(());
    }
    let mut toml_value = if path.exists() {
        match fs::read_to_string(&path)
            .ok()
            .and_then(|raw| raw.parse::<toml::Value>().ok())
        {
            Some(existing) if existing.is_table() => existing,
            _ => toml::Value::Table(toml::map::Map::new()),
        }
    } else {
        toml::Value::Table(toml::map::Map::new())
    };
    apply_kimi_managed_block(&mut toml_value, spec)?;
    let serialized = toml::to_string_pretty(&toml_value)
        .map_err(|e| AcpError::protocol(format!("serialize kimi config.toml failed: {e}")))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create kimi config directory failed: {e}")))?;
    }
    fs::write(&path, format!("{serialized}\n"))
        .map_err(|e| AcpError::protocol(format!("write kimi config.toml failed: {e}")))?;
    Ok(())
}

/// Read and parse a token file, if present and valid JSON.
fn read_kimi_token_at(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn read_kimi_token() -> Option<serde_json::Value> {
    read_kimi_token_at(&kimi_code_credentials_token_path())
}

/// Whether a token document is Heph Work's synthetic gate token (vs a real OAuth
/// login the user performed via `kimi login`). Matches either the sentinel
/// `access_token` or the explicit `_heph_work_synthetic` marker.
fn kimi_token_is_synthetic(token: &serde_json::Value) -> bool {
    token
        .get("_heph_work_synthetic")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        || token.get("access_token").and_then(serde_json::Value::as_str)
            == Some(KIMI_SYNTHETIC_TOKEN_ACCESS)
}

/// Whether a token document carries a non-empty `access_token` — i.e. would pass
/// `kimi acp`'s session gate.
fn kimi_token_has_access(token: &serde_json::Value) -> bool {
    token
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Whether any usable credential (real or synthetic) is present.
fn kimi_credential_present() -> bool {
    read_kimi_token().map(|t| kimi_token_has_access(&t)).unwrap_or(false)
}

/// Whether the present credential is Heph Work's synthetic gate token.
fn kimi_credential_is_synthetic() -> bool {
    read_kimi_token()
        .map(|t| kimi_token_is_synthetic(&t))
        .unwrap_or(false)
}

/// Seed Heph Work's synthetic gate token at `path` so `kimi acp` treats the session
/// as authenticated. No-op (preserves) when a REAL OAuth login token is already
/// present — that already satisfies the gate and must never be clobbered.
fn seed_kimi_synthetic_credential_at(path: &Path) -> Result<(), AcpError> {
    if let Some(existing) = read_kimi_token_at(path) {
        if kimi_token_has_access(&existing) && !kimi_token_is_synthetic(&existing) {
            return Ok(());
        }
    }
    let token = serde_json::json!({
        "access_token": KIMI_SYNTHETIC_TOKEN_ACCESS,
        "refresh_token": "",
        "expires_at": 9_999_999_999i64,
        "expires_in": 9_999_999i64,
        "scope": "",
        "token_type": "Bearer",
        "_heph_work_synthetic": true,
    });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            AcpError::protocol(format!("create kimi credentials directory failed: {e}"))
        })?;
    }
    let body = serde_json::to_string_pretty(&token)
        .map_err(|e| AcpError::protocol(format!("serialize kimi credential failed: {e}")))?;
    fs::write(path, format!("{body}\n"))
        .map_err(|e| AcpError::protocol(format!("write kimi credential failed: {e}")))?;
    Ok(())
}

fn seed_kimi_synthetic_credential() -> Result<(), AcpError> {
    seed_kimi_synthetic_credential_at(&kimi_code_credentials_token_path())
}

/// Remove the gate token at `path` ONLY when it is Heph Work's synthetic one —
/// leaving any real OAuth login the user performed untouched.
fn remove_kimi_synthetic_credential_if_ours_at(path: &Path) -> Result<(), AcpError> {
    match read_kimi_token_at(path) {
        Some(token) if kimi_token_is_synthetic(&token) => fs::remove_file(path)
            .map_err(|e| AcpError::protocol(format!("remove kimi credential failed: {e}"))),
        _ => Ok(()),
    }
}

fn remove_kimi_synthetic_credential_if_ours() -> Result<(), AcpError> {
    remove_kimi_synthetic_credential_if_ours_at(&kimi_code_credentials_token_path())
}

/// Project the heph-work-managed config.toml block into a flat JSON object for the
/// settings panel, plus the raw file text for the advanced editor. Uses keys
/// (`baseUrl` / `key` / `modelId`, never `apiBaseUrl` / `apiKey` / `model` /
/// `env`) that do NOT match `AgentRuntimeConfig`, so `build_runtime_env_from_setting`
/// never mirrors these file values back into the `KIMI_MODEL_*` runtime env.
fn project_kimi_managed_config(value: &toml::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut merged = serde_json::Map::new();

    if let Some(provider) = value
        .get("providers")
        .and_then(|t| t.get(KIMI_MANAGED_PROVIDER))
        .and_then(toml::Value::as_table)
    {
        let interface_type = provider
            .get("type")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        if let Some(itype) = &interface_type {
            merged.insert(
                "interfaceType".to_string(),
                serde_json::Value::String(itype.clone()),
            );
        }
        if let Some(url) = provider
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "baseUrl".to_string(),
                serde_json::Value::String(url.to_string()),
            );
        }
        if let Some(key) = provider
            .get("api_key")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert("key".to_string(), serde_json::Value::String(key.to_string()));
            merged.insert(
                "authType".to_string(),
                serde_json::Value::String("api_key".to_string()),
            );
        }
        if let Some(env) = provider.get("env").and_then(toml::Value::as_table) {
            if let Some(project) = env.get("GOOGLE_CLOUD_PROJECT").and_then(toml::Value::as_str) {
                merged.insert(
                    "vertexProject".to_string(),
                    serde_json::Value::String(project.to_string()),
                );
            }
            if let Some(location) = env.get("GOOGLE_CLOUD_LOCATION").and_then(toml::Value::as_str) {
                merged.insert(
                    "vertexLocation".to_string(),
                    serde_json::Value::String(location.to_string()),
                );
            }
            if let Some(var) = interface_type.as_deref().and_then(kimi_provider_key_env_var) {
                if let Some(key) = env
                    .get(var)
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    merged.insert("key".to_string(), serde_json::Value::String(key.to_string()));
                    merged.insert(
                        "authType".to_string(),
                        serde_json::Value::String("env".to_string()),
                    );
                }
            }
        }
    }
    if let Some(model) = value
        .get("models")
        .and_then(|t| t.get(KIMI_MANAGED_MODEL_ALIAS))
        .and_then(toml::Value::as_table)
    {
        if let Some(model_id) = model
            .get("model")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "modelId".to_string(),
                serde_json::Value::String(model_id.to_string()),
            );
        }
        if let Some(ctx) = model.get("max_context_size").and_then(toml::Value::as_integer) {
            merged.insert(
                "maxContextSize".to_string(),
                serde_json::Value::Number(ctx.into()),
            );
        }
        // Reasoning metadata. `capabilities` round-trips so the panel can tell
        // whether reasoning is on (and whether it is the always-on flavour)
        // without re-deriving it from the effort list.
        let string_array = |key: &str| -> Option<Vec<serde_json::Value>> {
            Some(
                model
                    .get(key)?
                    .as_array()?
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| serde_json::Value::String(s.to_string()))
                    .collect(),
            )
        };
        if let Some(caps) = string_array("capabilities") {
            merged.insert("capabilities".to_string(), serde_json::Value::Array(caps));
        }
        if let Some(efforts) = string_array("support_efforts") {
            merged.insert(
                "supportEfforts".to_string(),
                serde_json::Value::Array(efforts),
            );
        }
        if let Some(effort) = model
            .get("default_effort")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            merged.insert(
                "defaultEffort".to_string(),
                serde_json::Value::String(effort.to_string()),
            );
        }
    }

    let has_managed = merged.contains_key("interfaceType");
    merged.insert("hasManagedBlock".to_string(), serde_json::Value::Bool(has_managed));
    merged
}

fn load_kimi_code_config_json() -> Option<String> {
    let raw = fs::read_to_string(kimi_code_config_toml_path()).ok();
    let mut merged = match raw.as_deref().and_then(|text| text.parse::<toml::Value>().ok()) {
        Some(value) => project_kimi_managed_config(&value),
        None => {
            let mut m = serde_json::Map::new();
            m.insert("hasManagedBlock".to_string(), serde_json::Value::Bool(false));
            m
        }
    };
    // Surface the gate-credential state so the panel can show whether `kimi acp`
    // is currently authenticated and whether that came from Heph Work's synthetic
    // token or a real OAuth login.
    merged.insert(
        "credentialPresent".to_string(),
        serde_json::Value::Bool(kimi_credential_present()),
    );
    merged.insert(
        "credentialSynthetic".to_string(),
        serde_json::Value::Bool(kimi_credential_is_synthetic()),
    );
    if let Some(text) = raw {
        merged.insert("rawConfigToml".to_string(), serde_json::Value::String(text));
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(merged)).ok()
}

/// Structured Kimi Code config update from the settings UI. `mode` is one of:
/// `apikey` — write the heph-work-managed `config.toml` provider/model block AND seed
/// the synthetic gate token, so the API key actually authenticates `kimi acp`;
/// `login` — clear the managed block + remove our synthetic token so a real OAuth
/// login governs; `raw` — write a verbatim config.toml then seed the gate token.
/// Every mode also clears any stale `KIMI_MODEL_*` env override (it would
/// silently win over config.toml).
#[derive(Debug, Clone)]
pub(crate) struct KimiCodeConfigUpdate {
    pub mode: String,
    pub interface_type: Option<String>,
    pub auth_type: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub max_context_size: Option<i64>,
    pub vertex_project: Option<String>,
    pub vertex_location: Option<String>,
    pub raw_config_toml: Option<String>,
    /// Declare a thinking capability so `kimi acp` advertises its Thinking
    /// picker at all. `None`/`false` writes no `capabilities` key, leaving
    /// kimi's permissive default (and no picker) exactly as before.
    pub reasoning_enabled: Option<bool>,
    /// Use `always_thinking` instead of `thinking`, dropping the `Off` row.
    pub always_thinking: Option<bool>,
    /// The reasoning levels offered in the composer. Passed through to the
    /// provider verbatim — kimi does no client-side mapping for non-Kimi
    /// providers, so an unsupported level fails at request time, not here.
    pub support_efforts: Option<Vec<String>>,
    pub default_effort: Option<String>,
}

/// Validate + resolve a `native`-mode update into the managed block to write.
fn build_kimi_managed_spec(update: &KimiCodeConfigUpdate) -> Result<KimiManagedSpec, AcpError> {
    let interface_type = update.interface_type.as_deref().map(str::trim).unwrap_or("");
    if !KIMI_INTERFACE_TYPES.contains(&interface_type) {
        return Err(AcpError::protocol(format!(
            "unknown kimi interface type: '{interface_type}'"
        )));
    }
    let model = update
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AcpError::protocol("kimi native config requires a model id"))?
        .to_string();
    let base_url = update
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(url) = &base_url {
        if url.contains(['\n', '\r']) {
            return Err(AcpError::protocol("kimi base url must not contain newlines"));
        }
    }

    let mut env: BTreeMap<String, String> = BTreeMap::new();
    let mut api_key: Option<String> = None;

    if interface_type == "vertexai" {
        // Vertex AI: no API key (GCP Application Default Credentials). Persist the
        // project/location into the provider env sub-table.
        if let Some(project) = update
            .vertex_project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env.insert("GOOGLE_CLOUD_PROJECT".to_string(), project.to_string());
        }
        if let Some(location) = update
            .vertex_location
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            env.insert("GOOGLE_CLOUD_LOCATION".to_string(), location.to_string());
        }
    } else if let Some(key) = update
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if key.contains(['\n', '\r']) {
            return Err(AcpError::protocol("kimi api key must not contain newlines"));
        }
        // "env" auth writes the key into the provider env sub-table under the
        // interface's canonical key var; otherwise it goes in the inline `api_key`.
        if update.auth_type.as_deref() == Some("env") {
            match kimi_provider_key_env_var(interface_type) {
                Some(var) => {
                    env.insert(var.to_string(), key.to_string());
                }
                None => api_key = Some(key.to_string()),
            }
        } else {
            api_key = Some(key.to_string());
        }
    }

    // ---- Reasoning metadata ----
    // `kimi acp` suppresses its Thinking picker unless the model declares a
    // thinking capability, and sources the picker's rows from `support_efforts`
    // ("the single source of truth for efforts"). Both only apply when the user
    // turned reasoning on; otherwise every key is left out and the block keeps
    // its previous shape.
    let reasoning_enabled = update.reasoning_enabled.unwrap_or(false);
    let mut capabilities: Vec<String> = Vec::new();
    let mut support_efforts: Vec<String> = Vec::new();
    let mut default_effort: Option<String> = None;

    if reasoning_enabled {
        capabilities.push(
            if update.always_thinking.unwrap_or(false) {
                KIMI_CAPABILITY_ALWAYS_THINKING
            } else {
                KIMI_CAPABILITY_THINKING
            }
            .to_string(),
        );
        capabilities.extend(KIMI_BASE_CAPABILITIES.iter().map(|c| c.to_string()));

        for raw in update.support_efforts.iter().flatten() {
            let effort = raw.trim();
            if effort.is_empty() {
                continue;
            }
            if effort.contains(['\n', '\r']) {
                return Err(AcpError::protocol(
                    "kimi thinking effort must not contain newlines",
                ));
            }
            if !support_efforts.iter().any(|e| e == effort) {
                support_efforts.push(effort.to_string());
            }
        }

        // kimi clamps an out-of-range default back to the middle entry, so an
        // unlisted value is dropped rather than rejected — writing it would
        // only misrepresent what the composer will actually show.
        default_effort = update
            .default_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| support_efforts.iter().any(|e| e == s))
            .map(str::to_string);
    }

    Ok(KimiManagedSpec {
        interface_type: interface_type.to_string(),
        base_url,
        api_key,
        env,
        model,
        max_context_size: update.max_context_size.filter(|c| *c > 0),
        capabilities,
        support_efforts,
        default_effort,
    })
}

/// Clear any `KIMI_MODEL_*` env override from the DB `env_json`, preserving every
/// other env key and the agent's enabled/provider state. `kimi acp` reads that
/// env family BEFORE config.toml, so a stale entry would silently override the
/// heph-work-managed provider; every save clears it to keep config.toml authoritative.
/// Ensures the settings row exists first. No-op fast path when nothing to clear.
async fn clear_kimi_model_env(db: &AppDatabase) -> Result<(), AcpError> {
    let default = agent_setting_service::AgentDefaultInput {
        agent_type: AgentType::KimiCode,
        registry_id: registry::registry_id_for(AgentType::KimiCode).to_string(),
        default_sort_order: i32::MAX / 2,
    };
    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::KimiCode)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let enabled = setting.as_ref().map(|m| m.enabled).unwrap_or(true);
    let model_provider_id = setting.as_ref().and_then(|m| m.model_provider_id);
    let mut env: BTreeMap<String, String> = setting
        .and_then(|m| m.env_json)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let had = env.remove(KIMI_MODEL_BASE_URL_ENV).is_some()
        | env.remove(KIMI_MODEL_API_KEY_ENV).is_some()
        | env.remove(KIMI_MODEL_NAME_ENV).is_some();
    if !had {
        return Ok(());
    }
    let env_json = serde_json::to_string(&env)
        .map_err(|e| AcpError::protocol(format!("serialize kimi env failed: {e}")))?;
    agent_setting_service::update(
        &db.conn,
        AgentType::KimiCode,
        agent_setting_service::AgentSettingsUpdate {
            enabled,
            env_json: Some(env_json),
            model_provider_id,
        },
    )
    .await
    .map_err(|e| AcpError::protocol(e.to_string()))?;
    Ok(())
}

/// Apply a structured Kimi config update across both stores (DB `env_json` +
/// `~/.kimi-code/config.toml`), keeping exactly one authoritative. Validates the
/// whole request before any write, then writes config.toml first so an env-write
/// failure can never leave the file pointing at credentials that were rolled back.
pub(crate) async fn acp_update_kimi_code_config_core(
    update: KimiCodeConfigUpdate,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    enum FileAction {
        Managed(Option<KimiManagedSpec>),
        Raw(String),
    }
    // What to do with the synthetic gate token after the config write. `kimi acp`
    // won't open a session without it, so API-key/raw seed it; OAuth-login removes
    // only OUR token (never a real login).
    enum CredentialAction {
        Seed,
        RemoveIfOurs,
    }

    // ---- Plan + validate (no writes yet) ----
    let (file_action, credential_action) = match update.mode.trim() {
        "apikey" => (
            FileAction::Managed(Some(build_kimi_managed_spec(&update)?)),
            CredentialAction::Seed,
        ),
        "login" => (FileAction::Managed(None), CredentialAction::RemoveIfOurs),
        "raw" => {
            let raw = update.raw_config_toml.as_deref().unwrap_or("");
            toml::from_str::<toml::Table>(raw)
                .map_err(|e| AcpError::protocol(format!("invalid kimi config.toml: {e}")))?;
            (FileAction::Raw(raw.to_string()), CredentialAction::Seed)
        }
        other => {
            return Err(AcpError::protocol(format!("unknown kimi config mode: '{other}'")));
        }
    };

    // ---- Apply: config.toml, then the gate token, then clear the env override ----
    match file_action {
        FileAction::Managed(spec) => mutate_kimi_config_toml(spec.as_ref())?,
        FileAction::Raw(raw) => {
            let path = kimi_code_config_toml_path();
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    AcpError::protocol(format!("create kimi config directory failed: {e}"))
                })?;
            }
            fs::write(&path, raw)
                .map_err(|e| AcpError::protocol(format!("write kimi config.toml failed: {e}")))?;
        }
    }
    match credential_action {
        CredentialAction::Seed => seed_kimi_synthetic_credential()?,
        CredentialAction::RemoveIfOurs => remove_kimi_synthetic_credential_if_ours()?,
    }
    clear_kimi_model_env(db).await?;
    emit_acp_agents_updated(emitter, "config_updated", Some(AgentType::KimiCode));
    Ok(())
}

/// `acp_update_kimi_code_config_core` followed by a session staleness refresh.
/// Shared by the Tauri command and the web handler; returns the count of running
/// Kimi sessions left on stale (launch-time) config.
pub(crate) async fn acp_update_kimi_code_config_and_refresh(
    update: KimiCodeConfigUpdate,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_kimi_code_config_core(update, db, emitter).await?;
    Ok(refresh_config_staleness(
        manager,
        db,
        data_dir,
        &[AgentType::KimiCode],
        ConfigStaleKind::AgentConfig,
    )
    .await)
}

/// Keep the `/model` picker ids of a Claude agent with no model provider
/// bound ([`crate::acp::claude_model_picker`]); none clears them.
async fn store_claude_model_picker(
    models: &[String],
    conn: &sea_orm::DatabaseConnection,
) -> Result<(), AcpError> {
    use crate::acp::claude_model_picker as picker;
    use crate::db::service::app_metadata_service;
    let ids = picker::normalize(models.iter().map(String::as_str));
    if let Some(why) = picker::invalid(&ids) {
        return Err(AcpError::protocol(why));
    }
    match picker::encode(&ids) {
        Some(stored) => {
            app_metadata_service::upsert_value(conn, picker::METADATA_KEY, &stored).await
        }
        None => app_metadata_service::delete_value(conn, picker::METADATA_KEY).await,
    }
    .map_err(|e| AcpError::protocol(e.to_string()))
}

/// [`store_claude_model_picker`], then flag the running sessions the ids now
/// differ from. A bound provider keeps its own ids, in its model JSON.
pub(crate) async fn acp_update_claude_model_picker_core(
    models: Vec<String>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
) -> Result<usize, AcpError> {
    store_claude_model_picker(&models, &db.conn).await?;
    Ok(refresh_config_staleness(
        manager,
        db,
        data_dir,
        &[AgentType::ClaudeCode],
        ConfigStaleKind::AgentConfig,
    )
    .await)
}


/// The environment a real Antigravity launch would compose from the STORED row.
///
/// The read error is propagated. Treating a failed read as "no row" would not merely lose the method —
/// it would hand the caller an empty environment, which would point the
/// browser-free sign-in at the default `~/.gemini` rather than the relocated
/// `GEMINI_HOME` a session uses.
async fn antigravity_runtime_env(db: &AppDatabase) -> Result<BTreeMap<String, String>, AcpError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Antigravity)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let local_config_json = load_agent_local_config_json(AgentType::Antigravity);
    Ok(build_runtime_env_from_setting(
        AgentType::Antigravity,
        setting.as_ref(),
        local_config_json.as_deref(),
    ))
}

/// Start a browser-free Antigravity sign-in and hand back the link to open.
///
/// For headless deployments (Heph Work on a server with no desktop), where the
/// CLI cannot open a browser itself: drives `agy acp --login`, which prints a
/// consent link and waits for the pasted code. Personal Google accounts only.
/// See [`crate::acp::antigravity_login`].
pub(crate) async fn acp_antigravity_login_start_core(
    db: &AppDatabase,
    method_id: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginStart, AcpError> {
    let runtime_env = antigravity_runtime_env(db).await?;
    crate::acp::antigravity_login::start(&runtime_env, method_id.trim()).await
}

/// Deliver the pasted authorization code (or landing-page address) to the
/// waiting `agy acp --login`, completing the sign-in started by
/// [`acp_antigravity_login_start_core`].
pub(crate) async fn acp_antigravity_login_finish_core(
    handle: String,
    redirect: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginOutcome, AcpError> {
    crate::acp::antigravity_login::finish(handle.trim(), &redirect).await
}

/// Abandon a pending browser-free sign-in and stop its agent process.
pub(crate) async fn acp_antigravity_login_cancel_core(handle: String) -> Result<(), AcpError> {
    crate::acp::antigravity_login::cancel(handle.trim()).await
}

/// Sign Antigravity out through the CLI's own ACP `logout`.
///
/// `agy acp` owns the credential store (the system keyring, or its file
/// fallback), so Heph Work does not delete tokens itself. What it does need from
/// Heph Work is quiescing this agent first, and keeping it quiesced: a live
/// Antigravity process caches OAuth credentials in memory and writes them back
/// on a silent refresh, which would restore the account being signed out of.
/// The lockout is taken BEFORE the connections are enumerated and held across
/// the `logout`, so a session cannot be spawned into the window and inherit
/// the credential being erased.
pub(crate) async fn acp_antigravity_sign_out_core(
    db: &AppDatabase,
    connection_manager: &crate::acp::manager::ConnectionManager,
) -> Result<(), AcpError> {
    let runtime_env = antigravity_runtime_env(db).await?;

    // Before the enumeration, and held across the `logout`: a connection
    // spawned into that window would authenticate with the credential about to
    // be erased and then write it back at its next refresh.
    let _lockout = connection_manager.lock_out_new_connections().await;
    let disconnected = connection_manager
        .disconnect_by_agent_type(AgentType::Antigravity)
        .await;
    if disconnected > 0 {
        tracing::info!("[ACP][Antigravity] sign-out ended {disconnected} live connection(s)");
    }

    let signed_out = crate::acp::antigravity_login::sign_out(&runtime_env).await;
    drop(_lockout);
    signed_out
}

#[cfg(windows)]
const CHILD_HOME_KEY: &str = "USERPROFILE";
#[cfg(not(windows))]
const CHILD_HOME_KEY: &str = "HOME";

/// The account's home as the OS records it — Node's fallback without a home
/// variable: the passwd entry on unix.
#[cfg(unix)]
fn account_home_dir() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: `entry`, `buf` and `found` are live locals of the stated
        // sizes for the whole call, and `pw_dir` (which points into `buf`) is
        // copied out before `buf` is touched again.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())));
    }
}

/// The account's profile folder, which libuv falls back to on Windows.
#[cfg(not(unix))]
fn account_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// What `os.homedir()` answers in a Node child that inherits Heph Work's own
/// environment: `HOME` (`USERPROFILE` on Windows) when it is set, otherwise the
/// account's home. `dirs::home_dir()` gives the same answer on unix, but on
/// Windows it asks the OS for the profile folder and never reads `USERPROFILE`,
/// so a Heph Work started with `USERPROFILE` pointing elsewhere would name another
/// home than its Node children use.
fn inherited_node_home_dir() -> PathBuf {
    node_home_from(std::env::var_os(CHILD_HOME_KEY))
}

/// [`inherited_node_home_dir`] with Heph Work's home variable handed in. An empty
/// value counts as unset: it names no folder Heph Work could manage.
fn node_home_from(variable: Option<std::ffi::OsString>) -> PathBuf {
    variable
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(account_home_dir)
        .unwrap_or_else(home_dir_or_default)
}

fn agent_local_config_path(agent_type: AgentType) -> Option<PathBuf> {
    match agent_type {
        AgentType::ClaudeCode => Some(home_dir_or_default().join(".claude").join("settings.json")),
        // Antigravity CLI (`agy acp`) 的自身配置文件位于
        // `<GEMINI_HOME>/antigravity-cli/settings.json`（与 Gemini CLI 的
        // `~/.gemini/settings.json` 及旧版 `antigravity-acp/settings.json` 不同）。
        // 暴露路径供设置页展示与打开，Heph Work 本身不再向其写入 `auth.type`。
        AgentType::Antigravity => Some(
            crate::parsers::antigravity::resolve_antigravity_cli_dir().join("settings.json"),
        ),
        AgentType::OpenCode => Some(resolve_opencode_config_path()),
        // Kimi Code's native config is `~/.kimi-code/config.toml`. Exposing the
        // path lights up "open config file" + staleness tracking; the actual
        // load/persist are special-cased below (TOML, not the generic JSON path).
        AgentType::KimiCode => Some(kimi_code_config_toml_path()),
        _ => None,
    }
}



/// The user-global instructions file the agent itself loads at session start,
/// or `None` when it has no such file Heph Work can edit safely.
///
/// Each entry is the file the agent's shipped code reads (checked against the
/// pinned releases), resolved with the same environment overrides as the rest
/// of this panel. `None` on purpose:
/// - Hermes: its only global file is `SOUL.md`, which REPLACES the persona;
/// - Cursor: user rules are `.mdc` files with front matter, or server-side;
/// - MiniMax Code: the data dir moves with profiles and a legacy migration;
/// - OpenClaw: the file lives in a workspace configured in openclaw.json, and
///   may be on a remote Gateway;
/// - custom agents: Heph Work does not know their file layout.
pub(crate) fn agent_system_instructions_path(agent_type: AgentType) -> Option<PathBuf> {
    match agent_type {
        AgentType::ClaudeCode => {
            Some(crate::parsers::claude::resolve_claude_config_dir().join("CLAUDE.md"))
        }
        // `AGENTS.override.md` wins while it is non-blank.
        AgentType::Codex => Some(codex_style_instructions_file(
            &crate::parsers::codex::resolve_codex_home_dir(),
        )),
        // Antigravity reads every one of `~/.gemini/{AGENTS,GEMINI}.md` from a
        // hardcoded `~/.gemini` (it ignores `GEMINI_HOME`); `AGENTS.md` keeps
        // it apart from Gemini CLI's `GEMINI.md`.
        AgentType::Antigravity => Some(home_dir_or_default().join(".gemini").join("AGENTS.md")),
        AgentType::OpenCode => Some(
            crate::acp::opencode_config::config_dir()
                .unwrap_or_else(|| home_dir_or_default().join(".config").join("opencode"))
                .join("AGENTS.md"),
        ),
        AgentType::KimiCode => {
            Some(crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("AGENTS.md"))
        }
        AgentType::Grok => Some(crate::parsers::grok::resolve_grok_home_dir().join("AGENTS.md")),
        AgentType::DeepSeek => {
            Some(crate::parsers::deepseek::resolve_dsh_home_dir().join("AGENTS.md"))
        }
        // ZCode follows HOME / USERPROFILE only.
        AgentType::ZCode => Some(inherited_node_home_dir().join(".zcode").join("AGENTS.md")),
        AgentType::Cursor
        | AgentType::MiniMaxCode
        | AgentType::Custom(_) => None,
    }
}

const CODEX_INSTRUCTIONS_FILES: &[&str] = &["AGENTS.override.md", "AGENTS.md"];

/// Include both Codex candidates so a save can target the file the UI loaded
/// even if the override was cleared in the meantime.
fn agent_system_instructions_candidates(agent_type: AgentType) -> Vec<PathBuf> {
    let Some(resolved) = agent_system_instructions_path(agent_type) else {
        return Vec::new();
    };
    let mut candidates = vec![resolved.clone()];
    if agent_type == AgentType::Codex {
        if let Some(dir) = resolved.parent() {
            candidates.extend(CODEX_INSTRUCTIONS_FILES.iter().map(|name| dir.join(name)));
        }
    }
    candidates
}

/// `<dir>/AGENTS.override.md` while it holds anything but whitespace, else
/// `<dir>/AGENTS.md` — the file Codex (and its forks) actually loads.
fn codex_style_instructions_file(dir: &Path) -> PathBuf {
    let override_file = dir.join(CODEX_INSTRUCTIONS_FILES[0]);
    match fs::read_to_string(&override_file) {
        Ok(text) if !text.trim().is_empty() => override_file,
        _ => dir.join(CODEX_INSTRUCTIONS_FILES[1]),
    }
}


/// The agent's global instructions file as `(path, content)` for the settings
/// panel; the content is `None` when the file does not exist or cannot be read
/// as UTF-8 text.
pub(crate) fn load_agent_system_instructions(
    agent_type: AgentType,
) -> (Option<String>, Option<String>) {
    let path = agent_system_instructions_path(agent_type);
    let path_str = path.as_ref().map(|p| p.display().to_string());
    let content = path.and_then(|p| fs::read_to_string(p).ok());
    (path_str, content)
}

/// Write `content` as the agent's global instructions file.
///
/// The file belongs to the agent (and to the user, who may edit it by hand or
/// keep it in a dotfiles checkout), so the write is careful with it:
/// - content equal to what is on disk is not written at all, and empty content
///   for a missing file does not create it (nor its directory);
/// - a file that exists but cannot be read as text is refused rather than
///   replaced, since the panel showed it empty;
/// - the write is atomic and goes through a symlink, keeping the link and the
///   file's permissions.
///
/// `shown_path` is the file the panel displayed (the `system_instructions_file_path`
/// it was given); the write goes there, and only when it is one of the
/// agent's own instruction files. Without it the file is resolved afresh.
fn persist_agent_system_instructions(
    agent_type: AgentType,
    content: &str,
    shown_path: Option<&str>,
) -> Result<(), AcpError> {
    let Some(resolved) = agent_system_instructions_path(agent_type) else {
        return Err(AcpError::protocol(
            "this agent has no global instructions file",
        ));
    };
    let path = instructions_write_target(
        resolved,
        agent_system_instructions_candidates(agent_type),
        shown_path,
    )?;
    write_instructions_file(&path, content)
}

/// The file a save writes: the one the panel showed when it is among the
/// agent's `candidates`, else (nothing shown) the `resolved` one.
fn instructions_write_target(
    resolved: PathBuf,
    candidates: Vec<PathBuf>,
    shown_path: Option<&str>,
) -> Result<PathBuf, AcpError> {
    let Some(shown) = shown_path else {
        return Ok(resolved);
    };
    candidates
        .into_iter()
        .find(|candidate| candidate.display().to_string() == shown)
        .ok_or_else(|| {
            AcpError::protocol(format!(
                "{shown} is not this agent's instructions file (it is now {}); reopen the settings to edit it",
                resolved.display()
            ))
        })
}

fn write_instructions_file(path: &Path, content: &str) -> Result<(), AcpError> {
    let current = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(AcpError::protocol(format!(
                "failed to read instructions file {}: {e}",
                path.display()
            )))
        }
    };
    if current.as_deref().unwrap_or_default() == content {
        return Ok(());
    }
    crate::acp::opencode_config::write_atomic(path, content).map_err(|e| {
        AcpError::protocol(format!(
            "failed to write instructions file {}: {e}",
            path.display()
        ))
    })
}


pub(crate) fn load_agent_local_config_json(agent_type: AgentType) -> Option<String> {
    if agent_type == AgentType::Codex {
        return load_codex_local_config_json();
    }
    if agent_type == AgentType::KimiCode {
        return load_kimi_code_config_json();
    }
    if agent_type == AgentType::OpenCode {
        return load_opencode_config_text();
    }

    let path = agent_local_config_path(agent_type)?;
    if !path.exists() {
        return None;
    }

    let raw = fs::read_to_string(path).ok()?;
    let parsed = serde_json::from_str::<serde_json::Value>(&raw).ok()?;
    if !parsed.is_object() {
        return None;
    }
    serde_json::to_string_pretty(&parsed).ok()
}

/// What a patch subtree means where the base has nothing to merge it into: a
/// copy with its nested removal sentinels (`null` object values) dropped, or
/// `None` when it carried nothing but removals.
///
/// Copying such a subtree verbatim is what turned the "remove this key"
/// sentinel into a literal `null` on disk — and a `null` under
/// `~/.claude/settings.json`'s `env` is not "unset": the Claude Code CLI
/// stringifies it into `process.env`, so `ANTHROPIC_DEFAULT_OPUS_MODEL` becomes
/// the model name `"null"` and every row of the composer's model picker reads
/// `null`. The trigger is a first provider bind against a settings file that has
/// no `env` object yet, which is exactly the "no model configured" case: every
/// `ANTHROPIC_*_MODEL` key in the cascade patch is a removal.
///
/// Arrays are copied as-is: `merge_json_values` never treats their elements as
/// keys, so a `null` inside one is data, not a sentinel.
fn patch_addition(patch: &serde_json::Value) -> Option<serde_json::Value> {
    let Some(patch_obj) = patch.as_object() else {
        return Some(patch.clone());
    };
    let mut kept = serde_json::Map::new();
    for (key, value) in patch_obj {
        if value.is_null() {
            continue;
        }
        if let Some(value) = patch_addition(value) {
            kept.insert(key.clone(), value);
        }
    }
    // An object the patch author wrote as empty is a value in its own right; one
    // left empty by dropping removals asks for nothing and creates nothing.
    if kept.is_empty() && !patch_obj.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(kept))
}

fn merge_json_values(base: &mut serde_json::Value, patch: &serde_json::Value) {
    if let (Some(base_obj), Some(patch_obj)) = (base.as_object_mut(), patch.as_object()) {
        for (key, patch_value) in patch_obj {
            if patch_value.is_null() {
                // null in patch means "remove this key"
                base_obj.remove(key);
                continue;
            }
            match base_obj.get_mut(key) {
                Some(base_value) => merge_json_values(base_value, patch_value),
                // Nothing here to remove, so the subtree's own removal sentinels
                // must not be materialized alongside its real values.
                None => {
                    if let Some(value) = patch_addition(patch_value) {
                        base_obj.insert(key.clone(), value);
                    }
                }
            }
        }
        return;
    }

    // Type mismatch (or a non-object base): the patch replaces the base
    // wholesale, minus its removal sentinels — there is nothing here for them to
    // remove either. An all-removals object collapses to `{}` rather than
    // leaving the mistyped value in place.
    *base = patch_addition(patch).unwrap_or_else(|| serde_json::Value::Object(Default::default()));
}

fn persist_agent_local_config_json(
    agent_type: AgentType,
    config_patch_json: Option<&str>,
) -> Result<(), AcpError> {
    if agent_type == AgentType::Codex {
        // codex's files are written by the commit coordinator alone
        // (`codex_catalog::commit_user_change`), which owns the keys Heph Work
        // manages and writes config.toml and auth.json as one change; every
        // Codex save returns before reaching here.
        return Err(AcpError::protocol(
            "codex's config is written by the commit coordinator, not merged here",
        ));
    }
    if agent_type == AgentType::KimiCode {
        // Kimi's config.toml is written exclusively through the dedicated
        // `acp_update_kimi_code_config` command (structured/raw modes). The
        // generic JSON-merge persist must never touch it (it would write JSON
        // into a TOML file).
        return Ok(());
    }

    let Some(path) = agent_local_config_path(agent_type) else {
        return Ok(());
    };
    let Some(raw_patch) = config_patch_json else {
        return Ok(());
    };

    // The panel sends OpenCode's whole file, possibly with comments: it is
    // validated as OpenCode parses it and written as sent, never re-serialized.
    if agent_type == AgentType::OpenCode {
        return persist_opencode_config_text(raw_patch);
    }

    let patch = serde_json::from_str::<serde_json::Value>(raw_patch)
        .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
    if !patch.is_object() {
        return Err(AcpError::protocol(
            "invalid config_json: root must be a JSON object",
        ));
    }

    // From the read to the write: Gemini's and Qoder's `settings.json` hold
    // `mcpServers`, Claude Code's the `enabledPlugins` the MCP engine edits.
    let _mcp_lock = mcp_write_lock()?;
    let mut base = if path.exists() {
        match fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        {
            Some(existing) if existing.is_object() => existing,
            _ => serde_json::json!({}),
        }
    } else {
        serde_json::json!({})
    };

    merge_json_values(&mut base, &patch);
    let serialized = serde_json::to_string_pretty(&base)
        .map_err(|e| AcpError::protocol(format!("serialize config_json failed: {e}")))?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create config directory failed: {e}")))?;
    }
    fs::write(&path, format!("{serialized}\n"))
        .map_err(|e| AcpError::protocol(format!("write local config failed: {e}")))?;

    Ok(())
}

pub(crate) fn skill_storage_spec(agent_type: AgentType) -> Option<SkillStorageSpec> {
    match agent_type {
        AgentType::ClaudeCode => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![home_dir_or_default().join(".claude").join("skills")],
            project_rel_dirs: vec![".claude/skills"],
        }),
        AgentType::Codex => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
            global_dirs: vec![
                codex_home_dir().join("skills"),
                // `.system` is where Codex CLI stores its own bundled
                // skills (imagegen, skill-creator, etc.). The directory
                // name is a Codex convention, not a stable contract —
                // if Codex renames it we'll silently stop listing them.
                // `is_read_only_skill_path` mirrors this path to prevent
                // edit/delete from clobbering CLI assets.
                codex_home_dir().join("skills").join(".system"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".codex/skills", ".agents/skills"],
        }),
        // OpenCode 2 reads skills from `skills/` and `skill/` under its config
        // directory — `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`,
        // else `~/.config/opencode` (`acp::opencode_config`) — from the shared
        // `~/.agents/skills`, and in a project from `.opencode/skills`,
        // `.opencode/skill` and `.agents/skills` (`core/src/config/plugin/
        // skill.ts`, `compatibility.ts`). A skill is an `<id>/SKILL.md` bundle
        // or, at the top of one of those directories, a flat `<id>.md`
        // (`skill-scan.ts`, `skill-file.ts`). New skills go to the first of
        // each list, the layout OpenCode documents. It also reads
        // `.claude/skills`, which Heph Work lists under Claude Code, and the same
        // folders in every directory above the project; the composer's `/`
        // menu reads all of them (`acp::opencode_skills`).
        //
        // `~/.agents/skills` matters beyond OpenCode: OpenCode is a
        // "universal" agent for the `skills` CLI, whose global `skills add`
        // writes the real skill there and links nothing into OpenCode's own
        // directory, so without it CLI-installed skills would be invisible.
        AgentType::OpenCode => {
            let config_dir = crate::acp::opencode_config::config_dir()
                .unwrap_or_else(|| home_dir_or_default().join(".config").join("opencode"));
            Some(SkillStorageSpec {
                kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
                global_dirs: vec![
                    config_dir.join("skills"),
                    config_dir.join("skill"),
                    home_dir_or_default().join(".agents").join("skills"),
                ],
                project_rel_dirs: vec![".opencode/skills", ".opencode/skill", ".agents/skills"],
            })
        }
        // Kimi Code scans four roots, not two (`features/skill/catalog/
        // skillRoots.ts`): a user pair of `<KIMI_CODE_HOME>/skills` +
        // `<osHome>/.agents/skills`, and a project pair of `.kimi-code/skills`
        // + `.agents/skills`. Note the two bases differ — the brand dir hangs
        // off the DATA home (so `KIMI_CODE_HOME` moves it) while the shared
        // store hangs off the OS home (so it does not), which is why only the
        // first goes through `resolve_kimi_code_home_dir`. The kimi-native dir
        // stays first so Heph Work links into Kimi's own store by default and
        // toggling Kimi does not move a skill out from under pi/cline/codex,
        // which share `~/.agents/skills` too.
        //
        // Verified live rather than read off the source: with `KIMI_CODE_HOME`
        // pointed at an empty temp dir, `kimi acp` still advertised this
        // machine's `~/.agents/skills` entries as `skill:<name>` in
        // `available_commands_update`.
        AgentType::KimiCode => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".kimi-code/skills", ".agents/skills"],
        }),
        // Grok reads skills from `<GROK_HOME>/skills/` (default
        // `~/.grok/skills/`, one `SKILL.md`-bearing directory per skill) and
        // project-local `<root>/.grok/skills/`.
        AgentType::Grok => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![crate::parsers::grok::resolve_grok_home_dir().join("skills")],
            project_rel_dirs: vec![".grok/skills"],
        }),
        // Cursor discovers skills in `~/.cursor/skills` + the shared
        // `~/.agents/skills` store (user scope) and `.cursor/skills` /
        // `.agents/skills` in the workspace (verified against the CLI's own
        // discovery table). `~/.cursor/skills-cursor` holds Cursor's bundled
        // builtin skills — listed for visibility but write-protected via
        // `is_read_only_skill_path`.
        AgentType::Cursor => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                home_dir_or_default().join(".cursor").join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
                home_dir_or_default().join(".cursor").join("skills-cursor"),
            ],
            project_rel_dirs: vec![".cursor/skills", ".agents/skills"],
        }),
        // deepseek-acp mounts the upstream skills chain
        // (`dsh-skill-filesystem`), which discovers BOTH directory bundles
        // (`<id>/SKILL.md`) and flat `<id>.md` files — hence Codex's spec
        // shape. Its roots, highest rank first: `<project>/.dsh/skills`,
        // `<project>/.agents/skills`, `$DSH_HOME/skills` (default `~/.dsh`),
        // `$DSH_AGENTS_HOME/skills` (default `~/.agents`). The DeepSeek-native
        // directory comes first so linking targets it without cross-agent side
        // effects on the shared `.agents` store — the same ordering rationale
        // as pi and Cursor.
        AgentType::DeepSeek => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOrMarkdownFile,
            global_dirs: vec![
                crate::parsers::deepseek::resolve_dsh_home_dir().join("skills"),
                crate::parsers::deepseek::resolve_dsh_agents_home_dir().join("skills"),
            ],
            project_rel_dirs: vec![".dsh/skills", ".agents/skills"],
        }),
        // Antigravity's roots, as `agy acp` (1.5.18) loads them with the
        // default `--app-data-dir antigravity-cli`, CLI's own root first:
        //   home       `<GEMINI_HOME>/antigravity-cli/skills`
        //   home       `<GEMINI_HOME>/config/skills`        ← cross-surface global
        //   home       `~/.agents/skills`                   ← shared store
        //   workspace  `<cwd>/.agents/skills`
        //   workspace  `<cwd>/.agent/skills`
        //
        // Verified by planting one skill in each candidate: those five reach
        // the command list `agy acp` advertises, while `<cwd>/.gemini/skills`
        // — the standalone `agy_acp_server`'s workspace root, where Heph Work used
        // to install — is NOT read by the CLI, so installing there would write
        // skills the agent never loads.
        //
        // The two Gemini-home roots follow the resolved `GEMINI_HOME`, the
        // same tree `--gemini-dir` hands the CLI.
        //
        // `SkillDirectoryOnly`: the CLI's loader is opaque here, and the
        // directory bundle (`<id>/SKILL.md`) is the shape every agent
        // supports, so Heph Work installs that rather than guessing at a flat
        // `<id>.md` the agent may never load.
        AgentType::Antigravity => Some(SkillStorageSpec {
            kind: SkillStorageKind::SkillDirectoryOnly,
            global_dirs: vec![
                crate::parsers::antigravity::resolve_antigravity_cli_dir().join("skills"),
                crate::parsers::antigravity::resolve_antigravity_shared_config_dir()
                    .join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ],
            project_rel_dirs: vec![".agents/skills", ".agent/skills"],
        }),
        // The skills a ZCode session can use are the ones the official ZCode
        // runtime (`zcode app-server`, which the bridge spawns) loads — not the
        // bridge's own `$name` command list. The runtime's roots are
        // `resolveDefaultSkillRoots` in apps/zcode-cli/packages/adapters/src/
        // skills/roots.ts (read at the 0.16.9 and 0.17.0 sources): user
        // `<os home>/.zcode/skills` then `<os home>/.agents/skills`, and for
        // every directory from the cwd up to the Git worktree root,
        // `<dir>/.zcode/skills` then `<dir>/.agents/skills`, plus enabled
        // plugin caches, which stay ZCode's. Bundles only (`<id>/SKILL.md`).
        // [`project_skill_bases`] walks the same project folders.
        //
        // The OS home is what Node's `os.homedir()` answers, which on Windows
        // is `USERPROFILE`, not the profile folder `dirs::home_dir()` asks the
        // OS for ([`inherited_node_home_dir`]). It is never `ZCODE_HOME`: no
        // runtime caller passes a home directory to that function, and the
        // bridge hands `ZCODE_HOME` to the runtime only as its data root
        // (`ZCODE_DATA_BASE_DIR`, and only when the path ends in `.zcode`),
        // which the skill roots do not use. The bridge's command list reads
        // `$ZCODE_HOME/skills` instead, so with `ZCODE_HOME` pointing anywhere
        // but `~/.zcode`, a skill installed there would be offered as a
        // command that none of the runtime's default roots contains.
        //
        // `.zcode/skills` leads both pairs. It is where ZCode's own settings
        // create skills, global and project alike; the runtime prefers it over
        // `.agents/skills` in the same folder, so with a copy in each, the one
        // listed and edited here is the one ZCode uses; and installing there
        // leaves the shared store, which other agents read, alone. Of the
        // project folders, the bridge's command list reads only the cwd's
        // `.agents/skills`, so project skills created here are not offered as
        // commands, though the runtime loads them. Heph Work runs the agent in the
        // session cwd, which is what both the bridge and the runtime scan from.
        AgentType::ZCode => {
            let home = inherited_node_home_dir();
            Some(SkillStorageSpec {
                kind: SkillStorageKind::SkillDirectoryOnly,
                global_dirs: vec![
                    home.join(".zcode").join("skills"),
                    home.join(".agents").join("skills"),
                ],
                project_rel_dirs: vec![".zcode/skills", ".agents/skills"],
            })
        }
        // MiniMax Code's native profile roots and external skill discovery are
        // CLI-owned; do not install into a different profile than the launch
        // env selects.
        AgentType::MiniMaxCode => None,
        // Heph Work cannot detect where an arbitrary ACP agent loads skills from,
        // so custom agents are gated on the user's own declaration: that the
        // agent reads the shared `.agents/skills` store (the cross-agent
        // convention OpenCode, Gemini, Cline, Codex, pi, and Cursor already
        // follow), that it reads a dedicated directory of its own, or both.
        // The dedicated directory is listed first so linking targets it
        // without cross-agent side effects on the shared store — the same
        // ordering rationale as pi and Cursor. Undeclared (or deleted) agents
        // return `None`, which is also the gate that keeps them out of the
        // experts / office / science matrices (`supported_agents` derives from
        // this function). The dedicated path was normalized to absolute at
        // save time; a non-absolute value (a hand-edited database) is ignored
        // rather than resolved against an arbitrary working directory.
        AgentType::Custom(id) => {
            let decl = crate::acp::custom_registry::skills_decl(id);
            let mut global_dirs = Vec::new();
            if let Some(dir) = decl
                .dir
                .map(std::path::Path::new)
                .filter(|p| p.is_absolute())
            {
                global_dirs.push(dir.to_path_buf());
            }
            if decl.shared_store {
                global_dirs.push(home_dir_or_default().join(".agents").join("skills"));
            }
            if global_dirs.is_empty() {
                None
            } else {
                Some(SkillStorageSpec {
                    kind: SkillStorageKind::SkillDirectoryOnly,
                    global_dirs,
                    // Only the shared convention has a project-local layout;
                    // a dedicated directory is global by definition.
                    project_rel_dirs: if decl.shared_store {
                        vec![".agents/skills"]
                    } else {
                        vec![]
                    },
                })
            }
        }
    }
}

fn scope_rank(scope: AgentSkillScope) -> u8 {
    match scope {
        AgentSkillScope::Global => 0,
        AgentSkillScope::Project => 1,
    }
}

pub(crate) fn validate_skill_id(raw: &str) -> Result<String, AcpError> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(AcpError::protocol("skill id cannot be empty"));
    }
    if id.starts_with('.') {
        return Err(AcpError::protocol("skill id cannot start with a dot (.)"));
    }
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(AcpError::protocol(
            "skill id cannot contain path separators",
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return Err(AcpError::protocol(
            "skill id can only include letters, numbers, '-', '_' and '.'",
        ));
    }
    Ok(id.to_string())
}

pub(crate) fn scoped_skill_dirs(
    agent_type: AgentType,
    scope: AgentSkillScope,
    workspace_path: Option<&str>,
) -> Result<Vec<PathBuf>, AcpError> {
    let spec = skill_storage_spec(agent_type).ok_or_else(|| {
        AcpError::protocol(format!(
            "{agent_type} skills are not supported in Settings yet"
        ))
    })?;

    match scope {
        AgentSkillScope::Global => Ok(spec.global_dirs),
        AgentSkillScope::Project => {
            let workspace = workspace_path
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    AcpError::protocol("workspace_path is required for project scoped skills")
                })?;
            Ok(project_skill_dirs(agent_type, &spec, workspace))
        }
    }
}

/// Every directory an agent's PROJECT-scoped skills are read from, in the
/// order it reads them: its `project_rel_dirs`, in their declared order, under
/// each base [`project_skill_bases`] names, nearest base first. The first one
/// is where a new project skill goes.
fn project_skill_dirs(
    agent_type: AgentType,
    spec: &SkillStorageSpec,
    workspace: &str,
) -> Vec<PathBuf> {
    project_skill_bases(agent_type, workspace)
        .iter()
        .flat_map(|base| {
            spec.project_rel_dirs
                .iter()
                .map(move |relative| base.join(relative))
        })
        .collect()
}

/// The directories an agent's PROJECT-relative skill dirs hang off, nearest
/// first.
///
/// Normally just the workspace itself. DeepSeek and Kimi Code use one other
/// directory instead: both walk up from the session cwd to the nearest ancestor
/// containing `.git` before joining their project-relative skill dirs, falling
/// back to the cwd when they reach the filesystem root — DeepSeek in
/// `dsh-skill-filesystem`'s `findProjectRoot`, Kimi in
/// `features/skill/catalog/skillRoots.ts`'s `projectRoots` →
/// `findUpwardRoot(workDir, ".git", exists)`. Opening a subdirectory of a repo
/// as the workspace would otherwise make Heph Work create and list
/// `<subdir>/.dsh/skills` / `<subdir>/.kimi-code/skills` — a directory the agent
/// never scans, so the skill would simply never load, with nothing on screen
/// saying so.
///
/// Kimi's half was confirmed live: `kimi acp` launched with `cwd` at
/// `<repo>/sub` advertised the skills under `<repo>/.kimi-code/skills` and
/// `<repo>/.agents/skills` and ignored the ones under `<repo>/sub/...`.
///
/// ZCode scans every directory on that walk: `resolveProjectSkillDirectories`
/// in its runtime's `skills/roots.ts` returns each one from the cwd up to the
/// nearest ancestor containing `.git`, the cwd first, and the cwd alone when no
/// ancestor has one. A skill it loads from a parent folder is then listed and
/// edited where it is, and the copy listed for an id is the one the runtime
/// ranks first among its project folders. It loads a skill by its declared
/// `name`, though, and ranks user skills above project ones.
///
/// `.git` is matched as a plain path, file or directory: in a linked worktree
/// (which Heph Work creates routinely) it is a FILE, and all three upstreams'
/// existence probes (`pathExists` / `stat`) accept that too.
fn project_skill_bases(agent_type: AgentType, workspace: &str) -> Vec<PathBuf> {
    let workspace = PathBuf::from(workspace);
    let every_level = match agent_type {
        AgentType::DeepSeek | AgentType::KimiCode => false,
        AgentType::ZCode => true,
        _ => return vec![workspace],
    };
    let mut walked = Vec::new();
    let mut current = workspace.as_path();
    loop {
        walked.push(current.to_path_buf());
        if current.join(".git").exists() {
            return if every_level {
                walked
            } else {
                vec![current.to_path_buf()]
            };
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => return vec![workspace.clone()],
        }
    }
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md"))
        .unwrap_or(false)
}

fn skill_name_from_id(id: &str) -> String {
    id.to_string()
}

/// Best-effort extraction of a one-line skill description from a markdown
/// file's YAML frontmatter. Prefers `short-description` (commonly nested under
/// a `metadata:` block) and falls back to a top-level `description`. Only the
/// first 4 KiB is read; frontmatter always fits, and skill bodies can be large.
pub(crate) fn read_skill_description(content_path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = fs::File::open(content_path).ok()?;
    let mut buf = [0u8; 4096];
    let n = file.read(&mut buf).ok()?;
    let head = std::str::from_utf8(&buf[..n]).ok()?;

    let mut lines = head.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }

    let mut short: Option<String> = None;
    let mut long: Option<String> = None;
    for line in lines {
        let trimmed_end = line.trim_end();
        if trimmed_end == "---" || trimmed_end == "..." {
            break;
        }
        let is_top_level = !line.starts_with(|c: char| c.is_whitespace());
        let stripped = line.trim();

        // `short-description` is allowed at any indent so it resolves when
        // nested under `metadata:` (Codex's `.system` skills follow this).
        if short.is_none() {
            if let Some(rest) = stripped.strip_prefix("short-description:") {
                if let Some(val) = parse_frontmatter_scalar(rest) {
                    short = Some(val);
                    break;
                }
            }
        }
        // `description` is only honored at the top level to avoid colliding
        // with unrelated nested `description:` keys.
        if is_top_level && long.is_none() {
            if let Some(rest) = line.strip_prefix("description:") {
                if let Some(val) = parse_frontmatter_scalar(rest) {
                    long = Some(val);
                }
            }
        }
    }
    short.or(long)
}

/// Read a single-line YAML scalar (with optional matching quotes). Returns
/// `None` for empty values or block-scalar markers (`|` / `>`) we can't span.
fn parse_frontmatter_scalar(rest: &str) -> Option<String> {
    let val = rest.trim();
    if val.starts_with('|') || val.starts_with('>') {
        return None;
    }
    let unquoted = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(val)
        .trim();
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
}

pub(crate) fn build_skill_item(
    id: String,
    scope: AgentSkillScope,
    layout: AgentSkillLayout,
    path: PathBuf,
) -> AgentSkillItem {
    let description = read_skill_description(&skill_content_path(layout, &path));
    AgentSkillItem {
        name: skill_name_from_id(&id),
        id,
        scope,
        layout,
        path: path.to_string_lossy().to_string(),
        description,
        read_only: false,
        // Filled in by `crate::skills::world::annotate_items` where a listing
        // is served.
        link_target: None,
        owner: crate::acp::types::AgentSkillOwner::Agent,
        pack: None,
        heph_work_copy: false,
        plugin: None,
    }
}

/// Codex ships a handful of built-in skills under `~/.codex/skills/.system/`
/// (imagegen, skill-creator, etc.). We scan that directory so users see
/// these in the `$` autocomplete and the Skills settings list — but any
/// write to those files would clobber the CLI's own assets.
pub(crate) fn is_read_only_skill_path(agent_type: AgentType, skill_path: &Path) -> bool {
    let ro_root = match agent_type {
        AgentType::Codex => codex_home_dir().join("skills").join(".system"),
        // Cursor's bundled builtin skills; the CLI restores them on update,
        // so editing/deleting through Heph Work would silently be undone.
        AgentType::Cursor => home_dir_or_default().join(".cursor").join("skills-cursor"),
        // `dsh-skill-filesystem` sets `skipSystem` on the `$DSH_HOME/skills`
        // root, so anything under `.system/` there belongs to the DeepSeek
        // Harness product CLI, not to the user — never write through it.
        AgentType::DeepSeek => crate::parsers::deepseek::resolve_dsh_home_dir()
            .join("skills")
            .join(".system"),
        _ => return false,
    };
    skill_path.starts_with(&ro_root)
}

fn skill_content_path(layout: AgentSkillLayout, skill_path: &Path) -> PathBuf {
    match layout {
        AgentSkillLayout::SkillDirectory => skill_path.join("SKILL.md"),
        AgentSkillLayout::MarkdownFile => skill_path.to_path_buf(),
    }
}

/// Symlink-safe removal: if `path` is a symlink (to a file or directory),
/// only the link itself is removed. Otherwise directories are removed
/// recursively and files are unlinked. This prevents `remove_dir_all` from
/// accidentally wiping the contents of a symlink target — which is critical
/// for the Experts feature where agent skill dirs may contain symlinks into
/// the central `~/.heph-work/skills/` store.
pub(crate) fn remove_skill_entry(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let file_type = meta.file_type();

    #[cfg(windows)]
    let is_reparse_point = {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    };

    if file_type.is_symlink() {
        #[cfg(windows)]
        {
            // Directory symlinks on Windows require remove_dir.
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    fs::remove_dir(path)
                }
                Err(err) => Err(err),
            };
        }

        #[cfg(not(windows))]
        {
            return fs::remove_file(path);
        }
    }

    if file_type.is_dir() {
        #[cfg(windows)]
        {
            // Junctions are directory reparse points; remove only the link.
            if is_reparse_point {
                return fs::remove_dir(path);
            }
        }
        return fs::remove_dir_all(path);
    }

    fs::remove_file(path)
}

pub(crate) fn list_skills_from_dir(
    scope: AgentSkillScope,
    dir: &Path,
    kind: SkillStorageKind,
) -> Result<Vec<AgentSkillItem>, AcpError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(dir)
        .map_err(|e| AcpError::protocol(format!("failed to read skills directory: {e}")))?;

    let mut by_id: BTreeMap<String, AgentSkillItem> = BTreeMap::new();
    for entry in entries {
        let entry = match entry {
            Ok(value) => value,
            Err(_) => continue,
        };
        let path = entry.path();
        let file_name = entry.file_name();
        let id = file_name.to_string_lossy().to_string();

        if path.is_dir()
            && matches!(
                kind,
                SkillStorageKind::SkillDirectoryOnly
                    | SkillStorageKind::SkillDirectoryOrMarkdownFile
            )
        {
            let skill_doc = path.join("SKILL.md");
            if !skill_doc.is_file() {
                continue;
            }
            by_id.insert(
                id.clone(),
                build_skill_item(id, scope, AgentSkillLayout::SkillDirectory, path),
            );
            continue;
        }

        if path.is_file()
            && matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile)
            && is_markdown_file(&path)
        {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| id.clone());
            if by_id.contains_key(&stem) {
                continue;
            }
            by_id.insert(
                stem.clone(),
                build_skill_item(stem, scope, AgentSkillLayout::MarkdownFile, path),
            );
        }
    }

    Ok(by_id.into_values().collect())
}

fn locate_existing_skill(
    dir: &Path,
    kind: SkillStorageKind,
    skill_id: &str,
    scope: AgentSkillScope,
) -> Option<AgentSkillItem> {
    if matches!(
        kind,
        SkillStorageKind::SkillDirectoryOnly | SkillStorageKind::SkillDirectoryOrMarkdownFile
    ) {
        let skill_dir = dir.join(skill_id);
        if skill_dir.is_dir() && skill_dir.join("SKILL.md").is_file() {
            return Some(build_skill_item(
                skill_id.to_string(),
                scope,
                AgentSkillLayout::SkillDirectory,
                skill_dir,
            ));
        }
    }

    if matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile) {
        let file_path = dir.join(format!("{skill_id}.md"));
        if file_path.is_file() {
            return Some(build_skill_item(
                skill_id.to_string(),
                scope,
                AgentSkillLayout::MarkdownFile,
                file_path,
            ));
        }
    }

    None
}

pub(crate) fn locate_existing_skill_across_dirs(
    dirs: &[PathBuf],
    kind: SkillStorageKind,
    skill_id: &str,
    scope: AgentSkillScope,
) -> Option<AgentSkillItem> {
    for dir in dirs {
        if let Some(found) = locate_existing_skill(dir, kind, skill_id, scope) {
            return Some(found);
        }
    }
    None
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRuntimeConfig {
    #[serde(default, alias = "api_base_url")]
    api_base_url: Option<String>,
    #[serde(default, alias = "api_key")]
    api_key: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_env_strings")]
    env: BTreeMap<String, String>,
}

/// Read an agent config's `env` map, skipping entries whose value is not a
/// string instead of failing the whole parse.
///
/// Both readers of this struct discard the ENTIRE local config on a parse error
/// (`build_runtime_env_from_setting` and the agent-info env projection), so one
/// odd value would silently cost the launch env its base URL and key too. The
/// value seen in the wild is `null` — written by an older
/// [`merge_json_values`], see [`patch_addition`] — but a hand-edited number or
/// bool deserves the same containment.
fn deserialize_env_strings<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(key, value)| match value {
            serde_json::Value::String(value) => Some((key, value)),
            _ => None,
        })
        .collect())
}

fn trim_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

// ---------------------------------------------------------------------------
// Cursor settings panel (cli-config.json + auth / models probes)
// ---------------------------------------------------------------------------

fn cursor_cli_config_path() -> PathBuf {
    crate::parsers::cursor::resolve_cursor_config_dir().join("cli-config.json")
}

fn load_cursor_cli_config_raw() -> Option<String> {
    fs::read_to_string(cursor_cli_config_path()).ok()
}

/// Project the structured controls out of a raw cli-config.json text.
/// Malformed JSON yields defaults (the panel shows the raw text separately).
pub(crate) fn parse_cursor_settings(raw: &str) -> crate::acp::types::CursorSettings {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return crate::acp::types::CursorSettings::default();
    };
    let string_list = |val: Option<&serde_json::Value>| -> Vec<String> {
        val.and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    crate::acp::types::CursorSettings {
        sandbox_mode: v
            .pointer("/sandbox/mode")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        permissions_allow: string_list(v.pointer("/permissions/allow")),
        permissions_deny: string_list(v.pointer("/permissions/deny")),
    }
}

/// Merge the Cursor panel's structured controls into the raw cli-config.json
/// text. Only the managed keys are touched; every other key (editor prefs,
/// hints, network, …) is preserved verbatim. `None` fields leave their key
/// as-is; `Some` fields replace it (lists wholesale).
fn apply_cursor_structured_config(
    base: &str,
    patch: &crate::acp::types::CursorStructuredConfig,
) -> Result<String, AcpError> {
    let mut root: serde_json::Value = if base.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(base)
            .map_err(|e| AcpError::protocol(format!("invalid cursor cli-config.json: {e}")))?
    };
    if !root.is_object() {
        return Err(AcpError::protocol(
            "invalid cursor cli-config.json: root must be a JSON object",
        ));
    }
    let obj = root.as_object_mut().expect("checked object");

    // Drop the legacy `approvalMode` key an earlier panel version wrote: the
    // CLI never reads it from cli-config.json (approval mode lives in each
    // chat's store.db metadata, seeded by the `--force`/`--auto-review`
    // launch flags), so leaving it around only misleads whoever inspects the
    // file.
    obj.remove("approvalMode");
    if let Some(mode) = &patch.sandbox_mode {
        let sandbox = obj
            .entry("sandbox")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(sandbox_obj) = sandbox.as_object_mut() {
            if mode.trim().is_empty() {
                sandbox_obj.remove("mode");
            } else {
                sandbox_obj.insert("mode".into(), serde_json::Value::String(mode.clone()));
            }
        }
    }
    let mut set_rules = |key: &str, rules: &Option<Vec<String>>| {
        if let Some(rules) = rules {
            let permissions = obj
                .entry("permissions")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(perm_obj) = permissions.as_object_mut() {
                let cleaned: Vec<serde_json::Value> = rules
                    .iter()
                    .map(|r| r.trim())
                    .filter(|r| !r.is_empty())
                    .map(|r| serde_json::Value::String(r.to_string()))
                    .collect();
                perm_obj.insert(key.to_string(), serde_json::Value::Array(cleaned));
            }
        }
    };
    set_rules("allow", &patch.permissions_allow);
    set_rules("deny", &patch.permissions_deny);

    serde_json::to_string_pretty(&root)
        .map_err(|e| AcpError::protocol(format!("serialize cursor cli-config failed: {e}")))
}

/// Validate + write cli-config.json (whole-document; the merge already
/// preserved unmanaged keys).
fn persist_cursor_cli_config(text: &str) -> Result<(), AcpError> {
    let parsed = serde_json::from_str::<serde_json::Value>(text)
        .map_err(|e| AcpError::protocol(format!("invalid cursor cli-config.json: {e}")))?;
    if !parsed.is_object() {
        return Err(AcpError::protocol(
            "invalid cursor cli-config.json: root must be a JSON object",
        ));
    }
    let path = cursor_cli_config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AcpError::protocol(format!("create cursor config dir failed: {e}")))?;
    }
    fs::write(&path, format!("{text}\n"))
        .map_err(|e| AcpError::protocol(format!("write cursor cli-config failed: {e}")))
}

/// The cursor-agent binary Heph Work would launch: managed cache first, then the
/// user's own install (PATH / ~/.local/bin) — the same order as `build_agent`.
fn resolve_cursor_binary() -> Option<PathBuf> {
    if let Ok(Some((path, _))) =
        binary_cache::find_best_cached_binary_for_agent(AgentType::Cursor, "cursor-agent")
    {
        return Some(path);
    }
    resolve_system_agent_binary("cursor-agent")
}

/// The Cursor agent's effective probe env: the saved env (env_json) with the
/// settings form's live API key applied on top, so `status` / `models` test
/// exactly the credential on screen rather than a stale saved value.
///
/// `api_key` is the form value — `Some(key)` in API-key mode, `Some("")` in
/// subscription mode to force (and verify) the browser-login credential.
/// `CURSOR_API_KEY` is always materialized (empty when unset) so
/// `run_cursor_probe` makes an explicit set-or-remove decision and a stale
/// inherited key can never leak in and produce a bogus "invalid API key".
/// `CURSOR_API_BASE_URL` is always cleared — the CLI has no custom-endpoint
/// support, so a base URL is never a valid probe input.
async fn cursor_probe_env(db: &AppDatabase, api_key: Option<&str>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> =
        agent_setting_service::get_by_agent_type(&db.conn, AgentType::Cursor)
            .await
            .ok()
            .flatten()
            .and_then(|m| m.env_json)
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
            .unwrap_or_default();
    if let Some(key) = api_key {
        env.insert("CURSOR_API_KEY".to_string(), key.trim().to_string());
    }
    // Materialize the key so an unset one becomes an explicit empty ⇒ removed.
    env.entry("CURSOR_API_KEY".to_string()).or_default();
    // Scrub any stale base URL (legacy env_json row or inherited dev-shell
    // export): empty ⇒ removed by run_cursor_probe.
    env.insert("CURSOR_API_BASE_URL".to_string(), String::new());
    env
}

/// Run a cursor-agent subcommand with a timeout, capturing stdout.
async fn run_cursor_probe(
    args: &[&str],
    timeout_secs: u64,
    extra_env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let bin = resolve_cursor_binary().ok_or_else(|| "cursor-agent is not installed".to_string())?;
    let mut cmd = crate::process::tokio_command(&bin);
    cmd.args(args);
    for (key, value) in extra_env {
        if value.trim().is_empty() {
            // This process's env is inherited by the child; an empty value means
            // "ensure absent" so a stale inherited CURSOR_API_KEY can't leak in.
            cmd.env_remove(key);
        } else {
            cmd.env(key, value);
        }
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        cmd.output(),
    )
    .await
    .map_err(|_| format!("cursor-agent {} timed out", args.join(" ")))?
    .map_err(|e| format!("failed to run cursor-agent: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.status.success() && stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "cursor-agent {} failed: {}",
            args.join(" "),
            stderr.trim()
        ));
    }
    Ok(stdout)
}

/// The exact phrase `cursor-agent status` prints when it HAS a stored login but
/// could not use it: `gatherStatusInfo` calls `getMe` with the access token and
/// falls into this branch when that call throws, while still reporting
/// `isAuthenticated: true` (it decides that from token presence alone, never
/// from the token's `exp`).
///
/// Matched as a literal because it is one: the CLI emits these strings in
/// English regardless of locale, and they are what carries the difference
/// between "signed in" and "signed in with a credential that no longer works".
const CURSOR_STATUS_UNVERIFIED_MARKER: &str = "unable to fetch user details";

/// Whether the login `cursor-agent status` reports actually worked against
/// Cursor's backend — see [`crate::acp::types::CursorAuthStatus::credential_verified`]
/// for why the two are not the same question.
///
/// Deliberately conservative: only the CLI's own "I could not reach the
/// backend with this token" branch counts as unverified. Every other shape —
/// user details present, details missing for some other reason, a field we do
/// not recognize — is left as verified, so an unfamiliar status output cannot
/// invent a login problem the user does not have.
fn cursor_credential_verified(status: &serde_json::Value) -> Option<bool> {
    let authenticated = status
        .get("isAuthenticated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !authenticated {
        // Nothing to verify: the panel already renders this as "not signed in".
        return None;
    }
    let message = status
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(!message.contains(CURSOR_STATUS_UNVERIFIED_MARKER))
}

pub(crate) async fn acp_cursor_auth_status_core(
    db: &AppDatabase,
    api_key: Option<String>,
) -> crate::acp::types::CursorAuthStatus {
    let binary_path = resolve_cursor_binary().map(|p| p.to_string_lossy().to_string());
    if binary_path.is_none() {
        return crate::acp::types::CursorAuthStatus {
            installed: false,
            is_authenticated: false,
            raw_status: None,
            email: None,
            membership: None,
            error: None,
            binary_path: None,
            credential_verified: None,
        };
    }
    let extra_env = cursor_probe_env(db, api_key.as_deref()).await;
    match run_cursor_probe(&["status", "--format", "json"], 20, &extra_env).await {
        Ok(stdout) => {
            // The CLI prints one JSON object; scan to the first `{` so a
            // leading log line can't break parsing.
            let json_start = stdout.find('{').unwrap_or(0);
            match serde_json::from_str::<serde_json::Value>(stdout[json_start..].trim()) {
                Ok(v) => {
                    let get_str = |keys: &[&str]| {
                        keys.iter().find_map(|k| {
                            v.get(*k)
                                .and_then(serde_json::Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                    };
                    // Email is nested under `userInfo` in current CLI output;
                    // fall back to a top-level field for forward-compatibility.
                    let email = v
                        .get("userInfo")
                        .and_then(|u| u.get("email"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| get_str(&["email", "userEmail", "user_email"]));
                    crate::acp::types::CursorAuthStatus {
                        installed: true,
                        is_authenticated: v
                            .get("isAuthenticated")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        raw_status: get_str(&["status", "message"]),
                        email,
                        membership: get_str(&["membershipType", "membership", "plan"]),
                        error: None,
                        binary_path: binary_path.clone(),
                        credential_verified: cursor_credential_verified(&v),
                    }
                }
                Err(e) => crate::acp::types::CursorAuthStatus {
                    installed: true,
                    is_authenticated: false,
                    raw_status: Some(truncate_probe_output(&stdout)),
                    email: None,
                    membership: None,
                    error: Some(format!("unexpected status output: {e}")),
                    binary_path: binary_path.clone(),
                    credential_verified: None,
                },
            }
        }
        Err(err) => crate::acp::types::CursorAuthStatus {
            installed: true,
            is_authenticated: false,
            raw_status: None,
            email: None,
            membership: None,
            error: Some(err),
            binary_path,
            credential_verified: None,
        },
    }
}

pub(crate) async fn acp_cursor_list_models_core(
    db: &AppDatabase,
    api_key: Option<String>,
) -> crate::acp::types::CursorModelsResult {
    let extra_env = cursor_probe_env(db, api_key.as_deref()).await;
    match run_cursor_probe(&["models"], 30, &extra_env).await {
        Ok(stdout) => {
            let (models, default_model) = parse_cursor_models(&stdout);
            crate::acp::types::CursorModelsResult {
                models,
                default_model,
                error: None,
            }
        }
        Err(err) => crate::acp::types::CursorModelsResult {
            models: Vec::new(),
            default_model: None,
            error: Some(err),
        },
    }
}

/// Parse `cursor-agent models` output. Each model line is
/// `<id> - <label> [(default)]` (e.g. `claude-opus-4-8-high - Opus 4.8 1M`,
/// `auto - Auto (default)`); a leading `Available models` header and blank
/// lines are skipped. Returns the entries in CLI order plus the default id.
fn parse_cursor_models(stdout: &str) -> (Vec<crate::acp::types::CursorModelInfo>, Option<String>) {
    let mut models: Vec<crate::acp::types::CursorModelInfo> = Vec::new();
    let mut default_model = None;
    for line in stdout.lines() {
        let cleaned = strip_ansi(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Split id from label on the first " - ". A line with no " - " is only
        // a model if it's a bare single-token id — otherwise it's prose (the
        // "Available models" header has a space, so it's skipped below).
        let (id_raw, label_raw) = trimmed.split_once(" - ").unwrap_or((trimmed, ""));
        let id = id_raw
            .trim()
            .trim_start_matches(['-', '*', '\u{2022}'])
            .trim();
        if id.is_empty() || id.contains(char::is_whitespace) {
            continue;
        }
        let is_default = label_raw.contains("(default)") || label_raw.contains("(current)");
        let label = label_raw
            .replace("(default)", "")
            .replace("(current)", "")
            .trim()
            .to_string();
        if is_default {
            default_model = Some(id.to_string());
        }
        if !models.iter().any(|m| m.id == id) {
            models.push(crate::acp::types::CursorModelInfo {
                id: id.to_string(),
                label,
                is_default,
            });
        }
    }
    (models, default_model)
}

/// Strip ANSI SGR escape sequences from CLI output.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn truncate_probe_output(s: &str) -> String {
    let t = s.trim();
    if t.len() > 400 {
        format!("{}…", &t[..t.char_indices().take_while(|(i, _)| *i < 400).last().map(|(i, c)| i + c.len_utf8()).unwrap_or(400)])
    } else {
        t.to_string()
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cursor_auth_status(
    db: State<'_, AppDatabase>,
    api_key: Option<String>,
) -> Result<crate::acp::types::CursorAuthStatus, AcpError> {
    Ok(acp_cursor_auth_status_core(&db, api_key).await)
}


#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cursor_list_models(
    db: State<'_, AppDatabase>,
    api_key: Option<String>,
) -> Result<crate::acp::types::CursorModelsResult, AcpError> {
    Ok(acp_cursor_list_models_core(&db, api_key).await)
}

/// Primary env var keys for each agent type: (api_base_url, api_key, model).
/// Shared by runtime env resolution, model-provider cascade, and config patching.
fn agent_env_keys(agent_type: AgentType) -> (&'static str, &'static str, &'static str) {
    match agent_type {
        AgentType::ClaudeCode => (
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_MODEL",
        ),
        // Kimi Code does NOT read shell KIMI_API_KEY/OPENAI_API_KEY; the only
        // non-interactive credential path is the `KIMI_MODEL_*` family, which
        // also takes priority over `~/.kimi-code/config.toml`.
        AgentType::KimiCode => ("KIMI_MODEL_BASE_URL", "KIMI_MODEL_API_KEY", "KIMI_MODEL_NAME"),
        // Grok's non-interactive credential is `XAI_API_KEY`. Model + endpoint
        // also have working env overrides (verified against the 0.2.94 binary):
        // `GROK_DEFAULT_MODEL` selects the default model and `GROK_XAI_API_BASE_URL`
        // overrides the API base URL (both win over ~/.grok/config.toml). Note:
        // `XAI_MODEL` is NOT read by Grok — the earlier placeholder was inert.
        AgentType::Grok => ("GROK_XAI_API_BASE_URL", "XAI_API_KEY", "GROK_DEFAULT_MODEL"),
        // Cursor's non-interactive credential is `CURSOR_API_KEY` (an
        // alternative to `cursor-agent login`); `CURSOR_API_BASE_URL` is the
        // endpoint override (both verified against the 2026.07.16 CLI bundle).
        // The CLI reads NO model env var — `CURSOR_MODEL` is an inert
        // placeholder so the generic cascade never lands on OPENAI_* keys;
        // model selection flows through the Cursor panel / ACP instead.
        AgentType::Cursor => ("CURSOR_API_BASE_URL", "CURSOR_API_KEY", "CURSOR_MODEL"),
        // The real endpoint knob is `DEEPSEEK_BASE_URL`, read by the
        // `llm-deepseek` adapter through the launch-environment snapshot —
        // which, when the host installs none (deepseek-acp does not), falls
        // back to `process.env`, so Heph Work's launch env reaches it. It resolves
        // per request (`config.baseURL ?? env ?? <default>`), NOT at load. The
        // default and the protocol moved in deepseek-acp 0.10.0: through 0.9.0
        // OpenAI Chat Completions at `https://api.deepseek.com`, since then
        // DeepSeek's Anthropic-compatible Messages API (`<base>/v1/messages`)
        // at `https://api.deepseek.com/anthropic`, so a bound endpoint must
        // serve the latter. `DEEPSEEK_ACP_PROVIDER` is a different thing entirely —
        // the provider ROUTE id (`deepseek-official`), a registry key rather
        // than a URL — so it must not ride the base-url slot, or binding a
        // model provider would write an endpoint into the route selector and
        // break every request. All three keep the generic cascade off the
        // OPENAI_* keys.
        AgentType::DeepSeek => (
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_ACP_MODEL",
        ),
        // Antigravity's credential depends on the auth method the settings
        // panel picked, and the panel writes the right one directly; the slot
        // named here is the Gemini Developer API key, which is what
        // `auth.type = "gemini-api-key"` reads (the server says so in its own
        // `auth_required` message). `AGY_ACP_DEFAULT_MODEL` is real — it is
        // the env the server's `get_default_model_id` consults before falling
        // back to `gemini-3.8-flash-high` (for an Agent Platform session
        // `gemini-4-argon-high` from 1.4.1, `gemini-4-carbon-medium` from
        // 1.5.0). There is NO endpoint override, so
        // the base-url slot stays an inert `AGY_BASE_URL` placeholder for the
        // same reason `CURSOR_MODEL` above are: it keeps the
        // generic cascade off the `OPENAI_*` keys.
        AgentType::Antigravity => (
            "AGY_BASE_URL",
            "GEMINI_API_KEY",
            "AGY_ACP_DEFAULT_MODEL",
        ),
        _ => ("OPENAI_BASE_URL", "OPENAI_API_KEY", "OPENAI_MODEL"),
    }
}


/// Serialize a BTreeMap into env_json for database storage.
/// Returns `None` when the map is empty.
fn serialize_env_map(env: &BTreeMap<String, String>) -> Result<Option<String>, AcpError> {
    if env.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(env)
            .map(Some)
            .map_err(|e| AcpError::protocol(e.to_string()))
    }
}

pub(crate) fn build_runtime_env_from_setting(
    agent_type: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
    local_config_json: Option<&str>,
) -> BTreeMap<String, String> {
    let mut merged = setting
        .and_then(|model| model.env_json.as_deref())
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(raw).ok())
        .unwrap_or_default();

    let Some(raw_config_json) = local_config_json else {
        return merged;
    };
    // OpenCode 与 Antigravity 的本地配置均为各自 CLI 的原生配置文件，而非 Heph Work
    // 的通用 `AgentRuntimeConfig` 结构；跳过通用映射以避免把 CLI 自身的顶层字段
    // （如 `model`）误导出为启动环境变量。
    if matches!(agent_type, AgentType::OpenCode | AgentType::Antigravity) {
        return merged;
    }
    let Ok(config) = serde_json::from_str::<AgentRuntimeConfig>(raw_config_json) else {
        return merged;
    };

    for (key, value) in config.env {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        merged.insert(key, trimmed.to_string());
    }

    // MiniMax Code uses its existing native login/provider configuration.
    // Explicit env overrides remain available, but generic provider fields
    // must not synthesize OPENAI_* or invented MiniMax variables.
    if agent_type == AgentType::MiniMaxCode {
        return merged;
    }

    let (api_base_url_key, api_key_key, model_key) = agent_env_keys(agent_type);
    if let Some(value) = trim_non_empty(config.api_base_url) {
        merged.insert(api_base_url_key.to_string(), value);
    }
    if let Some(value) = trim_non_empty(config.api_key) {
        merged.insert(api_key_key.to_string(), value);
    }
    if agent_type != AgentType::ClaudeCode {
        if let Some(value) = trim_non_empty(config.model) {
            merged.insert(model_key.to_string(), value);
        }
    }


    merged
}

/// Agents that keep their own provider configuration and take no Heph Work model
/// provider: MiniMax Code (its own login and providers), and OpenCode, whose
/// providers live in its config and credential store and whose `openai`
/// integration would otherwise pick up the bound provider's key from the
/// `OPENAI_*` env the generic binding writes. Binding one is refused, and a
/// binding stored earlier is ignored at launch.
fn keeps_own_providers(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::MiniMaxCode | AgentType::OpenCode)
}

/// Resolve model provider credentials into runtime env vars if `model_provider_id` is set.
pub(crate) async fn apply_model_provider_env(
    agent_type: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
    runtime_env: &mut BTreeMap<String, String>,
    conn: &sea_orm::DatabaseConnection,
) {
    if keeps_own_providers(agent_type) {
        return;
    }
    let provider_id = match setting.and_then(|s| s.model_provider_id) {
        Some(id) => id,
        None => return,
    };
    let provider = match model_provider_service::get_by_id(conn, provider_id).await {
        Ok(Some(p)) => p,
        _ => return,
    };
    let (url_key, key_key, _) = agent_env_keys(agent_type);
    if !provider.api_url.trim().is_empty() {
        runtime_env.insert(url_key.to_string(), provider.api_url.clone());
    }
    if !provider.api_key.trim().is_empty() {
        runtime_env.insert(key_key.to_string(), provider.api_key.clone());
    }
}

/// The `/model` picker ids Heph Work adds to a Claude launch
/// ([`crate::acp::claude_model_picker`]): the bound provider's, else the ones
/// kept for the unbound panel — and only for a launch against a gateway
/// (`ANTHROPIC_BASE_URL`), where Anthropic's own API would refuse them.
/// Whatever the per-agent env put under the launch key is dropped first, so
/// the stored ids are the only source.
async fn apply_claude_model_picker_env(
    setting: Option<&crate::db::entities::agent_setting::Model>,
    runtime_env: &mut BTreeMap<String, String>,
    conn: &sea_orm::DatabaseConnection,
) {
    use crate::acp::claude_model_picker as picker;
    runtime_env.remove(picker::LAUNCH_KEY);
    if runtime_env
        .get("ANTHROPIC_BASE_URL")
        .is_none_or(|url| url.trim().is_empty())
    {
        return;
    }
    let ids = match setting.and_then(|s| s.model_provider_id) {
        Some(id) => match model_provider_service::get_by_id(conn, id).await {
            Ok(Some(provider)) => picker::provider_ids(provider.model.as_deref()),
            _ => Vec::new(),
        },
        None => crate::db::service::app_metadata_service::get_value(conn, picker::METADATA_KEY)
            .await
            .ok()
            .flatten()
            .map(|raw| picker::decode(&raw))
            .unwrap_or_default(),
    };
    if let Some(encoded) = picker::encode(&ids) {
        runtime_env.insert(picker::LAUNCH_KEY.to_string(), encoded);
    }
}

/// Claude Code provider-model JSON keys → ANTHROPIC_*_MODEL env var names.
const CLAUDE_MODEL_KEY_MAP: &[(&str, &str)] = &[
    ("main", "ANTHROPIC_MODEL"),
    ("reasoning", "ANTHROPIC_REASONING_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    // What the `fable` alias resolves to (and so `best`, where Fable is
    // available), and the id the CLI recognizes as a Fable model for its
    // automatic model fallback on third-party providers.
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
    // The custom model option trio appends one entry to the in-session /model
    // picker (a model the provider's gateway serves). Carried by the provider's
    // model JSON like the six model fields, so binding/cascade pushes it too.
    ("customOption", "ANTHROPIC_CUSTOM_MODEL_OPTION"),
    ("customOptionName", "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
    (
        "customOptionDescription",
        "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    ),
];

/// Parse the model field stored on a model_provider into the env-var actions to
/// apply on the dependent agent's `env_json` / local config file.
///
/// The provider's model field is authoritative: every env key relevant to the
/// agent type is returned, with `Some(value)` meaning "set" and `None` meaning
/// "clear". This lets the caller overwrite even when the provider's value is
/// empty.
///
/// - Claude: returns one entry per `CLAUDE_MODEL_KEY_MAP` row — the six
///   ANTHROPIC_*_MODEL fields plus the ANTHROPIC_CUSTOM_MODEL_OPTION trio. Each
///   entry is `None` when the provider's JSON omits that key or has an empty
///   value.
/// - Gemini: returns `GEMINI_MODEL`.
/// - DeepSeek: returns `DEEPSEEK_ACP_MODEL`.
/// - Codex: returns `OPENAI_MODEL` so the provider can override env_json (the
///   root `model` in `config.toml` is handled separately by
///   `provider_codex_model_action`).
/// - Others: returns `OPENAI_MODEL`.
pub(crate) fn parse_provider_model(
    agent_type: AgentType,
    raw: Option<&str>,
) -> BTreeMap<String, Option<String>> {
    let mut out: BTreeMap<String, Option<String>> = BTreeMap::new();
    let trimmed_raw = raw.map(str::trim).filter(|s| !s.is_empty());
    match agent_type {
        AgentType::ClaudeCode => {
            let parsed = trimmed_raw
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .and_then(|v| v.as_object().cloned());
            for (key, env_name) in CLAUDE_MODEL_KEY_MAP {
                let value = parsed
                    .as_ref()
                    .and_then(|obj| obj.get(*key))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                out.insert((*env_name).to_string(), value);
            }
        }
        // Kimi reads its model name from KIMI_MODEL_NAME (the `KIMI_MODEL_*`
        // family), not OPENAI_MODEL — see `agent_env_keys`.
        AgentType::KimiCode => {
            out.insert(
                "KIMI_MODEL_NAME".to_string(),
                trimmed_raw.map(str::to_string),
            );
        }
        // deepseek-acp's launcher reads DEEPSEEK_ACP_MODEL (`readEnv`) and
        // nothing else; leaving this on the OPENAI_MODEL fallback would apply
        // a bound provider's URL and key while silently dropping its model.
        AgentType::DeepSeek => {
            out.insert(
                "DEEPSEEK_ACP_MODEL".to_string(),
                trimmed_raw.map(str::to_string),
            );
        }
        AgentType::Codex => {
            // The provider stores a structured model config (JSON) or a legacy
            // plain slug; OPENAI_MODEL is the default slug either way.
            let slug = crate::acp::codex_model_catalog::default_slug_for_env(
                &crate::acp::codex_model_catalog::parse_model_config(trimmed_raw),
            );
            out.insert("OPENAI_MODEL".to_string(), slug);
        }
        _ => {
            out.insert("OPENAI_MODEL".to_string(), trimmed_raw.map(str::to_string));
        }
    }
    out
}

/// Action to apply to the Codex `config.toml` root `model` key.
pub(crate) enum CodexModelAction {
    /// Not a Codex agent — leave the toml untouched.
    NoOp,
    /// Set the `model` key to this value.
    Set(String),
    /// Remove the `model` key.
    Clear,
}

pub(crate) fn provider_codex_model_action(
    agent_type: AgentType,
    raw: Option<&str>,
) -> CodexModelAction {
    if agent_type != AgentType::Codex {
        return CodexModelAction::NoOp;
    }
    // Structured config (JSON) or legacy plain slug → root `model` = default slug.
    match crate::acp::codex_model_catalog::default_slug_for_env(
        &crate::acp::codex_model_catalog::parse_model_config(raw),
    ) {
        Some(slug) => CodexModelAction::Set(slug),
        None => CodexModelAction::Clear,
    }
}

/// Update on-disk config files for a single agent when model provider credentials change.
/// Uses `agent_env_keys` to determine the correct env var names per agent type.
///
/// For `model_env`: entries with `Some(value)` are written; entries with `None`
/// are explicitly cleared (overwritten with empty string in the env-patch, so
/// `persist_agent_local_config_json` removes them).
fn cascade_update_agent_config(
    agent_type: AgentType,
    api_url: &str,
    api_key: &str,
    model_env: &BTreeMap<String, Option<String>>,
) -> Result<(), AcpError> {
    if keeps_own_providers(agent_type) {
        return Ok(());
    }
    let (url_key, key_key, _) = agent_env_keys(agent_type);
    match agent_type {
        AgentType::ClaudeCode => {
            // Write into config.env (not root-level). For model entries, use
            // JSON-null for "clear" — `merge_json_values` interprets null as
            // "remove this key".
            let mut env = serde_json::Map::new();
            env.insert(
                url_key.to_string(),
                serde_json::Value::String(api_url.to_string()),
            );
            env.insert(
                key_key.to_string(),
                serde_json::Value::String(api_key.to_string()),
            );
            for (k, v) in model_env {
                let value = match v {
                    Some(s) => serde_json::Value::String(s.clone()),
                    None => serde_json::Value::Null,
                };
                env.insert(k.clone(), value);
            }
            let patch = serde_json::json!({ "env": env });
            let patch_str =
                serde_json::to_string(&patch).map_err(|e| AcpError::protocol(e.to_string()))?;
            persist_agent_local_config_json(agent_type, Some(&patch_str))?;
        }
        AgentType::Cursor => {
            // Cursor authenticates via `cursor-agent login` or CURSOR_API_KEY
            // against Cursor's own backend; there is no third-party
            // model-provider endpoint to cascade into.
        }
        AgentType::Codex => {
            // codex's files belong to the commit coordinator, which the
            // caller runs with the provider's new row
            // (`codex_catalog::commit_user_change`).
        }
        AgentType::OpenCode => {
            // Unreachable: OpenCode keeps its own providers (`keeps_own_providers`).
        }
        AgentType::KimiCode => {
            // Kimi Code authenticates via the `KIMI_MODEL_*` env family
            // (KIMI_MODEL_API_KEY / KIMI_MODEL_BASE_URL / KIMI_MODEL_NAME)
            // managed by its dedicated settings panel through `acpUpdateAgentEnv`;
            // it does not participate in the model-provider credential cascade.
        }
        AgentType::Grok => {
            // Grok authenticates via `XAI_API_KEY` (or an interactive
            // `grok login` session stored in ~/.grok/auth.json), injected as a
            // runtime env var through the generic agent settings panel
            // (`acpUpdateAgentEnv`); it does not write provider creds into
            // ~/.grok/config.toml and does not participate in the cascade.
        }
        AgentType::DeepSeek => {
            // deepseek-acp authenticates via `DEEPSEEK_API_KEY` (or
            // `~/.dsh/.credentials.yaml`, which Heph Work never writes), injected
            // as a runtime env var through the generic agent settings panel;
            // it has no heph-work-managed config file and does not participate in
            // the model-provider credential cascade.
        }
        AgentType::Antigravity => {
            // Antigravity only ever talks to Google's own endpoints (CCPA for
            // the consumer path, BAIC for Gemini Enterprise, the Gemini
            // Developer API for a raw key), none of which accepts a custom
            // base URL — so it stays off the model-provider credential
            // cascade. Its credentials come from the auth method the settings
            // panel recorded, which the launch path projects into the process
            // env (see `apply_antigravity_env_policy`) and, where needed, into
            // a handshake `authenticate`, so there is nothing here to
            // reconcile either.
        }
        AgentType::ZCode | AgentType::MiniMaxCode => {
            // Authentication and providers belong to the official agent runtime.
        }
        AgentType::Custom(_) => {
            // Custom agents are deliberately configuration-free: Heph Work writes
            // no config file for them and they are excluded from the
            // model-provider surface, so there is nothing to cascade. Whatever
            // credentials they need go through the generic launch-env panel.
        }
    }
    Ok(())
}

/// Cascade model provider changes (credentials + model) to all dependent agent settings
/// and config files.
pub(crate) async fn cascade_update_model_provider(
    db: &AppDatabase,
    provider_id: i32,
    new_api_url: &str,
    new_api_key: &str,
    new_model: Option<&str>,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let dependents = agent_setting_service::find_by_model_provider_id(&db.conn, provider_id)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let mut codex_error = None;
    for setting in &dependents {
        let agent_type: AgentType = match serde_json::from_str(&setting.agent_type) {
            Ok(at) => at,
            Err(_) => continue,
        };

        if keeps_own_providers(agent_type) {
            continue;
        }

        // 1. Update env_json in database (uses agent_env_keys for consistent key names)
        let (url_key, key_key, _) = agent_env_keys(agent_type);
        let mut env_map: BTreeMap<String, String> = setting
            .env_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();

        if !new_api_url.trim().is_empty() {
            env_map.insert(url_key.to_string(), new_api_url.to_string());
        }
        if !new_api_key.trim().is_empty() {
            env_map.insert(key_key.to_string(), new_api_key.to_string());
        }

        let model_env = parse_provider_model(agent_type, new_model);
        for (k, v) in &model_env {
            match v {
                Some(value) => {
                    env_map.insert(k.clone(), value.clone());
                }
                None => {
                    env_map.remove(k);
                }
            }
        }

        let patch = agent_setting_service::AgentSettingsUpdate {
            enabled: setting.enabled,
            env_json: serialize_env_map(&env_map)?,
            model_provider_id: setting.model_provider_id,
        };
        agent_setting_service::update(&db.conn, agent_type, patch)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;

        // 2. Update on-disk config files. Codex's go through the commit
        // coordinator, which reads the provider's new row (and fetches its
        // list when that is the source); its failure is reported, after the
        // other agents are done.
        if agent_type == AgentType::Codex {
            let change = crate::commands::codex_catalog::CodexUserChange::reapply(
                crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            );
            if let Err(e) = crate::commands::codex_catalog::commit_user_change(db, &change).await {
                codex_error = Some(e);
            }
        } else if let Err(e) =
            cascade_update_agent_config(agent_type, new_api_url, new_api_key, &model_env)
        {
            tracing::warn!(
                "[ModelProvider] cascade_update_agent_config({agent_type}) failed: {e}, skipping config update"
            );
        }

        emit_acp_agents_updated(emitter, "env_updated", Some(agent_type));
    }
    match codex_error {
        Some(e) => Err(crate::commands::codex_catalog::to_acp_error(e)),
        None => Ok(()),
    }
}

pub async fn acp_preflight_core(
    db: &AppDatabase,
    agent_type: AgentType,
    force_refresh: Option<bool>,
) -> Result<PreflightResult, AcpError> {
    if force_refresh.unwrap_or(false) {
        preflight::clear_npm_env_cache();
    }
    let runtime_env = if agent_type == AgentType::ZCode {
        agent_setting_service::get_by_agent_type(&db.conn, agent_type)
            .await
            .map_err(|error| AcpError::protocol(error.to_string()))?
            .and_then(|setting| setting.env_json)
            .and_then(|value| serde_json::from_str::<BTreeMap<String, String>>(&value).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    Ok(preflight::run_preflight_with_env(agent_type, &runtime_env).await)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn acp_preflight(
    db: State<'_, AppDatabase>,
    agent_type: AgentType,
    force_refresh: Option<bool>,
) -> Result<PreflightResult, AcpError> {
    acp_preflight_core(&db, agent_type, force_refresh).await
}

/// Resolve the full runtime env every ACP spawn should receive — settings
/// override, model provider credentials, git credential helper, OpenClaw
/// reset flag. Returns `AcpError::protocol("...disabled in settings")` when
/// the user has disabled the agent.
///
/// This is the **single source of truth** for "what env does an agent
/// process see". Three call sites depend on it:
///
///   1. `acp_connect` — the user-initiated session entry point.
///   2. `ConnectionManagerSpawner::spawn` — used by the delegation broker
///      to spawn subagents. Before this helper existed, delegation passed
///      `BTreeMap::new()`, silently bypassing settings/credentials and
///      letting disabled agents still be invoked through delegation.
///   3. `probe_agent_options` — the live settings-page probe. Must match
///      delegation's env exactly so what the user sees in the panel is
///      what `delegate_to_agent` will actually receive.
///
/// Diverging any of these from the others reintroduces the
/// "[UI shows options] != [delegation gets options]" inconsistency that
/// the multi-agent settings panel was designed to prevent.
pub(crate) async fn build_session_runtime_env(
    db: &AppDatabase,
    agent_type: AgentType,
    session_id: Option<&str>,
    data_dir: &Path,
) -> Result<BTreeMap<String, String>, AcpError> {
    build_runtime_env_for_agent(db, agent_type, session_id, data_dir, false).await
}

/// Build the launch environment for a session or an agent settings probe.
pub(crate) async fn build_runtime_env_for_agent(
    db: &AppDatabase,
    agent_type: AgentType,
    _session_id: Option<&str>,
    data_dir: &Path,
    allow_disabled: bool,
) -> Result<BTreeMap<String, String>, AcpError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let disabled = setting
        .as_ref()
        .map(|model| !model.enabled)
        .unwrap_or(false);
    if disabled && !allow_disabled {
        return Err(AcpError::protocol(format!(
            "{agent_type} is disabled in settings"
        )));
    }

    let local_config_json = load_agent_local_config_json(agent_type);
    let mut runtime_env =
        build_runtime_env_from_setting(agent_type, setting.as_ref(), local_config_json.as_deref());
    apply_model_provider_env(agent_type, setting.as_ref(), &mut runtime_env, &db.conn).await;
    if agent_type == AgentType::ClaudeCode {
        apply_claude_model_picker_env(setting.as_ref(), &mut runtime_env, &db.conn).await;
    }

    // codex resume no longer needs a `MODEL_PROVIDER` pin: codex-acp 1.0.1
    // (#224) resolves the resumed provider from `~/.codex/config.toml` via
    // `config/read`, matching new sessions (which pass `null` so codex reads the
    // config's own `model_provider`). The 1.0.0 workaround that injected
    // `MODEL_PROVIDER` to stop resumed sessions falling back to "openai" is now
    // redundant and was removed.

    if let Some(cred_env) = crate::commands::terminal::prepare_credential_env(data_dir) {
        for (key, value) in cred_env {
            runtime_env.insert(key, value);
        }
    }


    Ok(runtime_env)
}

/// Fingerprint the effective config a spawned agent process is locked to: the
/// resolved `runtime_env` plus the raw content
/// of the agent's native config file(s). Both surfaces only take effect at
/// process start, so a change to either is exactly what "this running session is
/// stale" means. The digest is process-local — never persisted, never sent on
/// the wire (only the resulting `stale` bool reaches the frontend) — so a
/// non-cryptographic hash would do; SHA-256 keeps it deterministic and matches
/// the rest of the codebase.
pub(crate) fn fingerprint_config(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    // BTreeMap iterates in sorted key order → deterministic across calls.
    for (k, v) in runtime_env {
        hasher.update(k.as_bytes());
        hasher.update([0u8]);
        hasher.update(v.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(b"\x01native\x01");
    if let Some(native) = load_agent_local_config_json(agent_type) {
        hasher.update(native.as_bytes());
    }
    // OpenCode 2 reads provider credentials from its database when a process
    // starts, and a running `opencode acp` never sees one changed after that.
    // Heph Work changes them only through its settings (see
    // `commands::opencode_credentials`), which bumps this counter, so a
    // session started before a change reads as restart-required.
    if agent_type == AgentType::OpenCode {
        hasher.update(b"\x01opencode_credentials\x01");
        hasher.update(
            crate::commands::opencode_credentials::credential_epoch().to_le_bytes(),
        );
    }
    // Grok's native config (~/.grok/config.toml) is not exposed via
    // `agent_local_config_path` — it's edited through the Grok settings panel
    // (model default, reasoning effort, mcp servers, …). Fold it into the
    // fingerprint explicitly so those edits mark running Grok sessions
    // restart-required; otherwise `refresh_config_staleness` would never see the
    // change.
    if agent_type == AgentType::Grok {
        hasher.update(b"\x01grok_toml\x01");
        if let Some(toml) = load_grok_config_toml_raw() {
            hasher.update(toml.as_bytes());
        }
    }
    // Same for Cursor's ~/.cursor/cli-config.json: permission rules and
    // sandbox settings are read at process start, so panel edits must mark
    // running Cursor sessions restart-required. (The Run Everything
    // permission mode is a launch flag sourced from env_json, which the
    // env loop above already hashed.)
    if agent_type == AgentType::Cursor {
        hasher.update(b"\x01cursor_cli_config\x01");
        if let Some(json) = load_cursor_cli_config_raw() {
            hasher.update(json.as_bytes());
        }
    }
    format!("{:x}", hasher.finalize())
}

/// Recompute the canonical config fingerprint for `agent_type` from current
/// settings (DB + native config files), independent of any running session.
/// The result is comparable to the fingerprint generated at spawn time. Propagates the
/// agent's "disabled in settings" error verbatim.
pub(crate) async fn compute_session_config_fingerprint(
    db: &AppDatabase,
    agent_type: AgentType,
    data_dir: &Path,
) -> Result<String, AcpError> {
    let runtime_env = build_session_runtime_env(db, agent_type, None, data_dir).await?;
    Ok(fingerprint_config(agent_type, &runtime_env))
}

/// After a settings save, recompute the effective config fingerprint for each of
/// `agent_types` and tell every running connection of those agents whether it
/// has drifted onto stale (launch-time) config. Best-effort: an agent whose
/// fingerprint can't be recomputed (e.g. it was just disabled) is skipped, not
/// fatal. Returns the number of running connections currently on stale config
/// across the affected agents — for the settings-side "N sessions need restart"
/// toast.
pub(crate) async fn refresh_config_staleness(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    agent_types: &[AgentType],
    kind: ConfigStaleKind,
) -> usize {
    let mut fresh: HashMap<AgentType, String> = HashMap::new();
    for &agent_type in agent_types {
        if fresh.contains_key(&agent_type) {
            continue;
        }
        if let Ok(fp) = compute_session_config_fingerprint(db, agent_type, data_dir).await {
            fresh.insert(agent_type, fp);
        }
    }
    if fresh.is_empty() {
        return 0;
    }
    manager.refresh_connection_staleness(&fresh, kind).await
}

/// `acp_update_agent_env_core` followed by a staleness refresh. Shared by the
/// Tauri command and the web handler so both report how many running sessions
/// the save left on stale config. Returns that count.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_update_agent_env_and_refresh(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    model_provider_id: Option<i32>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_env_core(agent_type, enabled, env, model_provider_id, db, emitter).await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

/// `acp_update_agent_preferences_core` followed by a staleness refresh. Shared
/// by the Tauri command and the web handler; returns the count of running
/// sessions left on stale config.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_update_agent_preferences_and_refresh(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_preferences_core(
        agent_type,
        enabled,
        env,
        config_json,
        codex_auth_json,
        codex_config_toml,
        db,
        emitter,
    )
    .await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

/// What a connect replays on the session, and which conversation row the
/// connection is bound to for persisting its selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectSelection {
    pub mode_id: Option<String>,
    pub config_values: BTreeMap<String, String>,
    /// The conversation row resolved for this connect; `None` for a draft.
    pub row_id: Option<i32>,
    /// The row's pending composer mode, restored onto the connection.
    pub composer_mode_id: Option<String>,
}

/// Resolve the selection a connect replays (spacering-net/codeg#1179).
///
/// The row is `conversation_id` when it is live and runs `agent_type`, else —
/// given `session_id` — the live row holding `(session_id, agent_type)`.
///
/// - Row with a stored selection → ONLY that is replayed; the client's
///   new-conversation default never reaches an existing conversation, and an
///   option the snapshot lacks is left to the resumed agent.
/// - Row without one (legacy NULL / unparsable) → once, then frozen by the
///   persister: a to-do task's CURRENT conversation whose task names the
///   row's agent replays the task's tuple; any other task row (agent differs)
///   or an automation run's row replays nothing (the resumed agent's own
///   selection gets frozen); only an ordinary conversation takes the client's
///   default.
/// - No row (draft) → the client's default.
///
/// The row, the task binding and the automation-run link are read in ONE read
/// transaction under the persister lock, so it never mixes a pre-relink NULL
/// selection with a post-relink "no owner" and never reads mid-write.
pub async fn resolve_connect_selection(
    db: &sea_orm::DatabaseConnection,
    manager: &ConnectionManager,
    agent_type: AgentType,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> ConnectSelection {
    let client = ConnectSelection {
        mode_id: client_mode_id,
        config_values: client_config_values,
        row_id: None,
        composer_mode_id: None,
    };
    let _guard = manager.selection.lock().await;
    match resolve_connect_selection_tx(db, agent_type, conversation_id, session_id, &client).await
    {
        Ok(sel) => sel,
        Err(e) => {
            tracing::warn!("[ACP] resolve_connect_selection failed, using the client's: {e}");
            client
        }
    }
}

async fn resolve_connect_selection_tx(
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    conversation_id: Option<i32>,
    session_id: Option<&str>,
    client: &ConnectSelection,
) -> Result<ConnectSelection, crate::db::error::DbError> {
    use crate::db::entities::{automation_run, conversation, work_task};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, TransactionTrait};

    let agent_str = serde_json::to_value(agent_type)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let txn = db.begin().await?;
    let mut row = match conversation_id.filter(|id| *id > 0) {
        Some(id) => conversation::Entity::find_by_id(id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&txn)
            .await?
            .filter(|r| r.agent_type == agent_str),
        None => None,
    };
    if row.is_none() {
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            row = conversation::Entity::find()
                .filter(conversation::Column::ExternalId.eq(sid))
                .filter(conversation::Column::AgentType.eq(agent_str.clone()))
                .filter(conversation::Column::DeletedAt.is_null())
                .one(&txn)
                .await?;
        }
    }
    let Some(row) = row else {
        txn.commit().await?;
        return Ok(client.clone());
    };
    if let Some(stored) =
        crate::models::ConversationSelection::parse(row.selector_state.as_deref())
    {
        txn.commit().await?;
        return Ok(ConnectSelection {
            mode_id: stored.mode_id,
            config_values: stored.config_values,
            row_id: Some(row.id),
            composer_mode_id: stored.composer_mode_id,
        });
    }
    // Legacy row: no selection recorded yet.
    let task = work_task::Entity::find()
        .filter(work_task::Column::ConversationId.eq(row.id))
        .one(&txn)
        .await?;
    let selection = if let Some(task) = task {
        let cfg: crate::models::WorkTaskConfig =
            serde_json::from_str(&task.config).unwrap_or_default();
        let (agent, mode, values) =
            crate::db::service::work_task_service::resolve_agent_config(&txn, task.folder_id, &cfg)
                .await?;
        if agent.as_deref() == Some(agent_str.as_str()) {
            ConnectSelection {
                mode_id: mode,
                config_values: values,
                row_id: Some(row.id),
                composer_mode_id: None,
            }
        } else {
            ConnectSelection {
                row_id: Some(row.id),
                ..Default::default()
            }
        }
    } else {
        let automation = automation_run::Entity::find()
            .filter(automation_run::Column::ConversationId.eq(row.id))
            .one(&txn)
            .await?;
        if automation.is_some() {
            ConnectSelection {
                row_id: Some(row.id),
                ..Default::default()
            }
        } else {
            ConnectSelection {
                row_id: Some(row.id),
                ..client.clone()
            }
        }
    };
    txn.commit().await?;
    Ok(selection)
}

/// [`resolve_connect_selection`] + spawn + bind: the connect path every
/// user-facing entry point (Tauri, web, chat channel) shares.
///
/// A connection that ended before it could be bound — a resume the agent
/// refused during its handshake, or a session it lost — is reported like a
/// closed one (`ConnectionNotFound`): the web client's attach and the chat
/// channel's routing need a live connection, and have no other way to learn
/// it is gone. The desktop app reads such an ending from the connection's own
/// events instead (see [`spawn_and_bind_conversation_selection`]).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_with_conversation_selection(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    working_dir: Option<String>,
    session_id: Option<String>,
    runtime_env: BTreeMap<String, String>,
    owner_window_label: String,
    emitter: EventEmitter,
    conversation_id: Option<i32>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> Result<String, AcpError> {
    let spawned = spawn_and_bind_conversation_selection(
        manager,
        db,
        agent_type,
        working_dir,
        session_id,
        runtime_env,
        owner_window_label,
        emitter,
        conversation_id,
        client_mode_id,
        client_config_values,
    )
    .await?;
    spawned.bound?;
    Ok(spawned.connection_id)
}

/// A spawned connection, and whether binding it to its conversation's row
/// worked (`Err` only when the connection had already ended).
pub(crate) struct SpawnedConversationConnection {
    pub connection_id: String,
    pub bound: Result<(), AcpError>,
}

/// [`spawn_with_conversation_selection`] that hands the connection back even
/// when it ended before the bind, saying so in `bound`.
///
/// For the desktop app's `acp_connect`: its client buffers every event of a
/// connection it has not routed yet and replays them once it has the id, so a
/// resume that ended during its handshake still shows why — the error with its
/// code, or `SessionLoadFailed` and its banner (a codex session another
/// process holds is `session_busy`, with Reload). Refusing the id instead
/// showed every such ending as a bare "connection not found".
#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_and_bind_conversation_selection(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    working_dir: Option<String>,
    session_id: Option<String>,
    runtime_env: BTreeMap<String, String>,
    owner_window_label: String,
    emitter: EventEmitter,
    conversation_id: Option<i32>,
    client_mode_id: Option<String>,
    client_config_values: BTreeMap<String, String>,
) -> Result<SpawnedConversationConnection, AcpError> {
    if let Some(id) = conversation_id.filter(|id| *id > 0) {
        use crate::db::entities::conversation;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

        let row = conversation::Entity::find_by_id(id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(db)
            .await
            .map_err(|error| AcpError::protocol(error.to_string()))?;
        if let Some(row) = row {
            if AgentType::from_wire(&row.agent_type).is_none() {
                return Err(AcpError::protocol(format!(
                    "Conversation {id} uses unsupported agent {}",
                    row.agent_type
                )));
            }
        }
    }
    let selection = resolve_connect_selection(
        db,
        manager,
        agent_type,
        conversation_id,
        session_id.as_deref(),
        client_mode_id,
        client_config_values,
    )
    .await;
    let connection_id = manager
        .spawn_agent(
            agent_type,
            working_dir,
            session_id,
            runtime_env,
            owner_window_label,
            emitter,
            selection.mode_id.clone(),
            selection.config_values.clone(),
        )
        .await?;
    // Before returning, so a setter right after connect finds the binding.
    let bound = match selection.row_id {
        Some(row_id) => {
            manager
                .bind_selection_conversation(&connection_id, row_id, selection.composer_mode_id)
                .await
        }
        None => Ok(()),
    };
    Ok(SpawnedConversationConnection {
        connection_id,
        bound,
    })
}

#[cfg(test)]
mod connect_selection_tests {
    use super::*;
    use crate::db::service::conversation_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use crate::models::ConversationSelection;

    fn client() -> (Option<String>, BTreeMap<String, String>) {
        let mut v = BTreeMap::new();
        v.insert("model".to_string(), "default-model".to_string());
        v.insert("effort".to_string(), "high".to_string());
        (Some("default-mode".to_string()), v)
    }

    #[tokio::test]
    async fn a_stored_selection_is_replayed_alone() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/heph-work-1179-connect").await;
        let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .unwrap();
        let mut values = BTreeMap::new();
        values.insert("model".to_string(), "picked".to_string());
        conversation_service::set_selector_state(
            &db.conn,
            conv.id,
            &ConversationSelection {
                mode_id: None,
                composer_mode_id: Some("plan".into()),
                config_values: values.clone(),
            },
        )
        .await
        .unwrap();
        let manager = ConnectionManager::new();
        let (mode, vals) = client();
        let sel = resolve_connect_selection(
            &db.conn,
            &manager,
            AgentType::Codex,
            Some(conv.id),
            None,
            mode,
            vals,
        )
        .await;
        // Neither the default's mode nor its extra option leaks in.
        assert_eq!(sel.mode_id, None);
        assert_eq!(sel.config_values, values);
        assert_eq!(sel.row_id, Some(conv.id));
        assert_eq!(sel.composer_mode_id.as_deref(), Some("plan"));
    }

    #[tokio::test]
    async fn drafts_legacy_rows_and_other_agents_fall_back_as_specified() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/heph-work-1179-connect-legacy").await;
        let conv = conversation_service::create(&db.conn, folder, AgentType::Codex, None, None)
            .await
            .unwrap();
        let manager = ConnectionManager::new();
        let (mode, vals) = client();

        // Legacy ordinary row → the client's default, bound to the row.
        let sel = resolve_connect_selection(
            &db.conn,
            &manager,
            AgentType::Codex,
            Some(conv.id),
            None,
            mode.clone(),
            vals.clone(),
        )
        .await;
        assert_eq!(sel.mode_id, mode);
        assert_eq!(sel.config_values, vals);
        assert_eq!(sel.row_id, Some(conv.id));

        // Another agent / unknown row → treated as a draft.
        let sel = resolve_connect_selection(
            &db.conn,
            &manager,
            AgentType::ClaudeCode,
            Some(conv.id),
            None,
            mode.clone(),
            vals.clone(),
        )
        .await;
        assert_eq!(sel.row_id, None);
        assert_eq!(sel.config_values, vals);

        // A legacy task conversation whose task names another agent → nothing.
        let task = crate::db::service::work_task_service::create(
            &db.conn,
            crate::models::WorkTaskDraft {
                folder_id: folder,
                title: "t".into(),
                config: serde_json::json!({
                    "display_text": "x",
                    "prompt_blocks": [{ "type": "text", "text": "x" }],
                    "agent_type": "claude_code",
                }),
            },
        )
        .await
        .unwrap();
        {
            use crate::db::entities::work_task;
            use sea_orm::sea_query::Expr;
            use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
            work_task::Entity::update_many()
                .col_expr(work_task::Column::ConversationId, Expr::value(Some(conv.id)))
                .filter(work_task::Column::Id.eq(task.id))
                .exec(&db.conn)
                .await
                .unwrap();
        }
        let sel = resolve_connect_selection(
            &db.conn,
            &manager,
            AgentType::Codex,
            Some(conv.id),
            None,
            mode,
            vals,
        )
        .await;
        assert_eq!(sel.row_id, Some(conv.id));
        assert_eq!(sel.mode_id, None);
        assert!(sel.config_values.is_empty());
    }
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_connect(
    agent_type: AgentType,
    working_dir: Option<String>,
    session_id: Option<String>,
    preferred_mode_id: Option<String>,
    preferred_config_values: Option<BTreeMap<String, String>>,
    conversation_id: Option<i32>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<String, AcpError> {
    // Resolve through the effective data dir so a custom `HEPH_WORK_DATA_DIR`
    // reaches the credential helper script the agent's git subprocess
    // will execute. `acp_connect` may be called before the app data dir
    // exists on disk (first launch); fall back to a sentinel that the
    // credential helper treats as "no credentials configured".
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let runtime_env =
        build_session_runtime_env(&db, agent_type, session_id.as_deref(), &app_data_dir).await?;

    // Guard: the session page must never trigger a download or install.
    // If the agent isn't ready, return SdkNotInstalled here so the frontend
    // can prompt the user to install it from Agent Settings.
    verify_agent_installed(agent_type).await?;

    let emitter = EventEmitter::from_app(&app_handle);
    let spawned = spawn_and_bind_conversation_selection(
        &manager,
        &db.conn,
        agent_type,
        working_dir,
        session_id,
        runtime_env,
        window.label().to_string(),
        emitter,
        conversation_id,
        preferred_mode_id,
        preferred_config_values.unwrap_or_default(),
    )
    .await?;
    if let Err(e) = spawned.bound {
        // Ended during its handshake: the webview replays the connection's
        // buffered events once it routes this id, which say why.
        tracing::info!(
            "[ACP] connection {} ended before its conversation could be bound: {e}",
            spawned.connection_id
        );
    }
    Ok(spawned.connection_id)
}

/// Record the composer's pending mode pick on a connection (never sent to the
/// agent; the tab applies it at its next send). `initial` = a draft's
/// one-time hand-over at its first send. Returns whether it applied.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_composer_mode(
    connection_id: String,
    mode_id: Option<String>,
    initial: Option<bool>,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    manager
        .set_composer_mode(&connection_id, mode_id, initial.unwrap_or(false))
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_prompt(
    connection_id: String,
    blocks: Vec<PromptInputBlock>,
    folder_id: Option<i32>,
    conversation_id: Option<i32>,
    client_message_id: Option<String>,
    // An edited message: cut the session back to just before the message it
    // replaces, in the same step (see `crate::acp::rewind`).
    rewind: Option<crate::acp::rewind::RewindTarget>,
    db: State<'_, crate::db::AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    match rewind {
        Some(rewind) => {
            manager
                .send_prompt_linked_rewinding(
                    &db,
                    &connection_id,
                    blocks,
                    folder_id,
                    conversation_id,
                    client_message_id,
                    rewind,
                )
                .await?
        }
        None => {
            manager
                .send_prompt_linked_with_message_id(
                    &db,
                    &connection_id,
                    blocks,
                    folder_id,
                    conversation_id,
                    None,
                    client_message_id,
                )
                .await?
        }
    };
    // A person typed this in a Heph Work window: a dispatch they write in is
    // theirs from now on.
    crate::personal_agent::note_owner_prompt(&connection_id, conversation_id);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_mode(
    connection_id: String,
    mode_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager.set_mode(&connection_id, mode_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_set_config_option(
    connection_id: String,
    config_id: String,
    value_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .set_config_option(&connection_id, config_id, value_id)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_goal_control(
    connection_id: String,
    action: crate::acp::connection::GoalControlAction,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .goal_control(&db.conn, &connection_id, action)
        .await
}

/// Spawn a transient ACP connection for `agent_type` with a silent emitter,
/// read whatever `SessionConfigOptions` / `SessionModes` the agent advertises,
/// and tear it down. The returned snapshot drives the delegation-settings UI
/// so the user picks from the exact option set the agent will accept when
/// heph-work-mcp later spawns a subagent.
///
/// Does NOT touch the chat-side `selectorsCache`, `localStorage` preferences,
/// or any active connection state — see `ConnectionManager::probe_agent_options`
/// for the isolation guarantees.
pub async fn acp_describe_agent_options_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    agent_type: AgentType,
    working_dir: Option<String>,
    preferred_config_values: BTreeMap<String, String>,
) -> Result<crate::acp::types::AgentOptionsSnapshot, AcpError> {
    verify_agent_installed(agent_type).await?;
    // Build the same runtime env delegation/acp_connect would build so
    // probe sees exactly what `delegate_to_agent` will see at runtime.
    // Without this, the settings UI could show options that the agent
    // never advertises in production (settings override an API URL,
    // model_provider injects a different model list, etc.).
    let runtime_env = build_session_runtime_env(db, agent_type, None, data_dir).await?;
    manager
        .probe_agent_options(
            agent_type,
            working_dir,
            runtime_env,
            preferred_config_values,
        )
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_describe_agent_options(
    agent_type: AgentType,
    working_dir: Option<String>,
    // Config selections to apply on the probe session before reading the
    // snapshot — callers pass the model so per-model option lists match.
    config_values: Option<BTreeMap<String, String>>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
) -> Result<crate::acp::types::AgentOptionsSnapshot, AcpError> {
    let app_data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."));
    acp_describe_agent_options_core(
        &manager,
        &db,
        &app_data_dir,
        agent_type,
        working_dir,
        config_values.unwrap_or_default(),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cancel(
    connection_id: String,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    // A personal agent's handed-out work: the owner stopping it (D2),
    // through to its end even if this call is dropped.
    let conn = connection_id.clone();
    let stopped = crate::commands::personal_agent::on_own_task(async move {
        crate::personal_agent::stop::note_owner_cancel(&conn)
            .await
            .map_err(crate::app_error::AppCommandError::task_execution_failed)
    })
    .await
    .map_err(|e| AcpError::protocol(e.message))?;
    if stopped {
        return Ok(());
    }
    manager.cancel(&db.conn, &connection_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_fork(
    connection_id: String,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    // "Fork from here": the rendered turn to fork at. `None` = fork at the
    // tail, the composer's fork-send behaviour.
    fork_from_turn_id: Option<String>,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<ForkResultInfo, AcpError> {
    manager
        .fork_session(
            &db,
            &connection_id,
            conversation_id,
            folder_id,
            fork_from_turn_id,
        )
        .await
}

/// Stop one AIR async task. `Ok(false)` = the adapter declined (unknown,
/// already terminal, or a stop already in flight) — a real answer, not a
/// failure.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_stop_async_task(
    connection_id: String,
    task_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    manager.stop_async_task(&connection_id, &task_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_respond_permission(
    connection_id: String,
    request_id: String,
    option_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .respond_permission(&connection_id, &request_id, &option_id)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_answer_question(
    connection_id: String,
    question_id: String,
    answer: crate::acp::question::QuestionAnswer,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .answer_question(&connection_id, &question_id, answer)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_answer_plan_approval(
    connection_id: String,
    approval_id: String,
    answer: crate::acp::plan_approval::PlanApprovalAnswer,
    manager: State<'_, ConnectionManager>,
) -> Result<(), AcpError> {
    manager
        .answer_plan_approval(&connection_id, &approval_id, answer)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_disconnect(
    connection_id: String,
    only_if_idle: Option<bool>,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<bool>, AcpError> {
    if only_if_idle == Some(true) {
        return manager
            .release_idle(&connection_id, chrono::Utc::now())
            .await
            .map(Some);
    }
    manager.disconnect(&connection_id).await.map(|()| None)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_touch_connection(
    connection_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<bool, AcpError> {
    Ok(manager.touch(&connection_id).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_connections(
    manager: State<'_, ConnectionManager>,
) -> Result<Vec<ConnectionInfo>, AcpError> {
    Ok(manager.list_connections().await)
}

pub(crate) async fn acp_get_session_snapshot_core(
    manager: &ConnectionManager,
    connection_id: &str,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    let Some(state) = manager.get_state(connection_id).await else {
        return Ok(None);
    };
    let snap = state.read().await.to_snapshot();
    Ok(Some(snap))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_session_snapshot(
    connection_id: String,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    acp_get_session_snapshot_core(&manager, &connection_id).await
}

pub(crate) async fn acp_get_session_snapshot_by_conversation_core(
    manager: &ConnectionManager,
    conversation_id: i32,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    let Some(conn_id) = manager
        .find_connection_by_conversation_id(conversation_id)
        .await
    else {
        return Ok(None);
    };
    acp_get_session_snapshot_core(manager, &conn_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_session_snapshot_by_conversation(
    conversation_id: i32,
    manager: State<'_, ConnectionManager>,
) -> Result<Option<crate::acp::LiveSessionSnapshot>, AcpError> {
    acp_get_session_snapshot_by_conversation_core(&manager, conversation_id).await
}

/// Discover the live connection (if any) another client is currently running
/// for this conversation, returning its id plus the current `event_seq`
/// (informational). The frontend calls this when opening a conversation: if
/// `Some`, it attaches to that connection as a viewer (cross-client live
/// streaming) instead of spawning a fresh agent; if `None`, no client is live
/// and it spawns/owns one.
///
/// Matches by `conversation_id` first, then falls back to `session_id`
/// (`external_id`). The fallback is load-bearing: a connection binds its
/// `conversation_id` only on the first prompt, so a historical conversation
/// opened by a second client BEFORE any prompt is sent would miss the
/// by-conversation lookup — and then `acp_connect` would reuse the live owner's
/// connection by `external_id` and the frontend would mis-tag it as a locally
/// owned connection, tearing it down (killing the real owner's agent) on tab
/// close. Discovering it here lets the second client attach as a viewer.
///
/// A conversation the user moved to another folder only discovers connections
/// launched in the folder it is in NOW: one still running in the folder it left
/// (a client that missed the move, or a turn that was in flight) is not
/// something to attach to — the next prompt there is refused anyway.
pub(crate) async fn acp_find_connection_for_conversation_core(
    manager: &ConnectionManager,
    db: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    session_id: Option<&str>,
    agent_type: AgentType,
) -> Result<Option<crate::acp::ConversationConnectionInfo>, AcpError> {
    let fence = manager.relocation_fence(db, conversation_id).await;
    let dir = fence.as_ref().map(|(_, path)| path.as_str());
    let connection_id = match manager
        .find_connection_by_conversation_id_in(conversation_id, dir)
        .await
    {
        Some(id) => id,
        // The `session_id` (external_id) fallback is matched WITH `agent_type`:
        // `external_id` is unique only per agent, so matching it alone could
        // attach a viewer to a different agent's connection sharing a session id.
        None => match session_id {
            Some(sid) if !sid.is_empty() => {
                match manager
                    .find_connection_by_external_id_in(sid, agent_type, dir)
                    .await
                {
                    Some(id) => id,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        },
    };
    // The connection may be GC'd between the lookup and the state read; treat a
    // missing state as "no live connection" rather than erroring.
    let Some(state) = manager.get_state(&connection_id).await else {
        return Ok(None);
    };
    let s = state.read().await;
    // Discovery means "a LIVE connection a viewer can attach to". Teardown
    // writes a terminal status onto the state BEFORE the cleanup hook removes
    // the map entry (see `acp/connection.rs`), and `find_connection_by_
    // conversation_id` only matches `conversation_id` — so without this guard
    // discovery can briefly hand back a connection that is going away, and the
    // viewer would attach to a dead stream. Treat terminal statuses as "no live
    // connection" (matching `find_connection_for_reuse`'s contract) so the
    // client reads the persisted detail instead.
    if matches!(
        s.status,
        ConnectionStatus::Disconnected | ConnectionStatus::Error
    ) {
        return Ok(None);
    }
    Ok(Some(crate::acp::ConversationConnectionInfo {
        connection_id,
        event_seq: s.event_seq,
    }))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_find_connection_for_conversation(
    conversation_id: i32,
    session_id: Option<String>,
    agent_type: AgentType,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
) -> Result<Option<crate::acp::ConversationConnectionInfo>, AcpError> {
    acp_find_connection_for_conversation_core(
        &manager,
        &db.conn,
        conversation_id,
        session_id.as_deref(),
        agent_type,
    )
    .await
}

pub(crate) async fn acp_get_agent_status_core(
    agent_type: AgentType,
    db: &AppDatabase,
) -> Result<crate::acp::types::AcpAgentStatus, AcpError> {
    let platform = registry::current_platform();
    let meta = registry::get_agent_meta(agent_type);
    let setting = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let (available, installed_version) = match &meta.distribution {
        registry::AgentDistribution::Npx { cmd, package, .. } => {
            let resolved = resolve_npx_command_for(agent_type, cmd).await;
            let mut version = resolved
                .as_ref()
                .and_then(|_| setting.as_ref().and_then(|m| m.installed_version.clone()));
            // An agent the user installed themselves (npm -g, bun, brew, …)
            // resolves but has no managed install record — probe the system
            // install so it reads as installed rather than demanding a
            // second, managed copy. Launch already prefers the PATH
            // resolution, so this only makes the UI agree with what runs.
            if version.is_none() {
                if let Some(bin) = &resolved {
                    version = system_probed_version(agent_type, bin, Some(package)).await;
                }
            }
            (true, version)
        }
        registry::AgentDistribution::Binary {
            platforms,
            cmd,
            dir_entry,
            ..
        } => {
            let mut detected = binary_cache::detect_installed_version(agent_type, cmd)
                .ok()
                .flatten();
            // A system install is launchable via the connect path's PATH
            // fallback, and the frontend gates connect on a non-null
            // installed_version — report the probed system version so such an
            // install isn't blocked as "not installed". Dir-tree agents
            // (Cursor) keep their dedicated probe; everyone else (custom or
            // built-in) goes through the per-agent probe cache.
            if detected.is_none() {
                if dir_entry.is_some() {
                    detected = system_dir_agent_version(cmd).await;
                } else if let Some(bin) = resolve_system_agent_binary_for(agent_type, cmd) {
                    detected = system_probed_version(agent_type, &bin, None).await;
                }
            }
            (platforms.iter().any(|p| p.platform == platform), detected)
        }
        registry::AgentDistribution::Uvx {
            cmd, system_cmd, ..
        } => {
            // Same story as npx: a CLI installed by the user (pipx, uv tool
            // install, …) is a real install (shared helper, launch-order
            // parity with `detect_local_version`).
            let version = uvx_displayed_version(agent_type, cmd, *system_cmd).await;
            (uvx_agent_launchable(*system_cmd), version)
        }
        // A system agent runs on every platform its vendor ships for; whether
        // THIS machine has it is `installed_version`, probed from the one
        // install there can be.
        registry::AgentDistribution::System { cmd, .. } => {
            let version = match resolve_system_agent_binary_for(agent_type, cmd) {
                Some(bin) => system_probed_version(agent_type, &bin, None).await,
                None => None,
            };
            (true, version)
        }
    };

    Ok(crate::acp::types::AcpAgentStatus {
        agent_type,
        available,
        enabled: setting.map(|m| m.enabled).unwrap_or(true),
        installed_version,
        is_acp_adapter: registry::acp_adapter_relation(agent_type).is_some(),
    })
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_get_agent_status(
    agent_type: AgentType,
    db: tauri::State<'_, AppDatabase>,
) -> Result<crate::acp::types::AcpAgentStatus, AcpError> {
    acp_get_agent_status_core(agent_type, &db).await
}

pub(crate) async fn acp_list_agents_core(db: &AppDatabase) -> Result<Vec<AcpAgentInfo>, AcpError> {
    let platform = registry::current_platform();
    let agent_types = registry::all_acp_agents();

    let defaults = agent_types
        .iter()
        .enumerate()
        .map(
            |(idx, agent_type)| agent_setting_service::AgentDefaultInput {
                agent_type: *agent_type,
                registry_id: registry::registry_id_for(*agent_type).to_string(),
                default_sort_order: idx as i32,
            },
        )
        .collect::<Vec<_>>();

    agent_setting_service::ensure_defaults(&db.conn, &defaults)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let settings_map = agent_setting_service::list_map_by_agent_type(&db.conn)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let mut agents = Vec::new();
    let mut npx_resolver = NpxCommandResolver::default();
    for (idx, agent_type) in agent_types.into_iter().enumerate() {
        let setting = settings_map.get(&agent_type);
        let meta = registry::get_agent_meta(agent_type);
        let (available, dist_type, local_installed_version) = match &meta.distribution {
            registry::AgentDistribution::Npx { cmd, package, .. } => {
                // Keep the list path bounded: each list request probes npm
                // global prefix at most once, then reuses the result across
                // all NPX agents in the loop.
                let resolved = npx_resolver.resolve_for_list(agent_type, cmd).await;
                let mut version = resolved
                    .as_ref()
                    .and_then(|_| setting.and_then(|m| m.installed_version.clone()));
                // Mirror the status path: an agent's own system install
                // counts as installed (per-agent cached probe).
                if version.is_none() {
                    if let Some(bin) = &resolved {
                        version = system_probed_version(agent_type, bin, Some(package)).await;
                    }
                }
                (true, "npx", version)
            }
            registry::AgentDistribution::Binary {
                platforms,
                cmd,
                dir_entry,
                ..
            } => {
                let mut detected = binary_cache::detect_installed_version(agent_type, cmd)
                    .ok()
                    .flatten();
                // Mirror the status path: a system install counts as installed
                // (cached probes — no per-list subprocess after the first
                // call). Without this, the list would also persist
                // `installed_version = None` over the detected value.
                if detected.is_none() {
                    if dir_entry.is_some() {
                        detected = system_dir_agent_version(cmd).await;
                    } else if let Some(bin) = resolve_system_agent_binary_for(agent_type, cmd) {
                        detected = system_probed_version(agent_type, &bin, None).await;
                    }
                }
                (
                    platforms.iter().any(|p| p.platform == platform),
                    "binary",
                    detected,
                )
            }
            registry::AgentDistribution::Uvx {
                cmd, system_cmd, ..
            } => {
                // Mirror the status path (shared helper, launch-order parity).
                let version = uvx_displayed_version(agent_type, cmd, *system_cmd).await;
                (uvx_agent_launchable(*system_cmd), "uvx", version)
            }
            // Mirror the status path.
            registry::AgentDistribution::System { cmd, .. } => {
                let version = match resolve_system_agent_binary_for(agent_type, cmd) {
                    Some(bin) => system_probed_version(agent_type, &bin, None).await,
                    None => None,
                };
                (true, "system", version)
            }
        };

        let mut env = setting
            .and_then(|m| m.env_json.as_deref())
            .and_then(|s| serde_json::from_str::<BTreeMap<String, String>>(s).ok())
            .unwrap_or_default();
        let local_config_json = load_agent_local_config_json(agent_type);
        // Not for OpenCode, whose local config is its own file (see
        // `build_runtime_env_from_setting`).
        if let Some(raw_local_config) = local_config_json
            .as_deref()
            .filter(|_| agent_type != AgentType::OpenCode)
        {
            if let Ok(local_cfg) = serde_json::from_str::<AgentRuntimeConfig>(raw_local_config) {
                for (key, value) in local_cfg.env {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    env.insert(key, trimmed.to_string());
                }
                if agent_type != AgentType::MiniMaxCode {
                    let (api_base_url_key, api_key_key, model_key) = agent_env_keys(agent_type);
                    if let Some(value) = trim_non_empty(local_cfg.api_base_url) {
                        env.insert(api_base_url_key.to_string(), value);
                    }
                    if let Some(value) = trim_non_empty(local_cfg.api_key) {
                        env.insert(api_key_key.to_string(), value);
                    }
                    if agent_type != AgentType::ClaudeCode {
                        if let Some(value) = trim_non_empty(local_cfg.model) {
                            env.insert(model_key.to_string(), value);
                        }
                    }
                }
            }
        }
        let sort_order = setting.map(|m| m.sort_order).unwrap_or(idx as i32);
        // Persist detected version to DB for binary and system agents (npx
        // written during install/upgrade). Both are probed on every list, so
        // the probe is the authority and the row only mirrors it.
        if dist_type == "binary" || dist_type == "system" {
            let _ = agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                local_installed_version.clone(),
            )
            .await;
        }
        let codex_auth_json = if agent_type == AgentType::Codex {
            load_codex_auth_json_raw()
        } else {
            None
        };
        let codex_config_toml = if agent_type == AgentType::Codex {
            load_codex_config_toml_raw()
        } else {
            None
        };
        let codex_model_catalog = if agent_type == AgentType::Codex {
            load_codex_model_catalog_source_raw()
        } else {
            None
        };
        // Parsed sandbox / approval keys backing the Codex panel's structured
        // controls. Derived from the same raw text as the advanced editor so the
        // two stay in sync; an absent config file still yields defaults (all
        // "unset") so the controls render.
        let codex_sandbox_settings = if agent_type == AgentType::Codex {
            Some(parse_codex_sandbox_settings(
                codex_config_toml.as_deref().unwrap_or(""),
            ))
        } else {
            None
        };
        let config_json = local_config_json;
        let (system_instructions_file_path, system_instructions_content) =
            load_agent_system_instructions(agent_type);
        let grok_config_toml = if agent_type == AgentType::Grok {
            load_grok_config_toml_raw()
        } else {
            None
        };
        // Parsed scalar settings backing the Grok panel's structured controls
        // (mode / reasoning effort). Derived from the same raw text so the
        // dropdowns and the advanced editor stay in sync.
        let grok_settings = grok_config_toml.as_deref().map(parse_grok_settings);
        let cursor_cli_config_json = if agent_type == AgentType::Cursor {
            load_cursor_cli_config_raw()
        } else {
            None
        };
        // Parsed scalar settings backing the Cursor panel's structured controls
        // (approval mode / sandbox / permission rules); an absent config file
        // still yields defaults so the panel renders its editors.
        // The `/model` picker ids kept for an unbound Claude panel; a bound
        // provider's own are in its model JSON, which the page already has.
        let claude_model_picker = if agent_type == AgentType::ClaudeCode {
            crate::db::service::app_metadata_service::get_value(
                &db.conn,
                crate::acp::claude_model_picker::METADATA_KEY,
            )
            .await
            .ok()
            .flatten()
            .map(|raw| crate::acp::claude_model_picker::decode(&raw))
        } else {
            None
        };
        let cursor_settings = if agent_type == AgentType::Cursor {
            Some(parse_cursor_settings(
                cursor_cli_config_json.as_deref().unwrap_or(""),
            ))
        } else {
            None
        };
        agents.push(AcpAgentInfo {
            agent_type,
            registry_id: registry::registry_id_for(agent_type).to_string(),
            registry_version: meta.registry_version().map(ToString::to_string),
            supports_custom_version: meta.supports_custom_version(),
            name: meta.name.to_string(),
            description: meta.description.to_string(),
            available,
            distribution_type: dist_type.to_string(),
            is_acp_adapter: registry::acp_adapter_relation(agent_type).is_some(),
            install_url: match &meta.distribution {
                registry::AgentDistribution::System { install_url, .. } => {
                    Some((*install_url).to_string())
                }
                _ => None,
            },
            supports_self_update: matches!(
                meta.distribution,
                registry::AgentDistribution::System {
                    update_args: Some(_),
                    ..
                }
            ),
            custom_source: agent_type
                .custom_id()
                .and_then(crate::acp::custom_registry::source_of)
                .map(|s| s.as_str().to_string()),
            enabled: setting.map(|m| m.enabled).unwrap_or(true),
            sort_order,
            installed_version: local_installed_version,
            host_tools_agent_mode: !crate::acp::host_tools_policy::HostToolsPolicy::from_env(&env)
                .hosts_channels(),
            env,
            config_json,
            config_file_path: agent_local_config_path(agent_type)
                .map(|path| path.display().to_string()),
            system_instructions_file_path,
            system_instructions_content,
            codex_auth_json,
            codex_config_toml,
            codex_sandbox_settings,
            codex_model_catalog,
            grok_config_toml,
            grok_settings,
            cursor_cli_config_json,
            cursor_settings,
            claude_model_picker,
            model_provider_id: setting.and_then(|m| m.model_provider_id),
            icon_url: agent_type
                .custom_id()
                .and_then(custom_registry::icon_for)
                .map(ToString::to_string),
            // Derived server-side so the skills surfaces need no frontend
            // knowledge of which agents keep a skill store: all builtins do
            // today, customs only when the user declared the shared
            // `.agents/skills` store.
            skills_capable: skill_storage_spec(agent_type).is_some(),
        });
    }

    agents.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(agents)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_agents(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<AcpAgentInfo>, AcpError> {
    acp_list_agents_core(&db).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_clear_binary_cache(agent_type: AgentType) -> Result<(), AcpError> {
    let meta = registry::get_agent_meta(agent_type);
    if matches!(
        meta.distribution,
        registry::AgentDistribution::Binary { .. }
    ) {
        binary_cache::clear_agent_cache(agent_type)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_update_agent_preferences_core(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let default = agent_setting_service::AgentDefaultInput {
        agent_type,
        registry_id: registry::registry_id_for(agent_type).to_string(),
        default_sort_order: i32::MAX / 2,
    };

    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let env_json = serialize_env_map(&env)?;
    let config_json = config_json.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    // OpenCode's file may carry comments and trailing commas; its own branch
    // below validates it the way OpenCode parses it.
    if let Some(raw) = config_json
        .as_deref()
        .filter(|_| agent_type != AgentType::OpenCode)
    {
        let parsed = serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
        if !parsed.is_object() {
            return Err(AcpError::protocol(
                "invalid config_json: root must be a JSON object",
            ));
        }
    }

    // Preferences are not a binding: the model provider column is left alone
    // (binding and unbinding go through `acp_update_agent_env_core`).
    agent_setting_service::update_preferences(&db.conn, agent_type, enabled, env_json)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    if agent_type == AgentType::Codex {
        // Through the coordinator like every codex write, so the keys Heph Work
        // manages are recomputed rather than taken from the submitted text.
        if codex_auth_json.is_some() || codex_config_toml.is_some() {
            let change = crate::commands::codex_catalog::CodexUserChange {
                panel_intent: None,
                toml_base: codex_config_toml,
                toml_baseline: None,
                sandbox: None,
                auth_text: codex_auth_json,
                fetch: crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            };
            crate::commands::codex_catalog::commit_user_change(db, &change)
                .await
                .map_err(crate::commands::codex_catalog::to_acp_error)?;
        }
        emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::OpenCode {
        if let Some(raw) = config_json.as_deref() {
            persist_opencode_config_text(raw)?;
        }
        emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
        return Ok(());
    }


    let mut local_patch_value = config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    if !env.is_empty() {
        let env_json_value =
            serde_json::to_value(&env).map_err(|e| AcpError::protocol(e.to_string()))?;
        if let Some(obj) = local_patch_value.as_object_mut() {
            obj.insert("env".to_string(), env_json_value);
        }
    }
    let local_patch_json = serde_json::to_string(&local_patch_value)
        .map_err(|e| AcpError::protocol(format!("serialize local patch failed: {e}")))?;
    persist_agent_local_config_json(agent_type, Some(local_patch_json.as_str()))?;
    emit_acp_agents_updated(emitter, "preferences_updated", Some(agent_type));
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_preferences(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    config_json: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_preferences_and_refresh(
        agent_type,
        enabled,
        env,
        config_json,
        codex_auth_json,
        codex_config_toml,
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

pub(crate) async fn acp_update_agent_env_core(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    model_provider_id: Option<i32>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let default = agent_setting_service::AgentDefaultInput {
        agent_type,
        registry_id: registry::registry_id_for(agent_type).to_string(),
        default_sort_order: i32::MAX / 2,
    };

    agent_setting_service::ensure_defaults(&db.conn, &[default])
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    // If a provider is selected, the provider's model field is authoritative:
    // each relevant env key is set when the provider has a value and cleared
    // (removed) when empty. Codex's own files follow the binding below.
    let mut merged_env = env;
    // When a Claude provider is bound, capture the inputs to also rewrite the
    // on-disk config.env below. Claude's model fields live in config.env, which
    // the runtime overlays OVER db env_json (see `build_runtime_env_from_setting`),
    // so clearing a key from db env alone is not enough — a stale value left in
    // `~/.claude/settings.json` (e.g. ANTHROPIC_CUSTOM_MODEL_OPTION) would win at
    // launch. Binding must therefore be authoritative on disk too, matching the
    // provider-edit cascade.
    let mut claude_local_cascade: Option<(String, String, BTreeMap<String, Option<String>>)> = None;
    if let Some(pid) = model_provider_id {
        // MiniMax Code keeps its own login and providers, and launches with
        // nothing but its explicit env (see `build_runtime_env_from_setting`).
        // A bound provider's model would reach it anyway, as the OPENAI_MODEL
        // that `parse_provider_model` falls back to. OpenCode keeps its
        // providers in its own config and credential store.
        if keeps_own_providers(agent_type) {
            return Err(AcpError::protocol(format!(
                "{agent_type} uses its own provider configuration; model provider {pid} cannot be bound to it"
            )));
        }
        let provider = crate::db::service::model_provider_service::get_by_id(&db.conn, pid)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?
            .ok_or_else(|| AcpError::protocol(format!("model provider not found: {pid}")))?;

        // Reject cross-type binding: provider.model is formatted for its declared
        // agent_type (Claude = JSON, Codex/Gemini/others = plain string). Binding
        // a mismatched provider would parse the model under the wrong format and
        // silently write invalid env / config.toml entries.
        let provider_agent_type: AgentType =
            serde_json::from_value(serde_json::Value::String(provider.agent_type.clone()))
                .map_err(|_| {
                    AcpError::protocol(format!(
                        "model provider {pid} has invalid agent_type: {}",
                        provider.agent_type
                    ))
                })?;
        if provider_agent_type != agent_type {
            return Err(AcpError::protocol(format!(
                "model provider {pid} is for {provider_agent_type}, cannot be bound to {agent_type}"
            )));
        }

        let model_env = parse_provider_model(agent_type, provider.model.as_deref());
        for (k, v) in &model_env {
            match v {
                Some(value) => {
                    merged_env.insert(k.clone(), value.clone());
                }
                None => {
                    merged_env.remove(k);
                }
            }
        }
        // Codex's files follow the binding through the commit coordinator
        // below; Gemini's analogous config.env gap is pre-existing and out of
        // scope here. Only Claude needs the local-config cascade on bind.
        if agent_type == AgentType::ClaudeCode {
            claude_local_cascade = Some((provider.api_url.clone(), provider.api_key.clone(), model_env));
        }
    }

    let patch = agent_setting_service::AgentSettingsUpdate {
        enabled,
        env_json: serialize_env_map(&merged_env)?,
        model_provider_id,
    };
    agent_setting_service::update(&db.conn, agent_type, patch)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    // Authoritatively rewrite the local config.env so a stale model key (e.g. the
    // custom model option) cannot survive a bind/rebind via any save path. `None`
    // entries become JSON-null and are removed by `merge_json_values`.
    if let Some((api_url, api_key, model_env)) = claude_local_cascade {
        if let Err(e) = cascade_update_agent_config(agent_type, &api_url, &api_key, &model_env) {
            eprintln!(
                "[acp_update_agent_env] cascade_update_agent_config({agent_type}) failed: {e}"
            );
        }
    }

    // Codex bound to a provider: its endpoint, key and model list reach
    // codex's files, the list fetched from the provider when it is the
    // source. Unbinding leaves them to the panel save that follows.
    if agent_type == AgentType::Codex && model_provider_id.is_some() {
        let change = crate::commands::codex_catalog::CodexUserChange::reapply(
            crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
        );
        crate::commands::codex_catalog::commit_user_change(db, &change)
            .await
            .map_err(crate::commands::codex_catalog::to_acp_error)?;
    }

    emit_acp_agents_updated(emitter, "env_updated", Some(agent_type));
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_agent_env(
    agent_type: AgentType,
    enabled: bool,
    env: BTreeMap<String, String>,
    model_provider_id: Option<i32>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_env_and_refresh(
        agent_type,
        enabled,
        env,
        model_provider_id,
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_update_agent_config_core(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    let config_json = config_json.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });
    // OpenCode's file may carry comments and trailing commas; its own branch
    // below validates it the way OpenCode parses it.
    if let Some(raw) = config_json
        .as_deref()
        .filter(|_| agent_type != AgentType::OpenCode)
    {
        let parsed = serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|e| AcpError::protocol(format!("invalid config_json: {e}")))?;
        if !parsed.is_object() {
            return Err(AcpError::protocol(
                "invalid config_json: root must be a JSON object",
            ));
        }
    }

    if let Some(instructions) = system_instructions_content.as_deref() {
        persist_agent_system_instructions(
            agent_type,
            instructions,
            system_instructions_file_path.as_deref(),
        )?;
        // The instructions panel saves on its own: nothing else was sent, so
        // no native config file may be touched — the generic tail below would
        // re-serialize the agent's settings file (and reset it to `{}` when it
        // does not parse).
        if config_json.is_none()
            && codex_auth_json.is_none()
            && codex_config_toml.is_none()
            && codex_model_catalog.is_none()
            && codex_sandbox.is_none()
            && grok_config_toml.is_none()
            && grok_structured.is_none()
            && cursor_cli_config_json.is_none()
            && cursor_structured.is_none()
        {
            emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
            return Ok(());
        }
    }

    if agent_type == AgentType::Codex {
        // Every write to codex's files goes through the commit coordinator,
        // which owns the keys Heph Work manages (`model_catalog_json`, and root
        // `model` while it publishes a catalog) and, with a provider bound,
        // the endpoint and key. The advanced raw editor sends the whole file,
        // checked against the text it was loaded from (`…_baseline`) so a
        // hand edit of a managed key is refused rather than lost; the sandbox
        // / approval controls send only a patch, applied to the file on disk.
        if codex_auth_json.is_some()
            || codex_config_toml.is_some()
            || codex_sandbox.is_some()
            || codex_model_catalog.is_some()
        {
            let change = crate::commands::codex_catalog::CodexUserChange {
                panel_intent: codex_model_catalog,
                toml_base: codex_config_toml,
                toml_baseline: codex_config_toml_baseline,
                sandbox: codex_sandbox,
                auth_text: codex_auth_json,
                fetch: crate::acp::codex_catalog_commit::FetchPolicy::IfNeeded,
            };
            crate::commands::codex_catalog::commit_user_change(db, &change)
                .await
                .map_err(crate::commands::codex_catalog::to_acp_error)?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Grok {
        // Two independent save paths share this command:
        //  - Advanced raw editor  → `grok_config_toml = Some(text)`: the user
        //    authored the whole file, so it is the verbatim base.
        //  - Structured controls  → `grok_config_toml = None`: merge the mode /
        //    reasoning-effort selections onto the CURRENT on-disk config (read
        //    fresh, failing loudly on a real read error) so a stale in-memory
        //    snapshot can't silently drop config written by another window / the
        //    MCP settings path since the panel opened.
        if grok_config_toml.is_some() || grok_structured.is_some() {
            // From the read to the write: `[mcp_servers]` lives in this file.
            let _mcp_lock = mcp_write_lock()?;
            let base = match grok_config_toml {
                Some(text) => text,
                None => read_grok_config_or_empty()?,
            };
            let merged = match &grok_structured {
                Some(settings) => apply_grok_structured_config(&base, settings)?,
                None => base,
            };
            persist_grok_native_config_files(Some(&merged))?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }

    if agent_type == AgentType::Cursor {
        // Mirrors the Grok flow: the advanced raw editor sends the whole file
        // (`cursor_cli_config_json = Some(text)`); the structured controls send
        // only a patch, merged onto the CURRENT on-disk config (read fresh) so
        // a stale in-memory snapshot can't drop keys written by the CLI's own
        // `/config` UI since the panel opened.
        if cursor_cli_config_json.is_some() || cursor_structured.is_some() {
            let base = match cursor_cli_config_json {
                Some(text) => text,
                None => load_cursor_cli_config_raw().unwrap_or_default(),
            };
            let merged = match &cursor_structured {
                Some(patch) => apply_cursor_structured_config(&base, patch)?,
                None => base,
            };
            if !merged.trim().is_empty() {
                persist_cursor_cli_config(&merged)?;
            }
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }


    if agent_type == AgentType::OpenCode {
        if let Some(raw) = config_json.as_deref() {
            persist_opencode_config_text(raw)?;
        }
        emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
        return Ok(());
    }


    // Claude Code — write config JSON to local file without merging env
    let local_patch_value = config_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(|value| value.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    let local_patch_json = serde_json::to_string(&local_patch_value)
        .map_err(|e| AcpError::protocol(format!("serialize local patch failed: {e}")))?;
    persist_agent_local_config_json(agent_type, Some(local_patch_json.as_str()))?;
    emit_acp_agents_updated(emitter, "config_updated", Some(agent_type));
    Ok(())
}

/// `acp_update_agent_config_core` (native config file write) followed by a
/// staleness refresh. Shared by the Tauri command and the web handler; returns
/// the count of running sessions left on stale config.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_update_agent_config_and_refresh(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    emitter: &EventEmitter,
) -> Result<usize, AcpError> {
    acp_update_agent_config_core(
        agent_type,
        config_json,
        system_instructions_content,
        system_instructions_file_path,
        codex_auth_json,
        codex_config_toml,
        codex_config_toml_baseline,
        codex_model_catalog,
        codex_sandbox,
        grok_config_toml,
        grok_structured,
        cursor_cli_config_json,
        cursor_structured,
        db,
        emitter,
    )
    .await?;
    Ok(refresh_config_staleness(manager, db, data_dir, &[agent_type], ConfigStaleKind::AgentConfig).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_agent_config(
    agent_type: AgentType,
    config_json: Option<String>,
    system_instructions_content: Option<String>,
    system_instructions_file_path: Option<String>,
    codex_auth_json: Option<String>,
    codex_config_toml: Option<String>,
    codex_config_toml_baseline: Option<String>,
    codex_model_catalog: Option<String>,
    codex_sandbox: Option<CodexSandboxStructuredConfig>,
    grok_config_toml: Option<String>,
    grok_structured: Option<GrokStructuredConfig>,
    cursor_cli_config_json: Option<String>,
    cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_agent_config_and_refresh(
        agent_type,
        config_json,
        system_instructions_content,
        system_instructions_file_path,
        codex_auth_json,
        codex_config_toml,
        codex_config_toml_baseline,
        codex_model_catalog,
        codex_sandbox,
        grok_config_toml,
        grok_structured,
        cursor_cli_config_json,
        cursor_structured,
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}


/// Keep the `/model` picker ids of an unbound Claude agent. Desktop command;
/// the web handler calls `acp_update_claude_model_picker_core` directly.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_claude_model_picker(
    models: Vec<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    acp_update_claude_model_picker_core(models, &db, &manager, &app_data_dir).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn acp_update_kimi_code_config(
    mode: String,
    interface_type: Option<String>,
    auth_type: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
    max_context_size: Option<i64>,
    vertex_project: Option<String>,
    vertex_location: Option<String>,
    raw_config_toml: Option<String>,
    reasoning_enabled: Option<bool>,
    always_thinking: Option<bool>,
    support_efforts: Option<Vec<String>>,
    default_effort: Option<String>,
    manager: State<'_, ConnectionManager>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<usize, AcpError> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let emitter = EventEmitter::from_app(&app);
    acp_update_kimi_code_config_and_refresh(
        KimiCodeConfigUpdate {
            mode,
            interface_type,
            auth_type,
            base_url,
            api_key,
            model,
            max_context_size,
            vertex_project,
            vertex_location,
            raw_config_toml,
            reasoning_enabled,
            always_thinking,
            support_efforts,
            default_effort,
        },
        &db,
        &manager,
        &app_data_dir,
        &emitter,
    )
    .await
}






/// Start a browser-free Antigravity sign-in for a machine with no desktop.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_start(
    db: tauri::State<'_, AppDatabase>,
    method_id: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginStart, AcpError> {
    acp_antigravity_login_start_core(&db, method_id).await
}

/// Complete a browser-free Antigravity sign-in from the address the user's
/// browser was redirected to.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_finish(
    handle: String,
    redirect: String,
) -> Result<crate::acp::antigravity_login::AntigravityLoginOutcome, AcpError> {
    acp_antigravity_login_finish_core(handle, redirect).await
}

/// Abandon a pending browser-free Antigravity sign-in.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_login_cancel(handle: String) -> Result<(), AcpError> {
    acp_antigravity_login_cancel_core(handle).await
}

/// Clear the Antigravity credential so another account can be signed in.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_antigravity_sign_out(
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<(), AcpError> {
    acp_antigravity_sign_out_core(&db, &manager).await
}

pub(crate) async fn acp_download_agent_binary_core(
    agent_type: AgentType,
    version_override: Option<String>,
    task_id: String,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    let result = match meta.distribution {
        registry::AgentDistribution::Binary {
            version,
            cmd,
            platforms,
            ..
        } => {
            // A custom version substitutes into the pinned download URL and the
            // cache key; `None`/empty keeps the registry-pinned version.
            let custom = match version_override.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let sanitized = sanitize_custom_version(raw).ok_or_else(|| {
                        AcpError::protocol(format!("invalid custom version: {}", raw.trim()))
                    })?;
                    // Asking for the version that is already pinned is a normal
                    // install, not a custom one. Keeping it as `Some` would make
                    // the substitution below a no-op and trip the "not
                    // templatable" refusal on the one request that is trivially
                    // satisfiable — and would drop the registry's digest for a
                    // URL that has not changed.
                    (sanitized != version).then_some(sanitized)
                }
                _ => None,
            };

            let platform = registry::current_platform();
            let fallback = platforms
                .iter()
                .find(|p| p.platform == platform)
                .ok_or_else(|| {
                    AcpError::PlatformNotSupported(format!(
                        "{} is not available on {platform}",
                        meta.name
                    ))
                })?;

            let effective_version = custom.as_deref().unwrap_or(version);
            let archive_url = match &custom {
                Some(c) => {
                    let substituted = apply_custom_version_to_url(fallback.url, version, c);
                    // The substitution is the whole mechanism: when the pinned
                    // version is not a substring of the URL, asking for another
                    // one downloads the SAME archive and caches it under the
                    // requested number, so `installed_version` reports a build
                    // that was never fetched. Refuse instead of lying — the UI
                    // hides the control for these agents
                    // (`supports_custom_version`), and this is the backstop for
                    // a direct API call.
                    if substituted == fallback.url {
                        return Err(AcpError::protocol(format!(
                            "{} publishes no version-templated download URL, so it cannot install \
                             a custom version ({c}); its pinned build is {version}",
                            meta.name
                        )));
                    }
                    substituted
                }
                None => fallback.url.to_string(),
            };

            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Log,
                format!(
                    "Downloading {} v{effective_version} for {platform}",
                    meta.name
                ),
            );

            let emitter_clone = emitter.clone();
            let task_id_clone = task_id.clone();
            let _ = binary_cache::ensure_binary_for_agent_with_progress(
                agent_type,
                effective_version,
                &archive_url,
                cmd,
                // A custom version rewrites the URL, so the registry's digest
                // no longer describes what we are about to fetch — only verify
                // against the pinned release.
                custom.is_none().then_some(fallback.sha256).flatten(),
                move |msg| {
                    emit_agent_install_event(
                        &emitter_clone,
                        &task_id_clone,
                        AgentInstallEventKind::Log,
                        msg,
                    );
                },
            )
            .await?;
            emit_acp_agents_updated(emitter, "binary_downloaded", Some(agent_type));
            Ok(())
        }
        registry::AgentDistribution::Npx { .. } => Err(AcpError::protocol(
            "download is only supported for binary agents",
        )),
        registry::AgentDistribution::Uvx { .. } => Err(AcpError::protocol(
            "download is only supported for binary agents",
        )),
        registry::AgentDistribution::System { install_url, .. } => {
            Err(system_agent_is_user_managed(meta.name, install_url))
        }
    };

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} installed successfully", meta.name),
            );
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_download_agent_binary(
    agent_type: AgentType,
    version: Option<String>,
    task_id: String,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_download_agent_binary_core(agent_type, version, task_id, &emitter).await
}

/// Upper bound on a vendor updater run. Generous — it downloads a full build
/// (Kiro's are 150–360 MB) — but bounded, so a wedged updater cannot hold the
/// Settings page's package lock forever.
const SYSTEM_UPDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Run `program args…`, streaming every stdout/stderr line as an install-log
/// event. Returns whether it exited successfully, plus its stderr for the error
/// message. Killed (and reported as a failure) past `timeout`.
async fn run_streaming_command(
    program: &std::path::Path,
    args: &[&str],
    task_id: &str,
    emitter: &EventEmitter,
    timeout: std::time::Duration,
) -> Result<(bool, String), AcpError> {
    use tokio::io::BufReader;

    let mut cmd = crate::process::tokio_command(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| AcpError::protocol(format!("failed to spawn {}: {e}", program.display())))?;

    let pump = |reader: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>| {
        let emitter = emitter.clone();
        let task_id = task_id.to_string();
        tokio::spawn(async move {
            match reader {
                Some(reader) => {
                    crate::process::collect_lines_lossy(BufReader::new(reader), |line| {
                        emit_agent_install_event(&emitter, &task_id, AgentInstallEventKind::Log, line);
                    })
                    .await
                }
                None => String::new(),
            }
        })
    };
    let stdout = pump(child.stdout.take().map(|s| Box::new(s) as _));
    let stderr = pump(child.stderr.take().map(|s| Box::new(s) as _));

    let run = async {
        let (_, stderr) = tokio::join!(stdout, stderr);
        let status = child.wait().await;
        (status, stderr.unwrap_or_default())
    };
    match tokio::time::timeout(timeout, run).await {
        Ok((Ok(status), stderr)) => Ok((status.success(), stderr)),
        Ok((Err(e), _)) => Err(AcpError::protocol(format!(
            "failed to wait for {}: {e}",
            program.display()
        ))),
        Err(_) => Err(AcpError::protocol(format!(
            "{} did not finish within {} minutes",
            program.display(),
            timeout.as_secs() / 60
        ))),
    }
}

/// Upgrade a [`registry::AgentDistribution::System`] agent in place through
/// the vendor's own updater (`update_args`), streaming its output on the shared
/// agent-install topic like every other install action. The install stays the
/// user's own: the same copy their terminal runs is the one updated, and Heph Work
/// still launches whatever `<cmd>` resolves to afterwards.
///
/// An updater that finds nothing newer also succeeds; the re-probed version is
/// what tells the caller whether anything changed. Sessions already running
/// keep the build they started with until they reconnect.
pub(crate) async fn acp_update_system_agent_core(
    agent_type: AgentType,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<Option<String>, AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");
    let meta = registry::get_agent_meta(agent_type);

    let result: Result<Option<String>, AcpError> = async {
        let registry::AgentDistribution::System {
            cmd,
            update_args,
            install_url,
            ..
        } = meta.distribution
        else {
            return Err(AcpError::protocol(format!(
                "{} is not updated through its own CLI",
                meta.name
            )));
        };
        let Some(update_args) = update_args else {
            return Err(system_agent_is_user_managed(meta.name, install_url));
        };
        // INVARIANT: "is not installed" is the stable substring the frontend
        // matches to surface its install prompt (see `verify_agent_installed`).
        let bin = resolve_system_agent_binary_for(agent_type, cmd).ok_or_else(|| {
            AcpError::SdkNotInstalled(format!(
                "{} is not installed. Please install it in Agent Settings.",
                meta.name
            ))
        })?;
        emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Log,
            format!("$ {} {}", bin.display(), update_args.join(" ")),
        );
        let (success, stderr) =
            run_streaming_command(&bin, update_args, &task_id, emitter, SYSTEM_UPDATE_TIMEOUT)
                .await?;
        if !success {
            let detail = stderr.trim();
            return Err(AcpError::protocol(if detail.is_empty() {
                format!("{} update failed", meta.name)
            } else {
                format!("{} update failed: {detail}", meta.name)
            }));
        }
        // The probe cache is keyed by the binary's mtime, so an update that
        // replaced it is re-probed rather than served the old answer.
        let version = system_probed_version(agent_type, &bin, None).await;
        agent_setting_service::set_installed_version(&db.conn, agent_type, version.clone())
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        emit_acp_agents_updated(emitter, "system_agent_updated", Some(agent_type));
        Ok(version)
    }
    .await;

    match &result {
        Ok(version) => emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Completed,
            match version {
                Some(v) => format!("{} {v}", meta.name),
                None => meta.name.to_string(),
            },
        ),
        Err(e) => emit_agent_install_event(
            emitter,
            &task_id,
            AgentInstallEventKind::Failed,
            e.to_string(),
        ),
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_update_system_agent(
    agent_type: AgentType,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<Option<String>, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_update_system_agent_core(agent_type, task_id, &db, &emitter).await
}

/// Provision ONLY the uv toolchain (uvx) into Heph Work's cache — independent of
/// installing any `Uvx` agent's package. Streams progress over the shared
/// agent-install event stream so the Settings page shows a live log. Backs the
/// uv preflight check's "Install uv" fix. After this succeeds,
/// `resolve_uvx_command()` resolves the cached uvx, so a subsequent preflight /
/// agent-status reports uv as available.
pub(crate) async fn acp_install_uv_tool_core(
    task_id: String,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let emitter_clone = emitter.clone();
    let task_id_clone = task_id.clone();
    let result = crate::acp::binary_cache::ensure_uv_tool(move |msg| {
        emit_agent_install_event(
            &emitter_clone,
            &task_id_clone,
            AgentInstallEventKind::Log,
            msg.to_string(),
        );
    })
    .await
    .map(|_| ());

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                "uv runtime installed successfully".to_string(),
            );
            // uv is shared across all uvx agents, so its arrival flips their
            // availability — notify every client to refetch the agent list.
            emit_acp_agents_updated(emitter, "uv_installed", None);
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_install_uv_tool(
    task_id: String,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_install_uv_tool_core(task_id, &emitter).await
}

pub(crate) async fn acp_detect_agent_local_version_core(
    agent_type: AgentType,
    conn: &sea_orm::DatabaseConnection,
    emitter: &EventEmitter,
) -> Result<Option<String>, AcpError> {
    // Snapshot the stored version before probing so we can tell whether this
    // detection actually moves it. The settings page re-runs this for every
    // agent on each open; emitting unconditionally would fan a reload storm out
    // to every `useAcpAgents()` consumer, so we only notify on a real change.
    let previous = agent_setting_service::get_by_agent_type(conn, agent_type)
        .await
        .ok()
        .flatten()
        .and_then(|m| m.installed_version);

    let detected = detect_local_version(agent_type).await;
    if let Some(version) = detected.clone() {
        let _ =
            agent_setting_service::set_installed_version(conn, agent_type, Some(version.clone()))
                .await;
        // Heal the composer's install status. The input box reads
        // `installed_version` straight from this row and shows "not installed"
        // while it's null (`acp_list_agents_core` never probes npm for it). When
        // a live probe discovers a version the DB never recorded — an agent
        // installed outside Heph Work, or by a build predating version tracking —
        // wake `useAcpAgents()` so the composer stops claiming it's missing.
        if previous.as_deref() != Some(version.as_str()) {
            emit_acp_agents_updated(emitter, "local_version_detected", Some(agent_type));
            // codex-acp changed outside Heph Work: the codex it drives may have
            // too, and the provider may answer that version with another list.
            if agent_type == AgentType::Codex && previous.is_some() {
                crate::acp::codex_runtime::invalidate();
                crate::acp::codex_catalog_refresh::kick(
                    crate::acp::codex_catalog_refresh::Kick::AdapterChanged,
                );
            }
        }
        return Ok(Some(version));
    }

    // Nothing detected. When that means the agent is not installed, return
    // `None` authoritatively rather than falling back to the DB, which would
    // resurrect a removed version as a phantom that can no longer be launched.
    // The returned value does NOT depend on the mirror write below, so a
    // swallowed write cannot reintroduce the phantom.
    let not_installed = match registry::get_agent_meta(agent_type).distribution {
        // Binary agents detect their version purely from the on-disk cache, so
        // a `None` means the binary is genuinely absent (cleared cache, or a
        // failed custom/upgrade install). A system agent is the same case: its
        // one install either resolves or does not exist.
        registry::AgentDistribution::Binary { .. } | registry::AgentDistribution::System { .. } => {
            true
        }
        // An npx agent whose command does not resolve cannot be launched: it is
        // the very check `verify_agent_installed` refuses a connect on. The
        // package was removed outside Heph Work, or the npm global prefix moved (a
        // switch to another Node version, an npm `prefix` change) and left the
        // install behind. Only a command that still resolves keeps the stored
        // version as a best-effort fallback, since then it is `npm list` and
        // `--version` that failed to read the version, which can be transient.
        // `detect_local_version` already resolved the command once; with no
        // stored version there is nothing to clear, so skip resolving again.
        registry::AgentDistribution::Npx { cmd, .. } => {
            previous.is_some() && !is_cmd_available(agent_type, cmd).await
        }
        registry::AgentDistribution::Uvx { .. } => false,
    };
    if not_installed {
        let _ = agent_setting_service::set_installed_version(conn, agent_type, None).await;
        // Mirror the heal in the clearing direction: an agent that can no
        // longer be launched must flip the composer back to "not installed".
        if previous.is_some() {
            emit_acp_agents_updated(emitter, "local_version_cleared", Some(agent_type));
        }
        return Ok(None);
    }

    Ok(previous)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_detect_agent_local_version(
    agent_type: AgentType,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<Option<String>, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_detect_agent_local_version_core(agent_type, &db.conn, &emitter).await
}

/// The newest upstream release of an agent that is newer than Heph Work's pin and
/// that Custom install can fetch, for Version Status' "Upgrade to unreviewed
/// latest". The settings page asks once each time the user opens the agent.
pub(crate) async fn acp_fetch_agent_latest_release_core(
    agent_type: AgentType,
) -> Result<Option<latest_release::AgentLatestRelease>, AcpError> {
    latest_release::resolve(agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_fetch_agent_latest_release(
    agent_type: AgentType,
) -> Result<Option<latest_release::AgentLatestRelease>, AcpError> {
    acp_fetch_agent_latest_release_core(agent_type).await
}

/// After Heph Work installed or upgraded codex-acp: a new codex-acp can drive a
/// codex with another official model list, and a provider may answer its
/// version with another list, so what Heph Work published must follow. Never
/// fails the install: a refresh that fails is logged, and the scheduler
/// tries again.
async fn refresh_codex_catalog_after_install(
    emitter: &EventEmitter,
    task_id: &str,
    refresh: impl std::future::Future<
        Output = Result<
            crate::acp::codex_catalog_refresh::RefreshReport,
            crate::acp::codex_catalog_commit::CatalogError,
        >,
    >,
) {
    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        "Refreshing the Codex model catalog...",
    );
    match refresh.await {
        Ok(report) => tracing::info!(
            "[acp] codex model catalog after install: {:?}",
            report.outcome
        ),
        Err(e) => tracing::warn!("[acp] codex model catalog refresh failed: {e}"),
    }
}

pub(crate) async fn acp_prepare_npx_agent_core(
    agent_type: AgentType,
    registry_version: Option<String>,
    version_override: Option<String>,
    clean_first: bool,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<String, AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    let result = match meta.distribution {
        registry::AgentDistribution::Npx { package, .. } => {
            // `version_override` of None/empty keeps the registry-pinned spec;
            // a custom version installs `<name>@<version>` instead.
            let install_spec = build_npm_install_spec(package, version_override.as_deref())?;

            let default = agent_setting_service::AgentDefaultInput {
                agent_type,
                registry_id: registry::registry_id_for(agent_type).to_string(),
                default_sort_order: i32::MAX / 2,
            };
            agent_setting_service::ensure_defaults(&db.conn, &[default])
                .await
                .map_err(|e| AcpError::protocol(e.to_string()))?;

            let existing = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
                .await
                .ok()
                .flatten()
                .and_then(|m| m.installed_version);

            // Best-effort uninstall before reinstall. Forces npm to re-resolve
            // the dependency graph from scratch, which is required for
            // platform-specific optionalDependencies (e.g. native CLI binaries
            // shipped as `<pkg>-darwin-x64`) to be picked up after an upgrade.
            // Failures here are logged and swallowed so we still attempt the
            // install — for example when nothing is currently installed.
            if clean_first {
                let package_name = package_name_from_spec(package);
                emit_agent_install_event(
                    emitter,
                    &task_id,
                    AgentInstallEventKind::Log,
                    format!("$ npm uninstall -g {package_name} (clean reinstall)"),
                );
                if let Err(e) = uninstall_npm_global_package(package).await {
                    emit_agent_install_event(
                        emitter,
                        &task_id,
                        AgentInstallEventKind::Log,
                        format!("(warning) uninstall step failed, continuing: {e}"),
                    );
                }
            }

            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Log,
                format!("Installing {} ({install_spec})", meta.name),
            );
            install_npm_global_package_streaming(&install_spec, &task_id, emitter)
                .await?;


            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Log,
                "Detecting installed version...",
            );
            let resolved = detect_local_version(agent_type)
                .await
                .or_else(|| version_from_package_spec(&install_spec))
                .or_else(|| {
                    registry_version
                        .as_deref()
                        .and_then(normalize_version_candidate)
                })
                .or(existing)
                .ok_or_else(|| {
                    AcpError::protocol(
                        "npm global install succeeded but failed to determine local version",
                    )
                })?;

            agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                Some(resolved.clone()),
            )
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;

            if agent_type == AgentType::Codex {
                refresh_codex_catalog_after_install(
                    emitter,
                    &task_id,
                    crate::acp::codex_catalog_refresh::after_install(),
                )
                .await;
            }
            emit_acp_agents_updated(emitter, "npx_prepared", Some(agent_type));
            Ok(resolved)
        }
        registry::AgentDistribution::Binary { .. } => Err(AcpError::protocol(
            "prepare is only supported for npx agents",
        )),
        registry::AgentDistribution::System { install_url, .. } => {
            Err(system_agent_is_user_managed(meta.name, install_url))
        }
        registry::AgentDistribution::Uvx {
            package,
            cmd,
            version,
            python,
            ..
        } => {
            let default = agent_setting_service::AgentDefaultInput {
                agent_type,
                registry_id: registry::registry_id_for(agent_type).to_string(),
                default_sort_order: i32::MAX / 2,
            };
            agent_setting_service::ensure_defaults(&db.conn, &[default])
                .await
                .map_err(|e| AcpError::protocol(e.to_string()))?;

            // Pre-fetch the pinned package into uvx's cache so the first
            // connect doesn't pay the download cost. The version is pinned in
            // the package spec, so `version_override` does not apply here.
            prewarm_uvx_agent(meta.name, package, cmd, python, &task_id, emitter).await?;

            let resolved = version.to_string();
            binary_cache::mark_uvx_agent_prepared(agent_type, &resolved)?;
            agent_setting_service::set_installed_version(
                &db.conn,
                agent_type,
                Some(resolved.clone()),
            )
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
            emit_acp_agents_updated(emitter, "uvx_prepared", Some(agent_type));
            Ok(resolved)
        }
    };

    match &result {
        Ok(version) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} v{version} installed successfully", meta.name),
            );
        }
        Err(e) => {
            // When clean_first was true the uninstall step may already have
            // succeeded by the time install failed, leaving the DB pointing at
            // a version that no longer exists on disk. Resync the DB to the
            // actual filesystem state so the UI doesn't mislead the user into
            // thinking they can connect.
            if clean_first {
                let detected = detect_local_version(agent_type).await;
                if let Err(sync_err) =
                    agent_setting_service::set_installed_version(&db.conn, agent_type, detected)
                        .await
                {
                    tracing::error!(
                        "[acp] failed to resync installed_version after clean upgrade failure: {sync_err}"
                    );
                }
                emit_acp_agents_updated(emitter, "npx_prepare_failed", Some(agent_type));
            }
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_prepare_npx_agent(
    agent_type: AgentType,
    registry_version: Option<String>,
    version: Option<String>,
    clean_first: Option<bool>,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<String, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_prepare_npx_agent_core(
        agent_type,
        registry_version,
        version,
        clean_first.unwrap_or(false),
        task_id,
        &db,
        &emitter,
    )
    .await
}

pub(crate) async fn acp_uninstall_agent_core(
    agent_type: AgentType,
    task_id: String,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    emit_agent_install_event(emitter, &task_id, AgentInstallEventKind::Started, "");

    let meta = registry::get_agent_meta(agent_type);
    emit_agent_install_event(
        emitter,
        &task_id,
        AgentInstallEventKind::Log,
        format!("Uninstalling {}...", meta.name),
    );

    let result: Result<(), AcpError> = async {
        match meta.distribution {
            registry::AgentDistribution::Binary { .. } => {
                binary_cache::clear_agent_cache(agent_type)?;
            }
            registry::AgentDistribution::Npx { package, .. } => {
                uninstall_npm_global_package(package).await?;
            }
            registry::AgentDistribution::Uvx { .. } => {
                binary_cache::clear_uvx_agent_prepared(agent_type)?;
            }
            // Removing the user's own install is their installer's job; Heph Work
            // owns nothing on disk for this agent. Refusing (rather than
            // "succeeding" at nothing) also keeps the DB version below intact,
            // so the agent does not flip to "not installed" while it still is.
            registry::AgentDistribution::System { install_url, .. } => {
                return Err(system_agent_is_user_managed(meta.name, install_url));
            }
        }

        agent_setting_service::set_installed_version(&db.conn, agent_type, None)
            .await
            .map_err(|e| AcpError::protocol(e.to_string()))?;
        emit_acp_agents_updated(emitter, "agent_uninstalled", Some(agent_type));
        Ok(())
    }
    .await;

    match &result {
        Ok(()) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Completed,
                format!("{} uninstalled successfully", meta.name),
            );
        }
        Err(e) => {
            emit_agent_install_event(
                emitter,
                &task_id,
                AgentInstallEventKind::Failed,
                e.to_string(),
            );
        }
    }
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_uninstall_agent(
    agent_type: AgentType,
    task_id: String,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_uninstall_agent_core(agent_type, task_id, &db, &emitter).await
}

pub(crate) async fn acp_reorder_agents_core(
    agent_types: &[AgentType],
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<(), AcpError> {
    if agent_types.is_empty() {
        return Ok(());
    }
    agent_setting_service::reorder(&db.conn, agent_types)
        .await
        .map_err(|e| {
            let message = e.to_string();
            if message.contains("database or disk is full") || message.contains("(code: 13)") {
                AcpError::protocol("无法保存排序：数据库可写空间不足。请释放磁盘空间后重试。")
            } else {
                AcpError::protocol(message)
            }
        })?;
    emit_acp_agents_updated(emitter, "agent_reordered", None);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_reorder_agents(
    agent_types: Vec<AgentType>,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_reorder_agents_core(&agent_types, &db, &emitter).await
}

/// Every skill an agent sees in a scope, for the Skills page — each with where
/// its link points and whose it is (`AgentSkillItem.owner`). Takes no lock.
pub async fn acp_list_agent_skills(
    agent_type: AgentType,
    workspace_path: Option<String>,
) -> Result<AgentSkillsListResult, AcpError> {
    acp_list_agent_skills_with(agent_type, workspace_path, false).await
}

/// [`acp_list_agent_skills`]; with `include_broken`, dangling links under a
/// skill's name are listed too (owner `broken`), so the page can offer to
/// repair or remove them.
pub(crate) async fn acp_list_agent_skills_with(
    agent_type: AgentType,
    workspace_path: Option<String>,
    include_broken: bool,
) -> Result<AgentSkillsListResult, AcpError> {
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Ok(AgentSkillsListResult {
            supported: false,
            message: Some(format!("{agent_type} 暂不支持在设置页管理 Skills")),
            locations: Vec::new(),
            skills: Vec::new(),
        });
    };

    let mut locations = Vec::new();
    let mut skills_by_key: BTreeMap<String, AgentSkillItem> = BTreeMap::new();
    let mut scanned: Vec<(AgentSkillScope, PathBuf)> = Vec::new();

    for dir in &spec.global_dirs {
        locations.push(AgentSkillLocation {
            scope: AgentSkillScope::Global,
            path: dir.to_string_lossy().to_string(),
            exists: dir.exists(),
        });
        let listed = list_skills_from_dir(AgentSkillScope::Global, dir, spec.kind)?;
        for skill in listed {
            let key = format!("global:{}", skill.id);
            skills_by_key.entry(key).or_insert(skill);
        }
        scanned.push((AgentSkillScope::Global, dir.clone()));
    }

    if let Some(workspace) = workspace_path.as_deref().map(str::trim) {
        if !workspace.is_empty() {
            // The same directories, in the same order, that the WRITE path
            // resolves through `scoped_skill_dirs` — for DeepSeek and Kimi Code
            // under the repo root, not the workspace, and for ZCode under every
            // folder up to it. Listing the workspace's own dirs instead would
            // make a skill saved from a nested workspace vanish from the list
            // that is meant to show it.
            for project_dir in project_skill_dirs(agent_type, &spec, workspace) {
                locations.push(AgentSkillLocation {
                    scope: AgentSkillScope::Project,
                    path: project_dir.to_string_lossy().to_string(),
                    exists: project_dir.exists(),
                });
                let listed =
                    list_skills_from_dir(AgentSkillScope::Project, &project_dir, spec.kind)?;
                for skill in listed {
                    let key = format!("project:{}", skill.id);
                    skills_by_key.entry(key).or_insert(skill);
                }
                scanned.push((AgentSkillScope::Project, project_dir));
            }
        }
    }

    if include_broken {
        for (scope, dir) in &scanned {
            let prefix = match scope {
                AgentSkillScope::Global => "global",
                AgentSkillScope::Project => "project",
            };
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                let dangling = fs::symlink_metadata(&path)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false)
                    && fs::metadata(&path).is_err();
                if !dangling || validate_skill_id(&id).is_err() {
                    continue;
                }
                skills_by_key
                    .entry(format!("{prefix}:{id}"))
                    .or_insert_with(|| {
                        build_skill_item(id, *scope, AgentSkillLayout::SkillDirectory, path)
                    });
            }
        }
    }

    let mut skills = skills_by_key.into_values().collect::<Vec<_>>();
    for skill in &mut skills {
        if is_read_only_skill_path(agent_type, Path::new(&skill.path)) {
            skill.read_only = true;
        }
    }
    skills.sort_by(|a, b| {
        scope_rank(a.scope)
            .cmp(&scope_rank(b.scope))
            .then_with(|| a.name.cmp(&b.name))
    });
    crate::skills::world::annotate_items(&crate::skills::store_dir(), &mut skills);

    Ok(AgentSkillsListResult {
        supported: true,
        message: None,
        locations,
        skills,
    })
}

/// The skills an agent's sessions can load, for the composer menus. OpenCode
/// loads skills from more folders than the Skills settings page manages for it
/// (`acp::opencode_skills`), so its menu reads them all, with the environment
/// OpenCode is launched with; every other agent's menu lists what
/// [`acp_list_agent_skills`] does.
pub(crate) async fn acp_list_agent_runtime_skills_core(
    agent_type: AgentType,
    workspace_path: Option<String>,
    db: &AppDatabase,
) -> Result<AgentSkillsListResult, AcpError> {
    if agent_type != AgentType::OpenCode {
        return acp_list_agent_skills(agent_type, workspace_path).await;
    }
    let env = agent_setting_service::load_agent_env(&db.conn, agent_type).await;
    let workspace = workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let mut listing = crate::acp::opencode_skills::SkillSources::for_env(&env).listing(workspace);
    crate::skills::world::annotate_items(&crate::skills::store_dir(), &mut listing.skills);
    Ok(listing)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_list_agent_runtime_skills(
    agent_type: AgentType,
    workspace_path: Option<String>,
    db: State<'_, AppDatabase>,
) -> Result<AgentSkillsListResult, AcpError> {
    acp_list_agent_runtime_skills_core(agent_type, workspace_path, &db).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_read_agent_skill(
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<AgentSkillContent, AcpError> {
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Err(AcpError::protocol(format!(
            "{agent_type} skills are not supported in Settings yet"
        )));
    };
    let id = validate_skill_id(&skill_id)?;
    let dirs = scoped_skill_dirs(agent_type, scope, workspace_path.as_deref())?;

    let mut skill = locate_existing_skill_across_dirs(&dirs, spec.kind, &id, scope)
        .ok_or_else(|| AcpError::protocol(format!("skill not found: {id}")))?;
    if is_read_only_skill_path(agent_type, Path::new(&skill.path)) {
        skill.read_only = true;
    }
    crate::skills::world::annotate_items(
        &crate::skills::store_dir(),
        std::slice::from_mut(&mut skill),
    );
    let content_path = skill_content_path(skill.layout, Path::new(&skill.path));
    let content = fs::read_to_string(&content_path)
        .map_err(|e| AcpError::protocol(format!("failed to read skill content: {e}")))?;
    Ok(AgentSkillContent { skill, content })
}

/// A Skills page error with its stable code.
fn skill_page_error(
    base: AppCommandError,
    code: &str,
    detail: Option<String>,
) -> AppCommandError {
    crate::skills::coded_error(base, code, detail)
}

fn skill_page_input_error(error: AcpError) -> AppCommandError {
    use crate::skills::model::codes;
    skill_page_error(
        AppCommandError::invalid_input(error.to_string()),
        codes::SKILL_INVALID,
        None,
    )
}

/// Which agents read the directory a Skills page write went into.
fn skill_page_readers(
    ctx: &crate::skills::SkillsCtx,
    path: &Path,
    agent_type: AgentType,
) -> Vec<AgentType> {
    let readers = ctx.readers_of_entry(path);
    if readers.is_empty() {
        vec![agent_type]
    } else {
        readers
    }
}

/// Where a Skills page write goes: the agent's directories of the scope, in
/// its reading order, how it lays skills out, and — for each directory —
/// the other agents that read it too (global directories several agents
/// read, as the skills engine works them out; none for a project's).
pub(crate) struct SkillPageDirs {
    pub kind: SkillStorageKind,
    pub dirs: Vec<PathBuf>,
    /// Parallel to `dirs`: the OTHER agents reading each.
    pub shared_with: Vec<Vec<AgentType>>,
    /// Parallel to `dirs`: the agent CLI's own bundled skills (Codex's
    /// `skills/.system`, …) — never where a new skill goes.
    pub read_only: Vec<bool>,
}

/// Works out an agent's [`SkillPageDirs`] — called by the Skills page's save
/// and delete once they hold the skills lock (and by a preflight, which takes
/// none), so who reads each folder is what it is when the write happens, not
/// what it was when the request came in.
pub(crate) type SkillPageDirsFn<'a> =
    dyn Fn() -> Result<SkillPageDirs, AppCommandError> + Send + Sync + 'a;

impl SkillPageDirs {
    /// `dirs` of `agent_type`, each with the other agents of `ctx` that
    /// read it.
    pub(crate) fn with_readers(
        ctx: &crate::skills::SkillsCtx,
        agent_type: AgentType,
        kind: SkillStorageKind,
        dirs: Vec<PathBuf>,
    ) -> Self {
        let shared_with = dirs
            .iter()
            .map(|dir| {
                ctx.dir_info(dir)
                    .map(|info| {
                        info.readers
                            .iter()
                            .copied()
                            .filter(|a| *a != agent_type)
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .collect();
        let read_only = dirs
            .iter()
            .map(|dir| {
                is_read_only_skill_path(agent_type, dir)
                    || ctx
                        .dir_info(dir)
                        .is_some_and(|info| !info.read_only_for.is_empty())
            })
            .collect();
        Self {
            kind,
            dirs,
            shared_with,
            read_only,
        }
    }

    /// Where a new skill goes: the first folder only this agent reads that
    /// is not the agent CLI's own.
    fn own_dir(&self) -> Option<&PathBuf> {
        self.dirs
            .iter()
            .zip(&self.shared_with)
            .zip(&self.read_only)
            .find(|((_, others), read_only)| others.is_empty() && !**read_only)
            .map(|((dir, _), _)| dir)
    }

    /// The other agents reading the directory `entry` is in.
    fn others_reading(&self, entry: &Path) -> Vec<AgentType> {
        let Some(parent) = entry.parent() else {
            return Vec::new();
        };
        let key = crate::skills::fsio::normalize(parent);
        self.dirs
            .iter()
            .zip(&self.shared_with)
            .find(|(dir, _)| {
                crate::skills::fsio::same_path(&crate::skills::fsio::normalize(dir), &key)
            })
            .map(|(_, others)| others.clone())
            .unwrap_or_default()
    }
}

/// The agent's [`SkillPageDirs`] for a scope, from the environment Heph Work
/// runs in.
fn skill_page_dirs(
    ctx: &crate::skills::SkillsCtx,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: &str,
    workspace_path: Option<&str>,
) -> Result<SkillPageDirs, AppCommandError> {
    use crate::skills::model::codes;
    let Some(spec) = skill_storage_spec(agent_type) else {
        return Err(skill_page_error(
            AppCommandError::invalid_input(format!(
                "{agent_type} skills are not supported in Settings yet"
            )),
            codes::AGENT_UNSUPPORTED,
            None,
        ));
    };
    validate_skill_id(skill_id).map_err(skill_page_input_error)?;
    let dirs =
        scoped_skill_dirs(agent_type, scope, workspace_path).map_err(skill_page_input_error)?;
    Ok(match scope {
        AgentSkillScope::Global => SkillPageDirs::with_readers(ctx, agent_type, spec.kind, dirs),
        AgentSkillScope::Project => SkillPageDirs {
            kind: spec.kind,
            shared_with: vec![Vec::new(); dirs.len()],
            read_only: dirs
                .iter()
                .map(|dir| is_read_only_skill_path(agent_type, dir))
                .collect(),
            dirs,
        },
    })
}

fn agent_list(agents: &[AgentType]) -> String {
    agents
        .iter()
        .map(|a| a.as_wire().into_owned())
        .collect::<Vec<_>>()
        .join(",")
}

/// Create or save one of an agent's own skills (the Skills page).
///
/// Under the skills lock. Refused: a skill of the agent CLI itself
/// (`read_only_skill`); a write that would land, through a link, in Heph Work's
/// store (`store_link_read_only` — a pack's, Harness's or Custom skill is
/// changed in Heph Work, or copied into a Custom skill, never through an agent's
/// link); and, with `create`, an id that anything in the scope's directories
/// or in Heph Work's store already uses (`id_taken`). Without `create` (an older
/// client that cannot say which it means) an existing skill is updated, as
/// before. `SKILL.md` is replaced in one step.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_save_agent_skill_core(
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    workspace_path: Option<String>,
    layout: Option<AgentSkillLayout>,
    create: bool,
) -> Result<AgentSkillItem, AppCommandError> {
    let ctx = crate::skills::SkillsCtx::user();
    // Checked now (an unsupported agent, a bad id), and worked out again
    // under the lock.
    skill_page_dirs(&ctx, agent_type, scope, &skill_id, workspace_path.as_deref())?;
    let id = skill_id.clone();
    let target = move || {
        skill_page_dirs(
            &crate::skills::SkillsCtx::user(),
            agent_type,
            scope,
            &id,
            workspace_path.as_deref(),
        )
    };
    acp_save_agent_skill_in(
        &ctx,
        emitter,
        agent_type,
        scope,
        skill_id,
        content,
        &target,
        layout,
        create,
    )
    .await
}

/// [`acp_save_agent_skill_core`] into the directories `target` names, with
/// the store, lock and agents of `ctx`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acp_save_agent_skill_in(
    ctx: &crate::skills::SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    target: &SkillPageDirsFn<'_>,
    layout: Option<AgentSkillLayout>,
    create: bool,
) -> Result<AgentSkillItem, AppCommandError> {
    use crate::skills::model::codes;
    let id = validate_skill_id(&skill_id).map_err(skill_page_input_error)?;
    let store = ctx.store.clone();

    let _guard = ctx.lock().await.map_err(AppCommandError::from)?;

    // Who reads which folder, as it is now that no other writer can change
    // anything.
    let target = target()?;
    if target.dirs.is_empty() {
        return Err(skill_page_input_error(AcpError::protocol(
            "no skill directory resolved for this agent",
        )));
    }
    // A new skill goes into the first directory only this agent reads (Cline:
    // `~/.cline/skills`, not the `~/.agents/skills` it reads first), never a
    // folder of the agent CLI's own: never where it would show up for other
    // agents unasked, nor where the agent's CLI keeps its bundled skills.
    let own_dir = target.own_dir().cloned();
    let SkillPageDirs {
        kind,
        dirs,
        shared_with,
        read_only,
    } = target;

    if create {
        let flat = matches!(kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
        let taken = dirs
            .iter()
            .flat_map(|dir| {
                let mut candidates = vec![dir.join(&id)];
                if flat {
                    candidates.push(dir.join(format!("{id}.md")));
                }
                candidates
            })
            .chain(std::iter::once(store.join(&id)))
            .find(|path| fs::symlink_metadata(path).is_ok());
        if let Some(path) = taken {
            return Err(skill_page_error(
                AppCommandError::already_exists(format!(
                    "a skill named '{id}' already exists at {}",
                    path.display()
                )),
                codes::ID_TAKEN,
                Some(path.to_string_lossy().into_owned()),
            ));
        }
    }

    let existing = locate_existing_skill_across_dirs(&dirs, kind, &id, scope);
    if let Some(ref item) = existing {
        let in_read_only_dir = Path::new(&item.path).parent().is_some_and(|parent| {
            dirs.iter()
                .zip(&read_only)
                .any(|(dir, read_only)| *read_only && dir.as_path() == parent)
        });
        if in_read_only_dir || is_read_only_skill_path(agent_type, Path::new(&item.path)) {
            return Err(skill_page_error(
                AppCommandError::permission_denied(format!(
                    "skill '{id}' is a built-in system skill and cannot be modified"
                )),
                codes::READ_ONLY_SKILL,
                None,
            ));
        }
    }
    let mut skill = if let Some(item) = existing {
        item
    } else {
        let Some(preferred_dir) = own_dir else {
            // Every folder is read by other agents too, or is the CLI's own.
            let mut others: Vec<AgentType> = shared_with.into_iter().flatten().collect();
            others.sort();
            others.dedup();
            return Err(skill_page_error(
                AppCommandError::invalid_input(format!(
                    "{agent_type} has no skill folder of its own to put a new skill in (other agents read {}: {})",
                    dirs[0].display(),
                    agent_list(&others)
                )),
                codes::NO_OWN_DIRECTORY,
                Some(agent_list(&others)),
            ));
        };
        let new_layout = match kind {
            SkillStorageKind::SkillDirectoryOnly => AgentSkillLayout::SkillDirectory,
            SkillStorageKind::SkillDirectoryOrMarkdownFile => {
                layout.unwrap_or(AgentSkillLayout::MarkdownFile)
            }
        };
        let skill_path = match new_layout {
            AgentSkillLayout::SkillDirectory => preferred_dir.join(&id),
            AgentSkillLayout::MarkdownFile => preferred_dir.join(format!("{id}.md")),
        };
        build_skill_item(id.clone(), scope, new_layout, skill_path)
    };

    let skill_path = PathBuf::from(&skill.path);
    let content_path = skill_content_path(skill.layout, &skill_path);
    // Through a link into Heph Work's store, the write would change Heph Work's copy
    // for every agent linked to it.
    if crate::skills::fsio::resolves_into(&content_path, &store) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "'{id}' is Heph Work's skill, linked here from its skill store; change it in Heph Work, or copy it into a Custom skill"
            )),
            codes::STORE_LINK_READ_ONLY,
            Some(content_path.to_string_lossy().into_owned()),
        ));
    }

    let io_failure = |what: &str, err: std::io::Error| {
        skill_page_error(
            AppCommandError::io_error(format!("{what}: {err}")),
            codes::IO_ERROR,
            Some(err.to_string()),
        )
    };
    if skill.layout == AgentSkillLayout::SkillDirectory {
        fs::create_dir_all(&skill_path)
            .map_err(|e| io_failure("failed to create skill directory", e))?;
    } else if let Some(parent) = content_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| io_failure("failed to create skill parent directory", e))?;
    }

    crate::skills::fsio::write_content_atomic(&content_path, content.as_bytes())
        .map_err(|e| io_failure("failed to write skill content", e))?;

    skill.description = read_skill_description(&content_path);
    crate::skills::world::annotate_items(&store, std::slice::from_mut(&mut skill));
    crate::skills::announce(
        emitter,
        [crate::skills::model::ChangedKind::AgentSkills],
        skill_page_readers(ctx, &skill_path, agent_type),
    );
    Ok(skill)
}

/// [`acp_save_agent_skill_core`] with the older arguments (an update when the
/// skill exists), announcing nothing — what this module's tests call.
#[cfg(test)]
pub async fn acp_save_agent_skill(
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    content: String,
    workspace_path: Option<String>,
    layout: Option<AgentSkillLayout>,
) -> Result<AgentSkillItem, AcpError> {
    acp_save_agent_skill_core(
        &EventEmitter::Noop,
        agent_type,
        scope,
        skill_id,
        content,
        workspace_path,
        layout,
        false,
    )
    .await
    .map_err(|e| AcpError::protocol(e.message))
}

/// What deleting one of an agent's skills does — or, with `preflight`,
/// would do (snake_case on the wire).
#[derive(Debug, Clone, Serialize)]
pub struct SkillPageDeleteResult {
    /// The entry was deleted (`false` for a preflight).
    pub deleted: bool,
    /// The entry: a folder, a flat `.md`, a link or a broken link.
    pub path: String,
    /// `folder` | `file` | `link` | `broken_link`.
    pub kind: &'static str,
    /// The OTHER agents that read the directory it is in, and lose it too.
    pub shared_with: Vec<AgentType>,
    /// Present iff `shared_with` is not empty: the acknowledgement of exactly
    /// these effects, to send back with the real delete.
    pub ack: Option<String>,
}

/// How a Skills page delete is confirmed: the same discipline as
/// `skills_apply_links` — a delete in a directory other agents read needs the
/// `ack` its preflight returned.
#[derive(Debug, Clone, Default)]
pub(crate) struct SkillPageDeleteConfirm {
    pub preflight: bool,
    pub ack: Option<String>,
}

/// Delete one of an agent's skills (the Skills page), under the skills lock.
/// An entry that is a link — Heph Work's or not — loses only the link; a broken
/// link under the name can be deleted too. A skill of the agent CLI itself is
/// refused (`read_only_skill`). In a directory other agents read, every one
/// of them loses it: the real delete then needs the `ack` of a preflight
/// (`acknowledgement_required`, or `effects_changed` when the effects are no
/// longer those acknowledged; `i18n_params.detail` = those agents).
pub(crate) async fn acp_delete_agent_skill_core(
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
    confirm: SkillPageDeleteConfirm,
) -> Result<SkillPageDeleteResult, AppCommandError> {
    let ctx = crate::skills::SkillsCtx::user();
    // Checked now, and worked out again under the lock.
    skill_page_dirs(&ctx, agent_type, scope, &skill_id, workspace_path.as_deref())?;
    let id = skill_id.clone();
    let target = move || {
        skill_page_dirs(
            &crate::skills::SkillsCtx::user(),
            agent_type,
            scope,
            &id,
            workspace_path.as_deref(),
        )
    };
    acp_delete_agent_skill_in(&ctx, emitter, agent_type, scope, skill_id, &target, confirm).await
}

/// [`acp_delete_agent_skill_core`] in the directories `target` names, with
/// the store, lock and agents of `ctx`.
pub(crate) async fn acp_delete_agent_skill_in(
    ctx: &crate::skills::SkillsCtx,
    emitter: &EventEmitter,
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    target: &SkillPageDirsFn<'_>,
    confirm: SkillPageDeleteConfirm,
) -> Result<SkillPageDeleteResult, AppCommandError> {
    use crate::skills::model::codes;
    let id = validate_skill_id(&skill_id).map_err(skill_page_input_error)?;

    // A preflight reads; the real delete holds the lock from here on.
    let _guard = if confirm.preflight {
        None
    } else {
        Some(ctx.lock().await.map_err(AppCommandError::from)?)
    };
    // Who reads the folder, as it is now: the `ack` is checked against the
    // agents that lose the skill at the moment it goes, not those of when
    // the request came in (another agent may have started reading the
    // folder while this one waited for the lock).
    let target = target()?;

    let skill_path = match locate_existing_skill_across_dirs(&target.dirs, target.kind, &id, scope)
    {
        Some(skill) => PathBuf::from(skill.path),
        None => target
            .dirs
            .iter()
            .map(|dir| dir.join(&id))
            .find(|path| {
                fs::symlink_metadata(path)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(false)
            })
            .ok_or_else(|| {
                skill_page_error(
                    AppCommandError::not_found(format!("skill not found: {id}")),
                    codes::NOT_FOUND,
                    None,
                )
            })?,
    };
    if is_read_only_skill_path(agent_type, &skill_path) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "skill '{id}' is a built-in system skill and cannot be deleted"
            )),
            codes::READ_ONLY_SKILL,
            None,
        ));
    }
    // A Harness plugin's member skill changes only with the plugin.
    if let Some(plugin) = crate::skills::owned::plugin_of_entry(ctx, &skill_path) {
        return Err(skill_page_error(
            AppCommandError::permission_denied(format!(
                "'{id}' is the Harness plugin {plugin}'s skill; it changes only with the plugin"
            )),
            codes::PLUGIN_OWNED,
            Some(plugin),
        ));
    }
    let kind = match crate::skills::link::inspect(&skill_path) {
        crate::skills::link::RawEntry::Link { resolved: None, .. } => "broken_link",
        crate::skills::link::RawEntry::Link { .. } => "link",
        crate::skills::link::RawEntry::Dir => "folder",
        _ => "file",
    };
    let mut others = target.others_reading(&skill_path);
    others.sort();
    others.dedup();
    let token = (!others.is_empty()).then(|| {
        crate::commands::mcp_engine::fsio::sha256_hex(
            format!(
                "skills-page-delete/1\n{}\n{}\n{kind}\n{}",
                agent_type.as_wire(),
                skill_path.to_string_lossy(),
                agent_list(&others)
            )
            .as_bytes(),
        )
    });
    let mut result = SkillPageDeleteResult {
        deleted: false,
        path: skill_path.to_string_lossy().into_owned(),
        kind,
        shared_with: others.clone(),
        ack: token.clone(),
    };
    if confirm.preflight {
        return Ok(result);
    }
    if let Some(token) = &token {
        if confirm.ack.as_deref() != Some(token.as_str()) {
            let code = if confirm.ack.is_some() {
                codes::EFFECTS_CHANGED
            } else {
                codes::ACKNOWLEDGEMENT_REQUIRED
            };
            return Err(skill_page_error(
                AppCommandError::invalid_input(format!(
                    "{} is in a folder {} also read: deleting it deletes it for them too. Preflight the delete and send back its ack",
                    skill_path.display(),
                    agent_list(&others)
                )),
                code,
                Some(agent_list(&others)),
            ));
        }
    }
    let readers = skill_page_readers(ctx, &skill_path, agent_type);
    remove_skill_entry(&skill_path).map_err(|e| {
        skill_page_error(
            AppCommandError::io_error(format!("failed to delete skill entry: {e}")),
            codes::REMOVE_FAILED,
            Some(e.to_string()),
        )
    })?;
    // Heph Work's link or copy: off the record too.
    let mut record = crate::skills::record::LinkRecord::load(&ctx.store);
    let was_managed = record.remove(&skill_path).is_some();
    if was_managed {
        if let Err(err) = record.save(&ctx.store) {
            tracing::warn!("[Skills] could not update the link record: {err}");
        }
    }
    let mut kinds = vec![crate::skills::model::ChangedKind::AgentSkills];
    if was_managed {
        kinds.push(crate::skills::model::ChangedKind::Links);
    }
    crate::skills::announce(emitter, kinds, readers);
    result.deleted = true;
    Ok(result)
}

/// [`acp_delete_agent_skill_core`] announcing nothing — what this module's
/// tests call.
#[cfg(test)]
pub async fn acp_delete_agent_skill(
    agent_type: AgentType,
    scope: AgentSkillScope,
    skill_id: String,
    workspace_path: Option<String>,
) -> Result<(), AcpError> {
    acp_delete_agent_skill_core(
        &EventEmitter::Noop,
        agent_type,
        scope,
        skill_id,
        workspace_path,
        SkillPageDeleteConfirm::default(),
    )
    .await
    .map(|_| ())
    .map_err(|e| AcpError::protocol(e.message))
}

/// The Skills page's three commands as the desktop registers them. The
/// shared functions above take no app handle; these add what the page can
/// pass beside the older arguments (`include_broken`, `create`) and announce
/// `skills://changed`.
#[cfg(feature = "tauri-runtime")]
pub mod skill_page {
    use super::*;

    #[tauri::command]
    pub async fn acp_list_agent_skills(
        agent_type: AgentType,
        workspace_path: Option<String>,
        include_broken: Option<bool>,
    ) -> Result<AgentSkillsListResult, AcpError> {
        super::acp_list_agent_skills_with(
            agent_type,
            workspace_path,
            include_broken.unwrap_or(false),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    #[tauri::command]
    pub async fn acp_save_agent_skill(
        agent_type: AgentType,
        scope: AgentSkillScope,
        skill_id: String,
        content: String,
        workspace_path: Option<String>,
        layout: Option<AgentSkillLayout>,
        create: Option<bool>,
        app: tauri::AppHandle,
    ) -> Result<AgentSkillItem, AppCommandError> {
        super::acp_save_agent_skill_core(
            &EventEmitter::from_app(&app),
            agent_type,
            scope,
            skill_id,
            content,
            workspace_path,
            layout,
            create.unwrap_or(false),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    #[tauri::command]
    pub async fn acp_delete_agent_skill(
        agent_type: AgentType,
        scope: AgentSkillScope,
        skill_id: String,
        workspace_path: Option<String>,
        preflight: Option<bool>,
        ack: Option<String>,
        app: tauri::AppHandle,
    ) -> Result<SkillPageDeleteResult, AppCommandError> {
        super::acp_delete_agent_skill_core(
            &EventEmitter::from_app(&app),
            agent_type,
            scope,
            skill_id,
            workspace_path,
            SkillPageDeleteConfirm {
                preflight: preflight.unwrap_or(false),
                ack,
            },
        )
        .await
    }
}

/// The plugins OpenCode's global config declares (`plugins`, plus 1.x
/// `plugin` entries). OpenCode 2 installs package plugins itself when a
/// session starts, so this lists declarations; it checks no cache.
pub(crate) async fn opencode_list_plugins_core() -> Result<PluginList, AcpError> {
    opencode_plugins::list_plugins().map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_list_plugins() -> Result<PluginList, AcpError> {
    opencode_list_plugins_core().await
}

pub(crate) async fn opencode_provider_catalog_core(
    data_dir: &Path,
    force_refresh: bool,
) -> Vec<crate::acp::opencode_catalog::CatalogProvider> {
    crate::acp::opencode_catalog::provider_catalog(data_dir, force_refresh).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_provider_catalog(
    force_refresh: Option<bool>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<crate::acp::opencode_catalog::CatalogProvider>, AcpError> {
    let data_dir = app_handle
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."));
    Ok(opencode_provider_catalog_core(&data_dir, force_refresh.unwrap_or(false)).await)
}

/// The official codex model catalog (full `ModelInfo` entries), sourced at
/// runtime from the codex Heph Work actually launches (cache + bundled fallback),
/// used by the settings editor for the official list, "quick-add official", and
/// as the clone template for custom entries' heavy required fields.
pub(crate) async fn codex_bundled_catalog_core(force_refresh: bool) -> Vec<serde_json::Value> {
    crate::acp::codex_catalog_source::runtime_catalog(force_refresh).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_bundled_catalog(
    force_refresh: Option<bool>,
) -> Result<Vec<serde_json::Value>, AcpError> {
    Ok(codex_bundled_catalog_core(force_refresh.unwrap_or(false)).await)
}

/// Declare `spec` in OpenCode's `plugins`; OpenCode installs a package plugin
/// the next time a session starts.
pub(crate) async fn opencode_add_plugin_core(spec: String) -> Result<PluginList, AcpError> {
    opencode_plugins::add_plugin(&spec).map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_add_plugin(spec: String) -> Result<PluginList, AcpError> {
    opencode_add_plugin_core(spec).await
}

/// Remove every declaration of `spec` from OpenCode's plugin lists.
pub(crate) async fn opencode_remove_plugin_core(spec: String) -> Result<PluginList, AcpError> {
    opencode_plugins::remove_plugin(&spec).map_err(AcpError::Protocol)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn opencode_remove_plugin(spec: String) -> Result<PluginList, AcpError> {
    opencode_remove_plugin_core(spec).await
}

// ─── Codex Device Code OAuth ───

const CODEX_OAUTH_ISSUER: &str = "https://auth.openai.com";
const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDeviceCodeResponse {
    pub user_code: String,
    pub verification_url: String,
    pub device_auth_id: String,
    pub interval: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDeviceCodePollResult {
    pub status: String,
    pub message: Option<String>,
    pub id_token: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub account_id: Option<String>,
}

#[derive(Deserialize)]
struct DeviceCodeUserCodeResp {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(
        default = "default_interval",
        deserialize_with = "deserialize_interval"
    )]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

fn extract_jwt_account_id(jwt: &str) -> Option<String> {
    let payload = jwt.split('.').nth(1)?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, payload).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    value
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn deserialize_interval<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de;
    let value = serde_json::Value::deserialize(deserializer)?;
    match &value {
        serde_json::Value::Number(n) => n
            .as_u64()
            .ok_or_else(|| de::Error::custom(format!("invalid interval number: {n}"))),
        serde_json::Value::String(s) => s.trim().parse::<u64>().map_err(de::Error::custom),
        _ => Err(de::Error::custom(format!(
            "unexpected interval type: {value}"
        ))),
    }
}

#[derive(Deserialize)]
struct DeviceCodeTokenResp {
    authorization_code: String,
    #[allow(dead_code)]
    code_challenge: String,
    code_verifier: String,
}

#[derive(Deserialize)]
struct OAuthTokenResp {
    id_token: String,
    access_token: String,
    refresh_token: String,
}

pub(crate) async fn codex_request_device_code_core() -> Result<CodexDeviceCodeResponse, AcpError> {
    let client = reqwest::Client::new();
    let url = format!("{CODEX_OAUTH_ISSUER}/api/accounts/deviceauth/usercode");
    let body = serde_json::json!({ "client_id": CODEX_OAUTH_CLIENT_ID });

    let resp = client
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("device code request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AcpError::protocol(format!(
            "device code request returned {status}: {text}"
        )));
    }

    let raw_body = resp
        .text()
        .await
        .map_err(|e| AcpError::protocol(format!("read device code response failed: {e}")))?;
    let uc: DeviceCodeUserCodeResp = serde_json::from_str(&raw_body).map_err(|e| {
        AcpError::protocol(format!(
            "parse device code response failed: {e} | body: {raw_body}"
        ))
    })?;

    Ok(CodexDeviceCodeResponse {
        user_code: uc.user_code,
        verification_url: format!("{CODEX_OAUTH_ISSUER}/codex/device"),
        device_auth_id: uc.device_auth_id,
        interval: uc.interval,
    })
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_request_device_code() -> Result<CodexDeviceCodeResponse, AcpError> {
    codex_request_device_code_core().await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn codex_poll_device_code(
    device_auth_id: String,
    user_code: String,
) -> Result<CodexDeviceCodePollResult, AcpError> {
    codex_poll_device_code_core(device_auth_id, user_code).await
}

pub(crate) async fn codex_poll_device_code_core(
    device_auth_id: String,
    user_code: String,
) -> Result<CodexDeviceCodePollResult, AcpError> {
    let client = reqwest::Client::new();
    let poll_url = format!("{CODEX_OAUTH_ISSUER}/api/accounts/deviceauth/token");
    let poll_body = serde_json::json!({
        "device_auth_id": device_auth_id,
        "user_code": user_code,
    });

    let resp = client
        .post(&poll_url)
        .json(&poll_body)
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("device code poll failed: {e}")))?;

    if !resp.status().is_success() {
        return Ok(CodexDeviceCodePollResult {
            status: "pending".into(),
            message: None,
            id_token: None,
            access_token: None,
            refresh_token: None,
            account_id: None,
        });
    }

    let code_resp: DeviceCodeTokenResp = resp
        .json()
        .await
        .map_err(|e| AcpError::protocol(format!("parse poll response failed: {e}")))?;

    let redirect_uri = format!("{CODEX_OAUTH_ISSUER}/deviceauth/callback");
    let token_url = format!("{CODEX_OAUTH_ISSUER}/oauth/token");

    let token_resp = client
        .post(&token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
            urlencoding::encode(&code_resp.authorization_code),
            urlencoding::encode(&redirect_uri),
            urlencoding::encode(CODEX_OAUTH_CLIENT_ID),
            urlencoding::encode(&code_resp.code_verifier),
        ))
        .send()
        .await
        .map_err(|e| AcpError::protocol(format!("token exchange failed: {e}")))?;

    if !token_resp.status().is_success() {
        let status = token_resp.status();
        let text = token_resp.text().await.unwrap_or_default();
        return Ok(CodexDeviceCodePollResult {
            status: "error".into(),
            message: Some(format!("token exchange returned {status}: {text}")),
            id_token: None,
            access_token: None,
            refresh_token: None,
            account_id: None,
        });
    }

    let tokens: OAuthTokenResp = token_resp
        .json()
        .await
        .map_err(|e| AcpError::protocol(format!("parse token response failed: {e}")))?;

    let account_id = extract_jwt_account_id(&tokens.id_token).unwrap_or_default();

    Ok(CodexDeviceCodePollResult {
        status: "success".into(),
        message: None,
        id_token: Some(tokens.id_token),
        access_token: Some(tokens.access_token),
        refresh_token: Some(tokens.refresh_token),
        account_id: Some(account_id),
    })
}

#[cfg(test)]
mod opencode_skills_tests {
    use super::*;

    fn write_skill(root: &Path, id: &str, body: &str) {
        fs::create_dir_all(root.join(id)).unwrap();
        fs::write(root.join(id).join("SKILL.md"), body).unwrap();
    }

    /// OpenCode 2 reads skills under its own config directory — which follows
    /// `OPENCODE_CONFIG_DIR`, then `XDG_CONFIG_HOME` — from both `skills/` and
    /// `skill/`, besides the shared `~/.agents/skills`; in a project from
    /// `.opencode/skills`, `.opencode/skill` and `.agents/skills`.
    #[test]
    fn opencode_skill_roots_follow_its_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let (xdg, own) = (tmp.path().join("xdg"), tmp.path().join("own"));
        // `~/.agents/skills` is read under `temp_env`'s lock, like the spec:
        // another test may be pointing HOME at a home of its own meanwhile.
        let shared = || home_dir_or_default().join(".agents").join("skills");
        temp_env::with_vars(
            [
                ("OPENCODE_CONFIG_DIR", None::<&Path>),
                ("XDG_CONFIG_HOME", Some(xdg.as_path())),
            ],
            || {
                let shared = shared();
                let spec = skill_storage_spec(AgentType::OpenCode).expect("OpenCode has a store");
                assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
                assert_eq!(
                    spec.global_dirs,
                    vec![
                        xdg.join("opencode").join("skills"),
                        xdg.join("opencode").join("skill"),
                        shared.clone(),
                    ]
                );
                assert_eq!(
                    spec.project_rel_dirs,
                    vec![".opencode/skills", ".opencode/skill", ".agents/skills"]
                );
            },
        );
        temp_env::with_vars(
            [
                ("OPENCODE_CONFIG_DIR", Some(own.as_path())),
                ("XDG_CONFIG_HOME", Some(xdg.as_path())),
            ],
            || {
                let shared = shared();
                let spec = skill_storage_spec(AgentType::OpenCode).expect("OpenCode has a store");
                assert_eq!(
                    spec.global_dirs,
                    vec![own.join("skills"), own.join("skill"), shared.clone()]
                );
            },
        );
    }

    /// Project skills: bundles and flat `<id>.md` files from every directory
    /// OpenCode reads, and new skills as bundles in `.opencode/skills`.
    #[tokio::test]
    async fn opencode_project_skills_take_bundles_and_flat_files_from_each_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("repo");
        let config = tmp.path().join("config");
        // A home of the test's own too: a save consults Heph Work's skill store.
        let home = tmp.path().join("home");
        temp_env::async_with_vars(
            [
                ("OPENCODE_CONFIG_DIR", Some(config.as_path())),
                ("HOME", Some(home.as_path())),
                ("USERPROFILE", Some(home.as_path())),
            ],
            async {
            write_skill(&workspace.join(".opencode/skills"), "bundle", "a bundle");
            fs::create_dir_all(workspace.join(".opencode/skill")).unwrap();
            fs::write(workspace.join(".opencode/skill/flat.md"), "a flat file").unwrap();
            write_skill(&workspace.join(".agents/skills"), "shared", "shared");
            let ws = workspace.to_string_lossy().into_owned();

            let dirs = scoped_skill_dirs(AgentType::OpenCode, AgentSkillScope::Project, Some(&ws))
                .unwrap();
            assert_eq!(
                dirs,
                vec![
                    workspace.join(".opencode/skills"),
                    workspace.join(".opencode/skill"),
                    workspace.join(".agents/skills"),
                ]
            );
            let kind = SkillStorageKind::SkillDirectoryOrMarkdownFile;
            let mut found: Vec<(String, AgentSkillLayout)> = dirs
                .iter()
                .flat_map(|dir| list_skills_from_dir(AgentSkillScope::Project, dir, kind).unwrap())
                .map(|skill| (skill.id, skill.layout))
                .collect();
            found.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                found,
                vec![
                    ("bundle".to_string(), AgentSkillLayout::SkillDirectory),
                    ("flat".to_string(), AgentSkillLayout::MarkdownFile),
                    ("shared".to_string(), AgentSkillLayout::SkillDirectory),
                ]
            );

            let saved = acp_save_agent_skill(
                AgentType::OpenCode,
                AgentSkillScope::Project,
                "new-skill".into(),
                "---\nname: new-skill\ndescription: Test\n---\nbody".into(),
                Some(ws.clone()),
                Some(AgentSkillLayout::SkillDirectory),
            )
            .await
            .unwrap();
            assert_eq!(
                Path::new(&saved.path),
                workspace.join(".opencode/skills/new-skill")
            );
            assert!(workspace
                .join(".opencode/skills/new-skill/SKILL.md")
                .is_file());

            // A flat skill is found where it lives and edited in place.
            let edited = acp_save_agent_skill(
                AgentType::OpenCode,
                AgentSkillScope::Project,
                "flat".into(),
                "edited".into(),
                Some(ws),
                None,
            )
            .await
            .unwrap();
            assert_eq!(edited.layout, AgentSkillLayout::MarkdownFile);
            assert_eq!(
                fs::read_to_string(workspace.join(".opencode/skill/flat.md")).unwrap(),
                "edited"
            );
            assert!(
                !config.exists(),
                "project skills never touch the config dir"
            );
        })
        .await;
    }
}

#[cfg(test)]
mod zcode_skills_tests {
    use super::*;

    fn write_skill(root: &Path, id: &str, body: &str) {
        fs::create_dir_all(root.join(id)).unwrap();
        fs::write(root.join(id).join("SKILL.md"), body).unwrap();
    }

    /// The ZCode runtime reads user skills from the home Node's `os.homedir()`
    /// names, `HOME` or on Windows `USERPROFILE`, and ignores `ZCODE_HOME`, so
    /// the managed stores follow that variable and not `ZCODE_HOME`. On
    /// Windows this also proves `USERPROFILE` wins over the profile folder
    /// `dirs::home_dir()` would have named.
    #[test]
    fn zcode_skill_roots_hang_off_the_os_home_not_zcode_home() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, relocated) = (tmp.path().join("home"), tmp.path().join("relocated"));
        temp_env::with_vars(
            [
                (CHILD_HOME_KEY, Some(&home)),
                ("ZCODE_HOME", Some(&relocated)),
            ],
            || {
                let spec = skill_storage_spec(AgentType::ZCode).expect("ZCode declares a store");
                assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOnly);
                assert_eq!(
                    spec.global_dirs,
                    vec![
                        home.join(".zcode").join("skills"),
                        home.join(".agents").join("skills"),
                    ]
                );
                assert_eq!(
                    spec.project_rel_dirs,
                    vec![".zcode/skills", ".agents/skills"]
                );
            },
        );
    }

    /// Node falls back to the account's home only when the variable is unset;
    /// an empty one is treated the same, since it names no folder to manage.
    #[test]
    fn zcode_home_is_the_home_variable_or_the_account_home() {
        let account = account_home_dir().unwrap_or_else(home_dir_or_default);
        assert_eq!(node_home_from(None), account);
        assert_eq!(node_home_from(Some("".into())), account);
        let pinned = std::env::temp_dir().join("heph-work-zcode-home");
        assert_eq!(node_home_from(Some(pinned.clone().into())), pinned);
    }

    #[tokio::test]
    async fn zcode_skills_manage_directory_bundles_in_native_then_shared_order() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join(".zcode");
        let relocated = tmp.path().join("relocated");
        temp_env::async_with_vars(
            [
                (CHILD_HOME_KEY, Some(tmp.path())),
                ("ZCODE_HOME", Some(relocated.as_path())),
            ],
            async {
                let shared = tmp.path().join(".agents/skills");
                let native_skills = native.join("skills");
                write_skill(&native_skills, "duplicate", "native");
                write_skill(&shared, "duplicate", "shared");
                write_skill(&shared, "shared-only", "shared only");
                write_skill(&relocated.join("skills"), "relocated-only", "menu only");
                fs::write(native_skills.join("flat.md"), "not a directory bundle").unwrap();
                fs::create_dir_all(native.join("cli")).unwrap();
                let config = r#"{"skills":{"disabled":{"enable":false}},"other":"preserve"}"#;
                fs::write(native.join("cli/config.json"), config).unwrap();
                let plugin = native.join("cli/plugins/cache/market/plugin/1.0.0/skills");
                write_skill(&plugin, "plugin-owned", "plugin bytes");

                let listed = acp_list_agent_skills(AgentType::ZCode, None).await.unwrap();
                assert!(listed.supported);
                assert_eq!(listed.locations[0].path, native_skills.to_string_lossy());
                let mut ids: Vec<_> = listed.skills.iter().map(|s| s.id.as_str()).collect();
                ids.sort_unstable();
                assert_eq!(
                    ids,
                    vec!["duplicate", "shared-only"],
                    "flat files, plugin caches and $ZCODE_HOME/skills stay out"
                );
                let duplicate = listed.skills.iter().find(|s| s.id == "duplicate").unwrap();
                assert_eq!(Path::new(&duplicate.path), native_skills.join("duplicate"));

                let saved = acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    "---\nname: new-skill\ndescription: Test\n---\nbody".into(),
                    None,
                    Some(AgentSkillLayout::MarkdownFile),
                )
                .await
                .unwrap();
                assert_eq!(saved.layout, AgentSkillLayout::SkillDirectory);
                assert_eq!(Path::new(&saved.path), native_skills.join("new-skill"));
                assert!(native_skills.join("new-skill/SKILL.md").is_file());
                assert!(
                    !shared.join("new-skill").exists(),
                    "installs use the native store"
                );
                assert!(
                    !relocated.join("skills/new-skill").exists(),
                    "installs never follow ZCODE_HOME"
                );
                let read = acp_read_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    None,
                )
                .await
                .unwrap();
                assert!(read.content.ends_with("body"));
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    "edited".into(),
                    None,
                    None,
                )
                .await
                .unwrap();
                assert_eq!(
                    fs::read_to_string(native_skills.join("new-skill/SKILL.md")).unwrap(),
                    "edited"
                );
                acp_delete_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Global,
                    "new-skill".into(),
                    None,
                )
                .await
                .unwrap();
                assert!(!native_skills.join("new-skill").exists());
                assert_eq!(
                    fs::read_to_string(shared.join("duplicate/SKILL.md")).unwrap(),
                    "shared"
                );
                assert_eq!(
                    fs::read_to_string(native.join("cli/config.json")).unwrap(),
                    config
                );
                assert_eq!(
                    fs::read_to_string(plugin.join("plugin-owned/SKILL.md")).unwrap(),
                    "plugin bytes"
                );
            },
        )
        .await;
    }

    #[tokio::test]
    async fn zcode_native_skill_crud_does_not_rewrite_cli_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let native = tmp.path().join(".zcode");
        fs::create_dir_all(native.join("cli")).unwrap();
        let config = r#"{"skills":{"keep-disabled":{"enable":false}}}"#;
        fs::write(native.join("cli/config.json"), config).unwrap();
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path()))], async {
            let id = "heph-work-zcode-crud-fixture";
            // An existing bundle is saved in place, whatever layout is asked for.
            write_skill(&native.join("skills"), id, "before");
            let skill = acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                id.into(),
                "body".into(),
                None,
                Some(AgentSkillLayout::MarkdownFile),
            )
            .await
            .unwrap();
            assert_eq!(skill.layout, AgentSkillLayout::SkillDirectory);
            assert_eq!(Path::new(&skill.path), native.join("skills").join(id));
            let listed = acp_list_agent_skills(AgentType::ZCode, None).await.unwrap();
            assert!(listed.skills.iter().any(|s| s.id == id));
            let content =
                acp_read_agent_skill(AgentType::ZCode, AgentSkillScope::Global, id.into(), None)
                    .await
                    .unwrap();
            assert_eq!(content.content, "body");
            acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                id.into(),
                "edited".into(),
                None,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                fs::read_to_string(native.join("skills").join(id).join("SKILL.md")).unwrap(),
                "edited"
            );
            acp_delete_agent_skill(AgentType::ZCode, AgentSkillScope::Global, id.into(), None)
                .await
                .unwrap();
            assert!(!native.join("skills").join(id).exists());
            assert_eq!(
                fs::read_to_string(native.join("cli/config.json")).unwrap(),
                config
            );
        })
        .await;
    }

    /// Project skills are created in the session cwd's `.zcode/skills`, never
    /// at the Git root. A skill only in `.agents/skills` is edited where it is,
    /// and with a copy in each folder the `.zcode` one, which the runtime
    /// loads, is the one listed and edited.
    #[tokio::test]
    async fn zcode_project_skills_live_in_the_session_cwd_with_the_runtimes_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("repo/nested");
        let native = workspace.join(".zcode/skills");
        let shared = workspace.join(".agents/skills");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(tmp.path().join("repo/.git")).unwrap();
        write_skill(&shared, "shared-only", "shared");
        write_skill(&native, "both", "native copy");
        write_skill(&shared, "both", "shared copy");
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path().join("home")))], async {
            let workspace_arg = Some(workspace.to_string_lossy().into_owned());
            let save = |id: &'static str, body: &'static str| {
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Project,
                    id.into(),
                    body.into(),
                    workspace_arg.clone(),
                    None,
                )
            };
            let saved = save("project-test", "project").await.unwrap();
            assert_eq!(Path::new(&saved.path), native.join("project-test"));
            assert!(!tmp.path().join("repo/.zcode/skills/project-test").exists());
            assert!(!shared.join("project-test").exists());

            let listed = acp_list_agent_skills(AgentType::ZCode, workspace_arg.clone())
                .await
                .unwrap();
            let project_path = |id: &str| {
                listed
                    .skills
                    .iter()
                    .find(|s| s.scope == AgentSkillScope::Project && s.id == id)
                    .map(|s| PathBuf::from(&s.path))
            };
            assert_eq!(
                project_path("project-test"),
                Some(native.join("project-test"))
            );
            assert_eq!(
                project_path("shared-only"),
                Some(shared.join("shared-only"))
            );
            assert_eq!(project_path("both"), Some(native.join("both")));

            save("shared-only", "edited shared").await.unwrap();
            assert_eq!(
                fs::read_to_string(shared.join("shared-only/SKILL.md")).unwrap(),
                "edited shared"
            );
            assert!(!native.join("shared-only").exists());
            save("both", "edited native").await.unwrap();
            assert_eq!(
                fs::read_to_string(native.join("both/SKILL.md")).unwrap(),
                "edited native"
            );
            assert_eq!(
                fs::read_to_string(shared.join("both/SKILL.md")).unwrap(),
                "shared copy"
            );

            assert!(acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "bad".into(),
                "body".into(),
                None,
                None,
            )
            .await
            .is_err());
            assert!(acp_save_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Global,
                "../escape".into(),
                "body".into(),
                None,
                None,
            )
            .await
            .is_err());
            acp_delete_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "project-test".into(),
                workspace_arg,
            )
            .await
            .unwrap();
            assert!(!native.join("project-test").exists());
        })
        .await;
    }

    /// The runtime scans `.zcode/skills` then `.agents/skills` in every folder
    /// from the cwd up to the nearest `.git`, nearest first, and in the cwd
    /// alone without one. A parent folder's skill is listed and edited where
    /// it is, an id lists its nearest copy, and new skills still go to the cwd.
    #[tokio::test]
    async fn zcode_project_skills_reach_every_folder_up_to_the_git_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let pkg = repo.join("pkg");
        let workspace = pkg.join("app");
        fs::create_dir_all(&workspace).unwrap();
        // A linked worktree's `.git` is a file, which the runtime's `stat`
        // accepts too.
        fs::write(repo.join(".git"), "gitdir: /elsewhere\n").unwrap();
        write_skill(&tmp.path().join(".zcode/skills"), "above-root", "outside");
        write_skill(&repo.join(".agents/skills"), "root-shared", "root");
        write_skill(&repo.join(".zcode/skills"), "near", "root copy");
        write_skill(&pkg.join(".zcode/skills"), "level", "pkg native");
        write_skill(&pkg.join(".agents/skills"), "level", "pkg shared");
        write_skill(&pkg.join(".agents/skills"), "near", "pkg copy");
        write_skill(&workspace.join(".agents/skills"), "near", "cwd copy");
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path().join("home")))], async {
            let workspace_arg = Some(workspace.to_string_lossy().into_owned());
            let expected: Vec<PathBuf> = [&workspace, &pkg, &repo]
                .iter()
                .flat_map(|base| [base.join(".zcode/skills"), base.join(".agents/skills")])
                .collect();
            let dirs = scoped_skill_dirs(
                AgentType::ZCode,
                AgentSkillScope::Project,
                workspace_arg.as_deref(),
            )
            .unwrap();
            assert_eq!(dirs, expected);

            let listed = acp_list_agent_skills(AgentType::ZCode, workspace_arg.clone())
                .await
                .unwrap();
            let locations: Vec<PathBuf> = listed
                .locations
                .iter()
                .filter(|l| l.scope == AgentSkillScope::Project)
                .map(|l| PathBuf::from(&l.path))
                .collect();
            assert_eq!(locations, expected);
            let project: BTreeMap<&str, PathBuf> = listed
                .skills
                .iter()
                .filter(|s| s.scope == AgentSkillScope::Project)
                .map(|s| (s.id.as_str(), PathBuf::from(&s.path)))
                .collect();
            assert_eq!(
                project,
                BTreeMap::from([
                    ("level", pkg.join(".zcode/skills/level")),
                    ("near", workspace.join(".agents/skills/near")),
                    ("root-shared", repo.join(".agents/skills/root-shared")),
                ]),
                "nearest folder first, `.zcode` before `.agents`, nothing above the repo"
            );

            let save = |id: &'static str, body: &'static str| {
                acp_save_agent_skill(
                    AgentType::ZCode,
                    AgentSkillScope::Project,
                    id.into(),
                    body.into(),
                    workspace_arg.clone(),
                    None,
                )
            };
            save("root-shared", "edited").await.unwrap();
            assert_eq!(
                fs::read_to_string(repo.join(".agents/skills/root-shared/SKILL.md")).unwrap(),
                "edited"
            );
            assert!(!workspace.join(".zcode/skills/root-shared").exists());
            let created = save("fresh", "new").await.unwrap();
            assert_eq!(
                Path::new(&created.path),
                workspace.join(".zcode/skills/fresh")
            );

            // Deleting the copy in use uncovers the next one, as in the runtime.
            acp_delete_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "level".into(),
                workspace_arg.clone(),
            )
            .await
            .unwrap();
            assert!(!pkg.join(".zcode/skills/level").exists());
            let read = acp_read_agent_skill(
                AgentType::ZCode,
                AgentSkillScope::Project,
                "level".into(),
                workspace_arg.clone(),
            )
            .await
            .unwrap();
            assert_eq!(
                Path::new(&read.skill.path),
                pkg.join(".agents/skills/level")
            );
            assert_eq!(read.content, "pkg shared");

            let bare = tmp.path().join("bare/ws");
            fs::create_dir_all(&bare).unwrap();
            write_skill(&tmp.path().join("bare/.zcode/skills"), "parent", "no repo");
            let dirs = scoped_skill_dirs(AgentType::ZCode, AgentSkillScope::Project, bare.to_str())
                .unwrap();
            assert_eq!(
                dirs,
                vec![bare.join(".zcode/skills"), bare.join(".agents/skills")],
                "without a `.git` above, only the cwd counts"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn zcode_has_authoritative_rows_in_every_bundled_skill_matrix() {
        let tmp = tempfile::tempdir().unwrap();
        temp_env::async_with_vars([(CHILD_HOME_KEY, Some(tmp.path()))], async {
            let rows = crate::commands::experts::experts_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
            let rows = crate::commands::science::science_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
            let rows = crate::commands::office_tools::officecli_skill_list_all_install_statuses()
                .await
                .unwrap();
            assert!(rows.iter().any(|r| r.agent_type == AgentType::ZCode));
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Codex model catalog refresh that fails after an install is logged
    /// and leaves the install as it went: the install path awaits nothing it
    /// could fail with.
    #[tokio::test]
    async fn a_failed_catalog_refresh_does_not_fail_a_codex_install() {
        let failing = async {
            Err(crate::acp::provider_models::EndpointError::new(
                "repair_needed",
                "the Codex configuration needs repair",
            ))
        };
        let () = refresh_codex_catalog_after_install(&EventEmitter::Noop, "t1", failing).await;
    }

    #[test]
    fn extract_version_token_finds_the_version_in_common_banners() {
        assert_eq!(extract_version_token("0.21.0").as_deref(), Some("0.21.0"));
        assert_eq!(
            extract_version_token("qwen version 0.21.0\n").as_deref(),
            Some("0.21.0")
        );
        assert_eq!(
            extract_version_token("goose v1.44.0 (release)").as_deref(),
            Some("1.44.0")
        );
        assert_eq!(
            extract_version_token("Foo CLI\nversion: 2.3.4-beta.1").as_deref(),
            Some("2.3.4-beta.1")
        );
        // A leading `v` is stripped; the word "version" is not mistaken for one.
        assert_eq!(
            extract_version_token("version v10.2.30").as_deref(),
            Some("10.2.30")
        );
        // curl-style `name/version` banners (omp prints exactly this).
        assert_eq!(
            extract_version_token("omp/17.1.7").as_deref(),
            Some("17.1.7")
        );
        // npm-style `package@version`, scoped packages included.
        assert_eq!(
            extract_version_token("@oh-my-pi/pi-coding-agent@17.1.7").as_deref(),
            Some("17.1.7")
        );
    }

    #[test]
    fn extract_version_token_rejects_non_versions() {
        assert!(extract_version_token("").is_none());
        assert!(extract_version_token("usage: foo [args]").is_none());
        // Dotted but not digit-led, and digit-led but not dotted.
        assert!(extract_version_token("node.js required").is_none());
        assert!(extract_version_token("exit 1").is_none());
        // A URL's path segment must not read as a version, and slash-split
        // pieces without a dot don't qualify either.
        assert!(extract_version_token("docs: https://example.com/2.0/setup").is_none());
        assert!(extract_version_token("built 2026/07").is_none());
    }

    #[test]
    fn probe_cache_key_misses_when_the_declared_probe_or_package_changes() {
        let bin = std::path::Path::new("/usr/local/bin/agent");
        // Editing the declared probe MUST be a cache miss — this was the bug:
        // a path+mtime key kept serving the old probe's result.
        let auto = probe_cache_key(bin, None, None);
        let probe_a = probe_cache_key(bin, Some("agent --version"), None);
        let probe_b = probe_cache_key(bin, Some("agent -V"), None);
        assert_ne!(auto, probe_a);
        assert_ne!(probe_a, probe_b);
        // Removing the probe again returns to the auto key.
        assert_eq!(probe_cache_key(bin, None, None), auto);
        // Two agents sharing a launcher but naming different npm packages must
        // not read each other's auto-path result…
        let pkg_a = probe_cache_key(bin, None, Some("@scope/a"));
        let pkg_b = probe_cache_key(bin, None, Some("@scope/b"));
        assert_ne!(pkg_a, pkg_b);
        // …and the package stays in the key even with a declared probe: a
        // failing probe falls back to the package conventions, so the package
        // still shapes the cached result.
        assert_ne!(
            probe_cache_key(bin, Some("agent --version"), Some("@scope/a")),
            probe_cache_key(bin, Some("agent --version"), Some("@scope/b")),
        );
    }

    #[cfg(unix)]
    fn fake_version_script(dir: &std::path::Path, name: &str, banner: &str) -> PathBuf {
        let bin = dir.join(name);
        crate::process::write_test_script(&bin, &format!("#!/bin/sh\necho \"{banner}\"\n"));
        bin
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn streaming_command_reports_exit_status_and_stderr() {
        let sh = std::path::Path::new("/bin/sh");
        let (ok, stderr) = run_streaming_command(
            sh,
            &["-c", "echo out; echo boom 1>&2; exit 3"],
            "t",
            &EventEmitter::Noop,
            std::time::Duration::from_secs(10),
        )
        .await
        .expect("spawned");
        assert!(!ok);
        assert!(stderr.contains("boom"), "{stderr:?}");

        let (ok, _) = run_streaming_command(
            sh,
            &["-c", "true"],
            "t",
            &EventEmitter::Noop,
            std::time::Duration::from_secs(10),
        )
        .await
        .expect("spawned");
        assert!(ok);
    }

    // A wedged updater must not hold the Settings page's package lock forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn streaming_command_gives_up_past_its_timeout() {
        let err = run_streaming_command(
            std::path::Path::new("/bin/sh"),
            &["-c", "sleep 5"],
            "t",
            &EventEmitter::Noop,
            std::time::Duration::from_millis(200),
        )
        .await
        .expect_err("timed out");
        assert!(err.to_string().contains("did not finish"), "{err}");
    }

    // Only a system agent with a self-updater can be upgraded this way; every
    // agent Heph Work installs itself upgrades through its own actions instead.
    #[tokio::test]
    async fn only_self_updating_system_agents_take_the_system_update() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let err = acp_update_system_agent_core(
            AgentType::Codex,
            "t".to_string(),
            &db,
            &EventEmitter::Noop,
        )
        .await
        .expect_err("codex is not a system agent");
        assert!(err.to_string().contains("not updated through its own CLI"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn system_probed_version_reads_a_system_cli_via_the_version_convention() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = fake_version_script(dir.path(), "fake-agent", "fake-agent version 1.2.3");

        // Unregistered custom id → no declared probe → the auto `--version`
        // path, exactly what a hand-added agent without a probe gets. The
        // same path serves built-ins, which can never declare a probe.
        let version =
            system_probed_version(AgentType::Custom("probe-e2e-test"), &bin, None).await;
        assert_eq!(version.as_deref(), Some("1.2.3"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_declared_probe_falls_back_to_the_version_convention() {
        let dir = tempfile::tempdir().expect("tempdir");
        // `name/version` banner — the shape that motivated the token split.
        let bin = fake_version_script(dir.path(), "fallback-agent", "fallback-agent/3.2.1");

        // The declared probe's program doesn't exist, so the probe yields
        // nothing; the convention path must still read the real install.
        let version = system_probed_version_with(
            Some("heph-work-missing-probe-cmd-e2e --version"),
            &bin,
            None,
        )
        .await;
        assert_eq!(version.as_deref(), Some("3.2.1"));
    }

    /// Register an npx agent for the detection tests below. The caller holds
    /// the registry lock. Its command and package are unique to the test, so
    /// whether the command resolves is up to the test's own HOME
    /// (`~/.local/bin`), never to what this machine has installed.
    fn register_npx_detection_agent(id: &str) -> AgentType {
        use crate::acp::custom_registry::{
            CustomAgentDef, CustomAgentSpec, CustomDistributionKind, NpxSpec,
        };
        let def = CustomAgentDef {
            registry_id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            version: "0.0.34".into(),
            distribution_kind: CustomDistributionKind::Npx,
            spec: CustomAgentSpec {
                npx: Some(NpxSpec {
                    package: format!("{id}@0.0.34"),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    cmd: Some(id.to_string()),
                    node_required: None,
                }),
                ..Default::default()
            },
            icon_url: None,
            skills_shared_store: false,
            skills_dir: None,
            source: Default::default(),
            version_probe: None,
            supports_mcp: true,
        };
        assert!(
            custom_registry::hydrate(&[def]).is_empty(),
            "the definition registers"
        );
        AgentType::custom(id).expect("a valid custom id")
    }

    /// A settings row for `agent` that records `version` as installed.
    async fn db_recording_installed_version(agent: AgentType, version: &str) -> AppDatabase {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[agent_setting_service::AgentDefaultInput {
                agent_type: agent,
                registry_id: registry::registry_id_for(agent).to_string(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("settings row");
        agent_setting_service::set_installed_version(&db.conn, agent, Some(version.to_string()))
            .await
            .expect("installed version");
        db
    }

    async fn stored_installed_version(db: &AppDatabase, agent: AgentType) -> Option<String> {
        agent_setting_service::get_by_agent_type(&db.conn, agent)
            .await
            .expect("settings row")
            .and_then(|m| m.installed_version)
    }

    // An npx agent recorded as installed whose command no longer resolves (the
    // package was removed outside Heph Work, or the npm global prefix moved on a
    // Node version switch) cannot be launched, so detection must say so. It
    // used to hand the stored version back, and Settings showed the agent as
    // installed and up to date while every connect refused it as not installed.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn detection_clears_a_stored_npx_version_whose_command_no_longer_resolves() {
        let _registry = custom_registry::hydrate_test_guard();
        let agent = register_npx_detection_agent("detect-gone-npx-agent");
        let db = db_recording_installed_version(agent, "0.0.34").await;
        let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        let home = tempfile::tempdir().expect("tempdir");

        let (gate, detected) = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
            let gate = verify_agent_installed(agent).await;
            let detected = acp_detect_agent_local_version_core(agent, &db.conn, &emitter)
                .await
                .expect("detection runs");
            (gate, detected)
        })
        .await;
        custom_registry::hydrate(&[]);

        assert!(gate.is_err(), "the connect gate refuses the agent");
        assert_eq!(detected, None, "detection agrees with the connect gate");
        assert_eq!(stored_installed_version(&db, agent).await, None);
        let event = events.try_recv().expect("the composer is told to reload");
        assert_eq!(event.channel, ACP_AGENTS_UPDATED_EVENT);
        assert_eq!(event.payload["reason"], "local_version_cleared");
    }

    // The stored version still stands in when the command resolves and only
    // its version could not be read this time (`npm list` failing, a
    // `--version` that prints nothing): the agent is launchable.
    #[cfg(unix)]
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn detection_keeps_a_stored_npx_version_whose_command_resolves_without_a_version() {
        let _registry = custom_registry::hydrate_test_guard();
        let agent = register_npx_detection_agent("detect-quiet-npx-agent");
        let db = db_recording_installed_version(agent, "0.0.34").await;
        let home = tempfile::tempdir().expect("tempdir");
        let bin_dir = home.path().join(".local").join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        crate::process::write_test_script(&bin_dir.join("detect-quiet-npx-agent"), "#!/bin/sh\n");

        let (gate, detected) = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
            let gate = verify_agent_installed(agent).await;
            let detected =
                acp_detect_agent_local_version_core(agent, &db.conn, &EventEmitter::Noop)
                    .await
                    .expect("detection runs");
            (gate, detected)
        })
        .await;
        custom_registry::hydrate(&[]);

        assert!(
            gate.is_ok(),
            "the command resolves in ~/.local/bin: {gate:?}"
        );
        assert_eq!(detected.as_deref(), Some("0.0.34"));
        assert_eq!(
            stored_installed_version(&db, agent).await.as_deref(),
            Some("0.0.34")
        );
    }

    #[test]
    fn parse_grok_settings_reads_documented_keys() {
        let toml = "[ui]\npermission_mode = \"acceptEdits\"\n\n\
                    [models]\ndefault_reasoning_effort = \"high\"\n";
        let s = parse_grok_settings(toml);
        assert_eq!(s.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(s.default_reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn parse_grok_settings_migrates_legacy_permission_values() {
        // Heph Work's old heph-work-invented markers map onto grok's real enum so the
        // dropdown, launch flag, and grok's TUI agree.
        let approve = parse_grok_settings("[ui]\npermission_mode = \"always-approve\"\n");
        assert_eq!(approve.permission_mode.as_deref(), Some("bypassPermissions"));
        let ask = parse_grok_settings("[ui]\npermission_mode = \"ask\"\n");
        assert_eq!(ask.permission_mode.as_deref(), Some("default"));
        // A real grok mode is preserved untouched.
        let real = parse_grok_settings("[ui]\npermission_mode = \"auto\"\n");
        assert_eq!(real.permission_mode.as_deref(), Some("auto"));
    }

    #[test]
    fn parse_grok_settings_absent_or_malformed_is_none() {
        let s = parse_grok_settings("[cli]\nauto_update = true\n");
        assert!(s.permission_mode.is_none());
        assert!(s.default_reasoning_effort.is_none());
        // Malformed TOML → all None, never panics.
        let bad = parse_grok_settings("this is not = = = toml");
        assert!(bad.default_reasoning_effort.is_none());
    }

    #[test]
    fn apply_grok_structured_config_sets_and_creates_tables() {
        // Starting from an empty file, both keys land in their tables.
        let merged = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                default_reasoning_effort: Some("high".into()),
                permission_mode: Some("acceptEdits".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let back = parse_grok_settings(&merged);
        assert_eq!(back.default_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(back.permission_mode.as_deref(), Some("acceptEdits"));
    }

    #[test]
    fn apply_grok_structured_config_preserves_other_sections_and_comments() {
        let base = "# my grok config\n[cli]\nauto_update = true  # keep me\n\n\
                    [mcp_servers.context7]\ncommand = \"npx\"\n\n[models]\ndefault = \"grok-4.5\"\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                default_reasoning_effort: Some("low".into()),
                permission_mode: Some("bypassPermissions".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // Comments + unmanaged sections/keys survive (toml_edit is format-
        // preserving); the unmanaged `[models].default` is NOT touched.
        assert!(merged.contains("# my grok config"));
        assert!(merged.contains("# keep me"));
        assert!(merged.contains("[mcp_servers.context7]"));
        assert!(merged.contains("default = \"grok-4.5\""));
        let back = parse_grok_settings(&merged);
        assert_eq!(back.default_reasoning_effort.as_deref(), Some("low"));
        assert_eq!(back.permission_mode.as_deref(), Some("bypassPermissions"));
    }

    #[test]
    fn apply_grok_structured_config_preserves_inline_table_siblings() {
        // A `[models]` written as an inline table must keep its other keys when a
        // managed key is set (regression: `is_table()` misses inline tables and
        // would clobber the whole value).
        let base = "models = { default = \"grok-4.5\", session_summary = \"grok-4.5\" }\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                default_reasoning_effort: Some("high".into()),
                permission_mode: None,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(merged.contains("session_summary"), "inline sibling preserved");
        assert!(merged.contains("grok-4.5"), "inline default preserved");
        assert_eq!(
            parse_grok_settings(&merged).default_reasoning_effort.as_deref(),
            Some("high")
        );
    }

    #[test]
    fn apply_grok_structured_config_removes_on_none() {
        let base = "[ui]\npermission_mode = \"ask\"\n\n\
                    [models]\ndefault_reasoning_effort = \"high\"\n";
        let merged =
            apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
        let back = parse_grok_settings(&merged);
        assert!(back.permission_mode.is_none(), "unset removes the key");
        assert!(back.default_reasoning_effort.is_none());
    }

    #[test]
    fn apply_grok_structured_config_rejects_malformed_or_incompatible_base() {
        assert!(
            apply_grok_structured_config("== not toml ==", &GrokStructuredConfig::default())
                .is_err(),
            "a malformed base must error, never silently overwrite the user's config"
        );
        // A section that exists as a scalar must error rather than be replaced.
        let incompatible = apply_grok_structured_config(
            "ui = 1\n",
            &GrokStructuredConfig {
                default_reasoning_effort: None,
                permission_mode: Some("ask".into()),
                ..Default::default()
            },
        );
        assert!(
            incompatible.is_err(),
            "an incompatible non-table section must error, not clobber"
        );
    }

    // ---- Codex sandbox / approval structured controls -------------------
    // Every expectation below was verified against a real codex-cli 0.145.0 by
    // writing the shape into an isolated `CODEX_HOME` and reading the resulting
    // `thread/start` sandbox back.

    #[test]
    fn parse_codex_sandbox_settings_reads_plain_keys() {
        let s = parse_codex_sandbox_settings(
            "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n",
        );
        assert_eq!(s.approval_policy.as_deref(), Some("never"));
        assert_eq!(s.sandbox_mode.as_deref(), Some("danger-full-access"));
        assert!(s.granular.is_none());
        assert!(!s.shadowed_by_default_permissions);
    }

    #[test]
    fn parse_codex_sandbox_settings_normalizes_legacy_on_failure() {
        // `on-failure` is a serde ALIAS of `on-request` upstream, not a distinct
        // policy, so the panel must show it as `on-request` rather than as an
        // unknown value it would then clobber.
        let s = parse_codex_sandbox_settings("approval_policy = \"on-failure\"\n");
        assert_eq!(s.approval_policy.as_deref(), Some("on-request"));
    }

    /// Map a config.toml body the way the launch path does.
    fn initial_mode_for(toml: &str) -> Option<&'static str> {
        codex_initial_agent_mode(&parse_codex_sandbox_settings(toml))
    }

    #[test]
    fn codex_initial_agent_mode_never_widens_the_sandbox() {
        // The invariant that matters: codex-acp's default preset is `agent`
        // (workspace-write), so an explicitly read-only config used to be
        // silently upgraded to writable. Every approval policy — including the
        // ones that cannot be represented — must still land on `read-only`.
        for policy in [
            "",
            "approval_policy = \"untrusted\"\n",
            "approval_policy = \"on-request\"\n",
            "approval_policy = \"on-failure\"\n",
            "approval_policy = \"never\"\n",
        ] {
            let toml = format!("{policy}sandbox_mode = \"read-only\"\n");
            assert_eq!(
                initial_mode_for(&toml),
                Some("read-only"),
                "read-only sandbox must survive {policy:?}"
            );
        }
        for policy in ["", "approval_policy = \"untrusted\"\n"] {
            let toml = format!("{policy}sandbox_mode = \"workspace-write\"\n");
            assert_eq!(initial_mode_for(&toml), Some("workspace-write"));
        }
    }

    #[test]
    fn codex_initial_agent_mode_keeps_a_writable_config_writable_on_every_adapter() {
        // Regression guard for a fix that looks right and is not. codex-acp
        // 1.7.0 turned `read-only` into a workspace-write preset whose
        // approvals are user-adjudicated, which invites mapping EVERY
        // approval-wanting config onto it. But `supports_custom_version()` is
        // true for npx agents, and on a user-pinned ≤1.6.2 that preset is still
        // a genuinely READ-ONLY sandbox — the agent would silently be unable to
        // write a single file. `INITIAL_AGENT_MODE` is chosen before launch, so
        // the running adapter's version is not knowable here; the mapping must
        // therefore stay keyed on the sandbox, which is the axis whose meaning
        // did not move. See the "Why the reviewer axis is NOT used" note above.
        //
        // codex-acp 2.0.0 adds the preset that config actually describes —
        // `workspace-write`, a writable workspace whose escalations go to the
        // user — and an adapter that predates the id starts in its `agent`
        // default instead (`getInitialAgentMode`: an unknown id falls back),
        // which is exactly the old mapping. Writable on every version either
        // way; never `read-only`.
        for policy in [
            "",
            "approval_policy = \"on-request\"\n",
            "approval_policy = \"on-failure\"\n",
            "approval_policy = \"untrusted\"\n",
        ] {
            let toml = format!("{policy}sandbox_mode = \"workspace-write\"\n");
            assert_eq!(
                initial_mode_for(&toml),
                Some("workspace-write"),
                "a writable config must never be handed the read-only preset ({policy:?})"
            );
        }
        // No approvals wanted: no preset says exactly that without widening the
        // sandbox, and the model-screened default is the nearest.
        assert_eq!(
            initial_mode_for(
                "approval_policy = \"never\"\nsandbox_mode = \"workspace-write\"\n"
            ),
            Some("agent")
        );
    }

    #[test]
    fn codex_initial_agent_mode_only_grants_full_access_on_an_exact_match() {
        // `agent-full-access` is the one preset with approvalPolicy `never`, so
        // it must never be inferred — both halves have to already say so.
        assert_eq!(
            initial_mode_for(
                "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n"
            ),
            Some("agent-full-access")
        );
        // Sandbox says full access but approvals are still wanted: tighten the
        // sandbox to workspace-write rather than dropping approvals.
        for policy in [
            "",
            "approval_policy = \"on-request\"\n",
            "approval_policy = \"untrusted\"\n",
        ] {
            let toml = format!("{policy}sandbox_mode = \"danger-full-access\"\n");
            assert_eq!(
                initial_mode_for(&toml),
                Some("workspace-write"),
                "must not remove approvals for {policy:?}"
            );
        }
        // `never` alone must NOT reach for full access — that would widen the
        // sandbox from whatever codex-acp would otherwise use.
        assert_eq!(initial_mode_for("approval_policy = \"never\"\n"), None);
    }

    #[test]
    fn codex_initial_agent_mode_stays_out_of_the_way_without_a_sandbox() {
        // Nothing expressed → nothing to preserve; leave codex-acp's own default
        // alone rather than pinning a preset the user never chose.
        assert_eq!(initial_mode_for(""), None);
        assert_eq!(initial_mode_for("model = \"gpt-5\"\n"), None);
        assert_eq!(initial_mode_for("approval_policy = \"untrusted\"\n"), None);
        // Unknown/malformed sandbox values are dropped by the parser, so they
        // behave like "unset" rather than mapping to something arbitrary.
        assert_eq!(initial_mode_for("sandbox_mode = \"wide-open\"\n"), None);
        assert_eq!(initial_mode_for("this is not toml\n"), None);
    }

    #[test]
    fn parse_codex_sandbox_settings_reads_granular_in_both_toml_forms() {
        let inline = parse_codex_sandbox_settings(
            "approval_policy = { granular = { sandbox_approval = true, rules = false, \
             skill_approval = true, request_permissions = false, mcp_elicitations = true } }\n",
        );
        let section = parse_codex_sandbox_settings(
            "[approval_policy.granular]\nsandbox_approval = true\nrules = false\n\
             skill_approval = true\nrequest_permissions = false\nmcp_elicitations = true\n",
        );
        for s in [inline, section] {
            assert!(s.approval_policy.is_none(), "granular is not a string form");
            let g = s.granular.expect("granular table");
            assert!(g.sandbox_approval && g.skill_approval && g.mcp_elicitations);
            assert!(!g.rules && !g.request_permissions);
        }
    }

    #[test]
    fn parse_codex_sandbox_settings_reads_workspace_write_group() {
        let s = parse_codex_sandbox_settings(
            "sandbox_mode = \"workspace-write\"\n\n[sandbox_workspace_write]\n\
             writable_roots = [\"/srv/one\", \"/srv/two\"]\nnetwork_access = true\n\
             exclude_slash_tmp = true\n",
        );
        assert_eq!(s.workspace_write.writable_roots, ["/srv/one", "/srv/two"]);
        assert!(s.workspace_write.network_access);
        assert!(s.workspace_write.exclude_slash_tmp);
        assert!(!s.workspace_write.exclude_tmpdir_env_var);
    }

    #[test]
    fn parse_codex_sandbox_settings_flags_profile_shadowing() {
        // `default_permissions` makes codex resolve permissions through the
        // profile pipeline and ignore `sandbox_mode` entirely — verified live:
        // `:read-only` + `danger-full-access` yields a read-only sandbox.
        let s = parse_codex_sandbox_settings(
            "sandbox_mode = \"danger-full-access\"\ndefault_permissions = \":read-only\"\n\n\
             [permissions.tight]\nfile_system = \"restricted\"\n",
        );
        assert!(s.shadowed_by_default_permissions);
        assert!(s.has_permissions_table);
    }

    #[test]
    fn parse_codex_sandbox_settings_ignores_unknown_values_and_bad_toml() {
        let unknown = parse_codex_sandbox_settings(
            "approval_policy = \"yolo\"\nsandbox_mode = \"wide-open\"\n",
        );
        assert!(unknown.approval_policy.is_none());
        assert!(unknown.sandbox_mode.is_none());
        let broken = parse_codex_sandbox_settings("== not toml ==");
        assert!(broken.sandbox_mode.is_none());
    }

    /// Set a field: `Some(Some(v))`. Clear it: `Some(None)`. Leave it exactly as
    /// the base has it: `None` (the struct default).
    fn set<T>(value: T) -> Option<Option<T>> {
        Some(Some(value))
    }

    /// codex refuses to load a config.toml holding `approval_policy =
    /// "untrusted"` (0.160.1 and 0.164.0, measured: "is no longer supported;
    /// remove this setting"), so no Codex session starts with it. The panel
    /// still reads it, to show what is there and that it has to go, but Heph Work
    /// never writes it; replacing or clearing it works as for any value.
    #[test]
    fn the_retired_untrusted_policy_is_read_but_never_written() {
        let base = "approval_policy = \"untrusted\"\nmodel = \"gpt-5\"\n";
        assert_eq!(
            parse_codex_sandbox_settings(base)
                .approval_policy
                .as_deref(),
            Some("untrusted")
        );

        let refused = apply_codex_sandbox_config(
            "model = \"gpt-5\"\n",
            &CodexSandboxStructuredConfig {
                approval_policy: set("untrusted".into()),
                ..Default::default()
            },
        )
        .expect_err("Heph Work must not write a policy codex refuses");
        assert!(
            refused.to_string().contains("no longer accepts"),
            "{refused}"
        );

        for (patch, want) in [
            (set("on-request".to_string()), Some("on-request")),
            (Some(None), None),
        ] {
            let merged = apply_codex_sandbox_config(
                base,
                &CodexSandboxStructuredConfig {
                    approval_policy: patch,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(!merged.contains("untrusted"), "{merged}");
            assert_eq!(
                parse_codex_sandbox_settings(&merged)
                    .approval_policy
                    .as_deref(),
                want
            );
            assert!(merged.contains("model = \"gpt-5\""));
        }
    }

    #[test]
    fn apply_codex_sandbox_config_writes_and_preserves_unmanaged_keys() {
        let base = "# keep me\nmodel = \"gpt-5\"\n\n[features]\nskills = true\n";
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                approval_policy: set("never".into()),
                sandbox_mode: set("workspace-write".into()),
                writable_roots: Some(vec!["/srv/extra".into()]),
                network_access: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(merged.contains("# keep me"), "comments survive");
        assert!(merged.contains("model = \"gpt-5\""));
        assert!(merged.contains("skills = true"));
        let back = parse_codex_sandbox_settings(&merged);
        assert_eq!(back.approval_policy.as_deref(), Some("never"));
        assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
        assert_eq!(back.workspace_write.writable_roots, ["/srv/extra"]);
        assert!(back.workspace_write.network_access);
    }

    #[test]
    fn apply_codex_sandbox_config_writes_all_five_granular_keys() {
        // `sandbox_approval`, `rules` and `mcp_elicitations` have no upstream
        // default: a partial table makes codex refuse to load config.toml
        // ("missing field `sandbox_approval`"), so all five are always written.
        let merged = apply_codex_sandbox_config(
            "",
            &CodexSandboxStructuredConfig {
                granular: set(CodexGranularApproval {
                    sandbox_approval: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
        for key in [
            "sandbox_approval",
            "rules",
            "skill_approval",
            "request_permissions",
            "mcp_elicitations",
        ] {
            assert!(merged.contains(key), "granular table must carry {key}");
        }
        assert!(parse_codex_sandbox_settings(&merged).granular.is_some());
    }

    #[test]
    fn apply_codex_sandbox_config_switches_granular_back_to_a_preset() {
        // The string form must REPLACE the table; an emptied `[approval_policy]`
        // would fail to deserialize as the externally tagged enum.
        let base = "[approval_policy.granular]\nsandbox_approval = true\nrules = true\n\
                    skill_approval = false\nrequest_permissions = false\nmcp_elicitations = true\n";
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                approval_policy: set("on-request".into()),
                granular: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        let back = parse_codex_sandbox_settings(&merged);
        assert_eq!(back.approval_policy.as_deref(), Some("on-request"));
        assert!(back.granular.is_none(), "the granular table is gone");
        assert!(!merged.contains("sandbox_approval"));
    }

    #[test]
    fn apply_codex_sandbox_config_keeps_root_keys_out_of_existing_tables() {
        // TOML positioning guard: a root scalar or the `[approval_policy]`
        // granular table must not be emitted AFTER an existing section, which
        // would silently reparent unrelated root keys into that section.
        let base = "model = \"gpt-5\"\nmodel_provider = \"heph-work\"\n\n\
                    [features]\nskills = true\n\n\
                    [mcp_servers.ctx]\ncommand = \"npx\"\n";
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                granular: set(CodexGranularApproval {
                    sandbox_approval: true,
                    rules: true,
                    ..Default::default()
                }),
                sandbox_mode: set("workspace-write".into()),
                network_access: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        let table = merged
            .parse::<toml::Table>()
            .expect("merged config must stay valid TOML");
        assert_eq!(
            table.get("model").and_then(toml::Value::as_str),
            Some("gpt-5"),
            "root keys must stay at the root"
        );
        assert_eq!(
            table.get("model_provider").and_then(toml::Value::as_str),
            Some("heph-work")
        );
        assert_eq!(
            table
                .get("features")
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get("skills"))
                .and_then(toml::Value::as_bool),
            Some(true),
            "unmanaged sections keep their own keys"
        );
        assert!(table.get("mcp_servers").is_some());
        let back = parse_codex_sandbox_settings(&merged);
        assert!(back.granular.is_some());
        assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
        assert!(back.workspace_write.network_access);
    }

    #[test]
    fn apply_codex_sandbox_config_removes_keys_and_empty_section() {
        let base = "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\n\
                    [sandbox_workspace_write]\nnetwork_access = true\n\n\
                    [features]\nskills = true\n";
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                approval_policy: Some(None),
                granular: Some(None),
                sandbox_mode: Some(None),
                writable_roots: Some(vec![]),
                network_access: Some(false),
                exclude_tmpdir_env_var: Some(false),
                exclude_slash_tmp: Some(false),
            },
        )
        .unwrap();
        let back = parse_codex_sandbox_settings(&merged);
        assert!(back.approval_policy.is_none());
        assert!(back.sandbox_mode.is_none());
        assert!(
            !merged.contains("sandbox_workspace_write"),
            "empty section removed"
        );
        assert!(merged.contains("skills = true"), "other sections untouched");
    }

    #[test]
    fn apply_codex_sandbox_config_leaves_absent_fields_untouched() {
        // The core of the patch contract. The settings panel sends the raw
        // config.toml text alongside this patch and the patch wins, so a field
        // the user did not move must not be written from the panel's (possibly
        // stale) view — otherwise a hand-edit in the raw editor gets reverted.
        let base = "approval_policy = \"never\"\nsandbox_mode = \"read-only\"\n\n\
                    [sandbox_workspace_write]\nwritable_roots = [\"/srv/keep\"]\n\
                    network_access = true\nexclude_slash_tmp = true\n";
        let merged = apply_codex_sandbox_config(
            base,
            // Only the sandbox mode moved.
            &CodexSandboxStructuredConfig {
                sandbox_mode: set("workspace-write".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let back = parse_codex_sandbox_settings(&merged);
        assert_eq!(back.sandbox_mode.as_deref(), Some("workspace-write"));
        assert_eq!(
            back.approval_policy.as_deref(),
            Some("never"),
            "an untouched approval must survive the patch"
        );
        assert_eq!(back.workspace_write.writable_roots, ["/srv/keep"]);
        assert!(back.workspace_write.network_access);
        assert!(back.workspace_write.exclude_slash_tmp);
    }

    #[test]
    fn apply_codex_sandbox_config_empty_patch_is_a_no_op() {
        let base = "model = \"gpt-5\"\nsandbox_mode = \"read-only\"\n\n\
                    [approval_policy.granular]\nsandbox_approval = true\nrules = true\n\
                    skill_approval = false\nrequest_permissions = false\n\
                    mcp_elicitations = true\n\n\
                    [sandbox_workspace_write]\nnetwork_access = true\n";
        // An all-absent patch must not touch a single key.
        let merged =
            apply_codex_sandbox_config(base, &CodexSandboxStructuredConfig::default()).unwrap();
        assert_eq!(merged.trim(), base.trim());
    }

    #[test]
    fn apply_codex_sandbox_config_partial_workspace_write_patch() {
        // Toggling one flag must not disturb its siblings or the roots list.
        let base = "[sandbox_workspace_write]\nwritable_roots = [\"/srv/keep\"]\n\
                    network_access = true\n";
        let merged = apply_codex_sandbox_config(
            base,
            &CodexSandboxStructuredConfig {
                exclude_slash_tmp: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        let back = parse_codex_sandbox_settings(&merged);
        assert_eq!(back.workspace_write.writable_roots, ["/srv/keep"]);
        assert!(back.workspace_write.network_access);
        assert!(back.workspace_write.exclude_slash_tmp);

        // Clearing the last remaining key drops the now-bare section header.
        let emptied = apply_codex_sandbox_config(
            "[sandbox_workspace_write]\nnetwork_access = true\n",
            &CodexSandboxStructuredConfig {
                network_access: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!emptied.contains("sandbox_workspace_write"));
    }

    #[test]
    fn apply_codex_sandbox_config_rejects_bad_input() {
        // Relative writable_roots are NOT rejected by codex — they resolve
        // against CODEX_HOME ("rel/dir" → ~/.codex/rel/dir), silently granting
        // write access somewhere the user never meant. So Heph Work rejects them.
        assert!(apply_codex_sandbox_config(
            "",
            &CodexSandboxStructuredConfig {
                writable_roots: Some(vec!["rel/dir".into()]),
                ..Default::default()
            }
        )
        .is_err());
        assert!(apply_codex_sandbox_config(
            "",
            &CodexSandboxStructuredConfig {
                sandbox_mode: set("wide-open".into()),
                ..Default::default()
            }
        )
        .is_err());
        assert!(
            apply_codex_sandbox_config(
                "",
                &CodexSandboxStructuredConfig {
                    approval_policy: set("never".into()),
                    granular: set(CodexGranularApproval::default()),
                    ..Default::default()
                }
            )
            .is_err(),
            "a string and a granular table cannot coexist"
        );
        assert!(
            apply_codex_sandbox_config("== not toml ==", &CodexSandboxStructuredConfig::default())
                .is_err(),
            "a malformed base must error, never silently overwrite the user's config"
        );
    }

    #[test]
    fn apply_codex_sandbox_config_accepts_windows_absolute_roots() {
        let merged = apply_codex_sandbox_config(
            "",
            &CodexSandboxStructuredConfig {
                writable_roots: Some(vec!["C:\\work\\repo".into(), "\\\\srv\\share".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            parse_codex_sandbox_settings(&merged)
                .workspace_write
                .writable_roots
                .len(),
            2
        );
    }

    #[test]
    fn codex_projection_folds_sandbox_keys_for_the_fingerprint() {
        // These keys only take effect at `thread/start`, so a running session
        // must be marked restart-required when they change; the projection is
        // what `fingerprint_config` hashes.
        let plain = codex_config_projection_from_toml("model = \"gpt-5\"\n");
        assert!(!plain.contains_key("sandboxMode"));
        assert!(!plain.contains_key("sandboxWorkspaceWrite"));
        let with_sandbox = codex_config_projection_from_toml(
            "model = \"gpt-5\"\napproval_policy = \"never\"\n\
             sandbox_mode = \"workspace-write\"\n\n\
             [sandbox_workspace_write]\nnetwork_access = true\n",
        );
        assert_eq!(
            with_sandbox.get("approvalPolicy").and_then(|v| v.as_str()),
            Some("never")
        );
        assert_eq!(
            with_sandbox.get("sandboxMode").and_then(|v| v.as_str()),
            Some("workspace-write")
        );
        assert!(with_sandbox.contains_key("sandboxWorkspaceWrite"));
        assert_ne!(plain, with_sandbox, "the fingerprint input must change");
    }

    #[test]
    fn codex_projection_folds_default_mode_request_user_input() {
        // Feature flags resolve at thread creation, so turning questions on in
        // Default mode must mark running sessions restart-required.
        let base = "model = \"gpt-5\"\n";
        let plain = codex_config_projection_from_toml(base);
        assert!(!plain.contains_key("defaultModeRequestUserInput"));

        let on = codex_config_projection_from_toml(
            "model = \"gpt-5\"\n\n[features]\ndefault_mode_request_user_input = true\n",
        );
        assert_eq!(
            on.get("defaultModeRequestUserInput")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_ne!(plain, on, "the fingerprint input must change");

        // Explicit `false` IS codex's default, so it must hash identically to
        // an untouched config — otherwise flipping the switch on and back off
        // would leave every running session falsely marked restart-required.
        let off = codex_config_projection_from_toml(
            "model = \"gpt-5\"\n\n[features]\ndefault_mode_request_user_input = false\n",
        );
        assert_eq!(plain, off);

        // Other `[features]` keys are not projected, and must not be mistaken
        // for this one.
        let other = codex_config_projection_from_toml(
            "model = \"gpt-5\"\n\n[features]\nskills = true\n",
        );
        assert_eq!(plain, other);
    }

    #[test]
    fn parse_grok_settings_reads_custom_model_and_session() {
        let toml = "[model.foo]\nmodel = \"foo\"\nbase_url = \"https://api/v1\"\n\
                    api_key = \"sk-1\"\napi_backend = \"responses\"\ncontext_window = 262144\n\n\
                    [models]\ndefault = \"foo\"\n\n\
                    [session]\nauto_compact_threshold_percent = 90\n";
        let s = parse_grok_settings(toml);
        assert_eq!(s.custom_model_id.as_deref(), Some("foo"));
        assert_eq!(s.custom_base_url.as_deref(), Some("https://api/v1"));
        assert_eq!(s.custom_api_key.as_deref(), Some("sk-1"));
        assert_eq!(s.custom_api_backend.as_deref(), Some("responses"));
        assert_eq!(s.custom_context_window, Some(262144));
        assert_eq!(s.auto_compact_threshold_percent, Some(90));
    }

    /// The endpoint's other models ride Heph Work's own provider, which follows
    /// the managed endpoint; Heph Work removes only tables naming that provider.
    #[test]
    fn grok_extra_models_ride_heph_works_provider_and_only_heph_works_go() {
        let custom = |extras: Option<Vec<&str>>, base: &str| GrokStructuredConfig {
            custom_model_id: Some("main".into()),
            custom_base_url: Some(base.into()),
            custom_api_key: Some("sk-gw".into()),
            custom_api_backend: Some("chat_completions".into()),
            custom_extra_models: extras.map(|ids| ids.into_iter().map(String::from).collect()),
            ..Default::default()
        };
        let user_own = "[model.mine]\nmodel = \"mine\"\nbase_url = \"https://own/v1\"\n";
        let merged = apply_grok_structured_config(
            user_own,
            &custom(Some(vec!["glm-5.2", "main", "mine", "kimi-k3"]), "https://gw/v1"),
        )
        .unwrap();
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_model_id.as_deref(), Some("main"));
        // Not the managed model, and not a table of the user's own.
        assert_eq!(back.custom_extra_models, ["glm-5.2", "kimi-k3"]);
        let doc: toml::Table = toml::from_str(&merged).unwrap();
        assert_eq!(doc["model"]["glm-5.2"]["model"].as_str(), Some("glm-5.2"));
        assert_eq!(doc["model"]["mine"]["base_url"].as_str(), Some("https://own/v1"));
        assert!(doc["model"]["mine"].get("model_provider").is_none());
        let provider = &doc["model_providers"]["heph-work"];
        assert_eq!(provider["base_url"].as_str(), Some("https://gw/v1"));
        assert_eq!(provider["api_key"].as_str(), Some("sk-gw"));
        assert_eq!(provider["api_backend"].as_str(), Some("chat_completions"));

        // An untouched list keeps the extras and follows the endpoint.
        let moved = apply_grok_structured_config(&merged, &custom(None, "https://gw2/v1")).unwrap();
        let back = parse_grok_settings(&moved);
        assert_eq!(back.custom_extra_models, ["glm-5.2", "kimi-k3"]);
        let doc: toml::Table = toml::from_str(&moved).unwrap();
        assert_eq!(doc["model_providers"]["heph-work"]["base_url"].as_str(), Some("https://gw2/v1"));

        // Unpicked ones go; an emptied list takes the provider with it.
        let fewer = apply_grok_structured_config(&moved, &custom(Some(vec!["kimi-k3"]), "https://gw2/v1"))
            .unwrap();
        assert_eq!(parse_grok_settings(&fewer).custom_extra_models, ["kimi-k3"]);
        let none = apply_grok_structured_config(&fewer, &custom(Some(vec![]), "https://gw2/v1")).unwrap();
        let doc: toml::Table = toml::from_str(&none).unwrap();
        assert!(doc.get("model_providers").is_none(), "{none}");
        assert!(doc["model"].get("kimi-k3").is_none());
        assert_eq!(doc["model"]["mine"]["base_url"].as_str(), Some("https://own/v1"));

        // Clearing the managed model clears Heph Work's extras too.
        let cleared = apply_grok_structured_config(&fewer, &GrokStructuredConfig::default()).unwrap();
        let doc: toml::Table = toml::from_str(&cleared).unwrap();
        assert!(doc.get("model_providers").is_none(), "{cleared}");
        assert!(doc["model"].get("kimi-k3").is_none());
        assert!(doc["model"].get("mine").is_some());
    }

    /// A key the user added to `[model_providers.heph-work]` is theirs to keep:
    /// emptying the extras or clearing the model takes back only Heph Work's
    /// endpoint and key, and the next extras ride the user's key again.
    #[test]
    fn a_grok_heph_work_provider_with_a_key_of_the_users_own_stays() {
        let own = "[model_providers.heph-work]\nbase_url = \"https://gw/v1\"\nmax_request_bytes = 25000000\n";
        let settings = |extras: Vec<&str>| GrokStructuredConfig {
            custom_model_id: Some("main".into()),
            custom_base_url: Some("https://gw2/v1".into()),
            custom_api_key: Some("sk-gw".into()),
            custom_extra_models: Some(extras.into_iter().map(String::from).collect()),
            ..Default::default()
        };
        let with = apply_grok_structured_config(own, &settings(vec!["x"])).unwrap();
        let doc: toml::Table = toml::from_str(&with).unwrap();
        // The endpoint Heph Work's extras ride follows the panel; the user's key stays.
        assert_eq!(doc["model_providers"]["heph-work"]["base_url"].as_str(), Some("https://gw2/v1"));
        assert_eq!(doc["model_providers"]["heph-work"]["max_request_bytes"].as_integer(), Some(25000000));
        for after in [
            apply_grok_structured_config(&with, &settings(vec![])).unwrap(),
            apply_grok_structured_config(&with, &GrokStructuredConfig::default()).unwrap(),
        ] {
            let doc: toml::Table = toml::from_str(&after).unwrap();
            let provider = doc["model_providers"]["heph-work"].as_table().unwrap();
            assert_eq!(
                provider.keys().collect::<Vec<_>>(),
                ["max_request_bytes"],
                "{after}"
            );
            assert!(
                doc.get("model").and_then(|m| m.get("x")).is_none(),
                "{after}"
            );

            let again = apply_grok_structured_config(&after, &settings(vec!["y"])).unwrap();
            let doc: toml::Table = toml::from_str(&again).unwrap();
            let provider = &doc["model_providers"]["heph-work"];
            assert_eq!(
                provider["base_url"].as_str(),
                Some("https://gw2/v1"),
                "{again}"
            );
            assert_eq!(provider["api_key"].as_str(), Some("sk-gw"), "{again}");
            assert_eq!(
                provider["max_request_bytes"].as_integer(),
                Some(25000000),
                "{again}"
            );
        }
    }

    #[test]
    fn a_grok_extra_made_the_managed_model_carries_its_own_endpoint() {
        let first = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                custom_model_id: Some("main".into()),
                custom_base_url: Some("https://gw/v1".into()),
                custom_extra_models: Some(vec!["next".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        let renamed = apply_grok_structured_config(
            &first,
            &GrokStructuredConfig {
                custom_model_id: Some("next".into()),
                custom_base_url: Some("https://gw/v1".into()),
                custom_extra_models: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
        let doc: toml::Table = toml::from_str(&renamed).unwrap();
        assert!(doc["model"]["next"].get("model_provider").is_none(), "{renamed}");
        assert_eq!(doc["model"]["next"]["base_url"].as_str(), Some("https://gw/v1"));
        assert!(parse_grok_settings(&renamed).custom_extra_models.is_empty());
    }

    #[test]
    fn parse_grok_settings_untracks_default_without_model_block() {
        // `[models].default` naming a stock model (no `[model.*]` block) is not a
        // heph-work-managed custom model — the panel must show the custom fields empty.
        let toml = "[model.foo]\nbase_url = \"x\"\n\n[models]\ndefault = \"grok-4.5\"\n";
        let s = parse_grok_settings(toml);
        assert!(s.custom_model_id.is_none());
        assert!(s.custom_base_url.is_none());
    }

    #[test]
    fn apply_grok_custom_model_round_trips_through_parse() {
        let merged = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                custom_model_id: Some("my-grok".into()),
                custom_base_url: Some("https://gw/v1".into()),
                custom_api_key: Some("sk-x".into()),
                custom_api_backend: Some("responses".into()),
                custom_context_window: Some(131072),
                auto_compact_threshold_percent: Some(80),
                ..Default::default()
            },
        )
        .unwrap();
        // The model becomes the default, and the block carries `model = <id>`.
        assert!(merged.contains("[model.my-grok]") || merged.contains("[model.\"my-grok\"]"));
        assert!(merged.contains("model = \"my-grok\""));
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_model_id.as_deref(), Some("my-grok"));
        assert_eq!(back.custom_base_url.as_deref(), Some("https://gw/v1"));
        assert_eq!(back.custom_api_key.as_deref(), Some("sk-x"));
        assert_eq!(back.custom_api_backend.as_deref(), Some("responses"));
        assert_eq!(back.custom_context_window, Some(131072));
        assert_eq!(back.auto_compact_threshold_percent, Some(80));
    }

    #[test]
    fn apply_grok_custom_model_empty_base_url_omits_key() {
        // "Leave empty ⇒ official endpoint": no `base_url` key is written.
        let merged = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_base_url: Some("   ".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("base_url"), "empty base_url must omit the key");
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_model_id.as_deref(), Some("foo"));
        assert!(back.custom_base_url.is_none());
    }

    #[test]
    fn apply_grok_custom_model_non_positive_context_window_omitted() {
        let merged = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_context_window: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("context_window"));
        assert!(parse_grok_settings(&merged).custom_context_window.is_none());
    }

    #[test]
    fn apply_grok_custom_model_rename_moves_block() {
        let base = "[model.old]\nmodel = \"old\"\nbase_url = \"https://old/v1\"\n\n\
                    [models]\ndefault = \"old\"\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("new".into()),
                custom_base_url: Some("https://new/v1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("old"), "the stale block + default must be gone");
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_model_id.as_deref(), Some("new"));
        assert_eq!(back.custom_base_url.as_deref(), Some("https://new/v1"));
    }

    #[test]
    fn apply_grok_custom_model_update_preserves_unmanaged_block_keys() {
        // Editing a managed block keeps keys Heph Work doesn't own (e.g. temperature).
        let base = "[model.foo]\nmodel = \"foo\"\ntemperature = 0.7\nbase_url = \"https://old/v1\"\n\n\
                    [models]\ndefault = \"foo\"\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_base_url: Some("https://new/v1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(merged.contains("temperature"), "unmanaged key preserved");
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_base_url.as_deref(), Some("https://new/v1"));
    }

    #[test]
    fn apply_grok_custom_model_clear_removes_managed_block_and_default() {
        let base = "[model.foo]\nmodel = \"foo\"\nbase_url = \"https://x/v1\"\n\n\
                    [models]\ndefault = \"foo\"\n";
        let merged =
            apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
        assert!(!merged.contains("[model."), "managed block removed");
        let back = parse_grok_settings(&merged);
        assert!(back.custom_model_id.is_none());
    }

    /// The `reasoning_efforts` value of `[model.<id>]` in `merged`, as TOML text.
    fn grok_efforts_text(merged: &str, id: &str) -> Option<String> {
        let doc = merged.parse::<toml_edit::Document>().unwrap();
        doc.get("model")?
            .as_table_like()?
            .get(id)?
            .as_table_like()?
            .get("reasoning_efforts")
            .map(|item| item.to_string().trim().to_string())
    }

    #[test]
    fn parse_grok_settings_reads_reasoning_efforts_in_every_form() {
        // Bare strings, inline tables (their `value`, not their `id`) and mixed
        // case all read as the lowercased level Grok sends; an entry with no
        // readable level is skipped.
        let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                      reasoning_efforts = [\"Low\", { id = \"deep\", value = \"high\", label = \"Deep\" }, \
                      { id = \"broken\" }, 7]\n";
        assert_eq!(
            parse_grok_settings(inline).custom_reasoning_efforts,
            vec!["low", "high"]
        );
        // An array of tables reads the same.
        let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"medium\"\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"xhigh\"\ndefault = true\n";
        assert_eq!(
            parse_grok_settings(aot).custom_reasoning_efforts,
            vec!["medium", "xhigh"]
        );
        // Absent key, or a block that is not the managed model ⇒ nothing declared.
        for body in [
            "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n",
            "[models]\ndefault = \"grok-4.5\"\n\n[model.foo]\nreasoning_efforts = [\"low\"]\n",
        ] {
            let levels = parse_grok_settings(body).custom_reasoning_efforts;
            assert!(levels.is_empty(), "{body}");
        }
    }

    #[test]
    fn apply_grok_reasoning_efforts_writes_bare_levels_and_round_trips() {
        let merged = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                custom_model_id: Some("grok-4.7".into()),
                custom_reasoning_efforts: Some(vec![
                    "low".into(),
                    "medium".into(),
                    " High ".into(),
                    "xhigh".into(),
                    "".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        // The shape verified against grok 1.0.62, 1.0.70 and 1.0.77: bare levels
        // make it advertise `supportsReasoningEffort` with exactly these
        // `reasoningEfforts`.
        assert_eq!(
            grok_efforts_text(&merged, "grok-4.7").as_deref(),
            Some("[\"low\", \"medium\", \"high\", \"xhigh\"]")
        );
        assert_eq!(
            parse_grok_settings(&merged).custom_reasoning_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn apply_grok_reasoning_efforts_none_leaves_a_hand_written_list() {
        // No levels sent — the panel's chips were untouched, or the client
        // predates the field: the hand-written list must survive, even though
        // every other field is managed.
        let base = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                    reasoning_efforts = [{ id = \"deep\", value = \"high\", label = \"Deep\" }]\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(merged.contains(
            "reasoning_efforts = [{ id = \"deep\", value = \"high\", label = \"Deep\" }]"
        ));
    }

    #[test]
    fn apply_grok_reasoning_efforts_unchanged_list_is_left_as_written() {
        // Saving other fields sends the levels the panel read back. Matching the
        // file (case-insensitively, skipping unreadable entries) leaves the
        // user's layout, comments and extra fields alone — in both TOML forms.
        let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                      reasoning_efforts = [\n  \"Low\", # cheap\n  { value = \"high\", default = true },\n  { id = \"broken\" },\n]\n";
        let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"low\" # cheap\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"high\"\ndefault = true\n";
        for base in [inline, aot] {
            let merged = apply_grok_structured_config(
                base,
                &GrokStructuredConfig {
                    custom_model_id: Some("foo".into()),
                    custom_base_url: Some("https://gw/v1".into()),
                    custom_reasoning_efforts: Some(vec!["low".into(), "high".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
            // Untouched: the comment and the per-entry default are still there.
            assert!(merged.contains("# cheap"), "{merged}");
            assert!(merged.contains("default = true"), "{merged}");
            assert_eq!(
                parse_grok_settings(&merged).custom_base_url.as_deref(),
                Some("https://gw/v1")
            );
        }
    }

    #[test]
    fn apply_grok_reasoning_efforts_change_keeps_the_entries_still_listed() {
        // A changed list keeps each surviving level's own entry (its id, label
        // and default stay), adds new levels as bare strings, drops the removed
        // ones — including an AoT, which becomes one inline array.
        let inline = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                      reasoning_efforts = [\"low\", { id = \"deep\", value = \"high\", label = \"Deep\" }, \"xhigh\"]\n";
        let aot = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"low\"\n\n\
                   [[model.foo.reasoning_efforts]]\nid = \"deep\"\nvalue = \"high\"\nlabel = \"Deep\"\n\n\
                   [[model.foo.reasoning_efforts]]\nvalue = \"xhigh\"\n";
        for (base, kept_low) in [(inline, "\"low\""), (aot, "{ value = \"low\" }")] {
            let merged = apply_grok_structured_config(
                base,
                &GrokStructuredConfig {
                    custom_model_id: Some("foo".into()),
                    custom_reasoning_efforts: Some(vec![
                        "low".into(),
                        "medium".into(),
                        "high".into(),
                    ]),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                grok_efforts_text(&merged, "foo"),
                Some(format!(
                    "[{kept_low}, \"medium\", {{ id = \"deep\", value = \"high\", label = \"Deep\" }}]"
                )),
                "{merged}"
            );
            assert!(!merged.contains("[[model.foo.reasoning_efforts]]"));
            assert_eq!(
                parse_grok_settings(&merged).custom_reasoning_efforts,
                vec!["low", "medium", "high"]
            );
        }
    }

    #[test]
    fn apply_grok_reasoning_efforts_empty_hands_levels_back_to_the_endpoint() {
        let base = "[models]\ndefault = \"foo\"\n\n[model.foo]\nmodel = \"foo\"\n\
                    reasoning_efforts = [\"low\", \"high\"]\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("foo".into()),
                custom_reasoning_efforts: Some(vec!["  ".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("reasoning_efforts"), "{merged}");
        assert_eq!(
            parse_grok_settings(&merged).custom_model_id.as_deref(),
            Some("foo")
        );
    }

    #[test]
    fn apply_grok_reasoning_efforts_follow_a_rename() {
        // A rename starts a fresh block; the levels the panel holds land in it.
        let base = "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\
                    reasoning_efforts = [\"low\", \"high\"]\n";
        let merged = apply_grok_structured_config(
            base,
            &GrokStructuredConfig {
                custom_model_id: Some("new".into()),
                custom_reasoning_efforts: Some(vec!["low".into(), "high".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!merged.contains("old"), "{merged}");
        let back = parse_grok_settings(&merged);
        assert_eq!(back.custom_model_id.as_deref(), Some("new"));
        assert_eq!(back.custom_reasoning_efforts, vec!["low", "high"]);
    }

    #[test]
    fn apply_grok_reasoning_efforts_left_alone_move_with_a_rename() {
        // The panel sends no levels while its chips are untouched; a rename must
        // not drop the list with the old block. An array of tables arrives as
        // one inline array, and a block renamed onto keeps a list of its own.
        let rename = |base: &str| {
            apply_grok_structured_config(
                base,
                &GrokStructuredConfig {
                    custom_model_id: Some("new".into()),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let inline = rename(
            "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\
             reasoning_efforts = [\"low\", { id = \"deep\", value = \"high\" }]\n",
        );
        assert!(!inline.contains("old"), "{inline}");
        assert_eq!(
            grok_efforts_text(&inline, "new").as_deref(),
            Some("[\"low\", { id = \"deep\", value = \"high\" }]")
        );

        let aot = rename(
            "[models]\ndefault = \"old\"\n\n[model.old]\nmodel = \"old\"\n\n\
             [[model.old.reasoning_efforts]]\nvalue = \"low\"\n\n\
             [[model.old.reasoning_efforts]]\nvalue = \"xhigh\"\ndefault = true\n",
        );
        assert!(!aot.contains("[[model."), "{aot}");
        assert_eq!(
            grok_efforts_text(&aot, "new").as_deref(),
            Some("[{ value = \"low\" }, { value = \"xhigh\", default = true }]")
        );
        assert_eq!(
            parse_grok_settings(&aot).custom_reasoning_efforts,
            vec!["low", "xhigh"]
        );

        let onto = rename(
            "[models]\ndefault = \"old\"\n\n[model.old]\nreasoning_efforts = [\"low\"]\n\n\
             [model.new]\nreasoning_efforts = [\"max\"]\n",
        );
        assert_eq!(
            parse_grok_settings(&onto).custom_reasoning_efforts,
            vec!["max"]
        );
    }

    #[test]
    fn apply_grok_custom_model_clear_leaves_handset_stock_default() {
        // Clearing the (empty) custom form must NOT delete a hand-set stock
        // `[models].default` that was never heph-work-managed.
        let base = "[models]\ndefault = \"grok-4.5\"\n";
        let merged =
            apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
        assert!(merged.contains("default = \"grok-4.5\""));
    }

    #[test]
    fn apply_grok_session_compaction_clamps_and_removes() {
        // Out-of-range value clamps into 0–100.
        let over = apply_grok_structured_config(
            "",
            &GrokStructuredConfig {
                auto_compact_threshold_percent: Some(150),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            parse_grok_settings(&over).auto_compact_threshold_percent,
            Some(100)
        );
        // `None` removes an existing key.
        let base = "[session]\nauto_compact_threshold_percent = 70\n";
        let cleared =
            apply_grok_structured_config(base, &GrokStructuredConfig::default()).unwrap();
        assert!(parse_grok_settings(&cleared)
            .auto_compact_threshold_percent
            .is_none());
    }

    #[test]
    fn grok_config_permission_mode_maps_to_launch_flag() {
        // Legacy always-approve → real bypassPermissions, passed as the flag.
        assert_eq!(
            grok_config_permission_mode("[ui]\npermission_mode = \"always-approve\"\n").as_deref(),
            Some("bypassPermissions")
        );
        // A real granular mode passes through.
        assert_eq!(
            grok_config_permission_mode("[ui]\npermission_mode = \"acceptEdits\"\n").as_deref(),
            Some("acceptEdits")
        );
        // `default` (grok's own default) and legacy `ask` keep the flag off so
        // ACP permission requests reach Heph Work's UI.
        assert!(grok_config_permission_mode("[ui]\npermission_mode = \"default\"\n").is_none());
        assert!(grok_config_permission_mode("[ui]\npermission_mode = \"ask\"\n").is_none());
        // Unset / malformed / unknown ⇒ no flag (preserve the ability to prompt).
        assert!(grok_config_permission_mode("").is_none());
        assert!(grok_config_permission_mode("== not toml ==").is_none());
        assert!(grok_config_permission_mode("[ui]\npermission_mode = \"bogus\"\n").is_none());
    }

    #[test]
    fn opencode_config_dir_falls_back_when_xdg_config_home_empty() {
        // An empty XDG_CONFIG_HOME must fall back to <home>/.config, not resolve
        // to a relative "opencode/…" path. `dirs::home_dir()` ignores the HOME
        // env var on Windows, so derive the expected base from the same
        // resolution production uses instead of pinning HOME.
        temp_env::with_vars(
            [
                ("XDG_CONFIG_HOME", Some("")),
                ("OPENCODE_CONFIG_DIR", None::<&str>),
            ],
            || {
                assert_eq!(
                    crate::acp::opencode_config::config_dir(),
                    Some(home_dir_or_default().join(".config").join("opencode"))
                );
            },
        );
    }

    #[test]
    fn opencode_paths_follow_xdg_and_opencode_config_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("xdg-config");
        let own = tmp.path().join("own-config");
        temp_env::with_vars(
            [
                ("HOME", Some(tmp.path())),
                ("XDG_CONFIG_HOME", Some(cfg.as_path())),
                ("OPENCODE_CONFIG_DIR", None::<&std::path::Path>),
            ],
            || {
                assert_eq!(
                    resolve_opencode_config_path(),
                    cfg.join("opencode").join("opencode.json")
                );
                // OpenCode 2 loads opencode.jsonc after opencode.json, so the
                // .jsonc file is the one whose keys take effect.
                fs::create_dir_all(cfg.join("opencode")).expect("mkdir");
                fs::write(cfg.join("opencode").join("opencode.json"), "{}").expect("json");
                fs::write(cfg.join("opencode").join("opencode.jsonc"), "{}").expect("jsonc");
                assert_eq!(
                    resolve_opencode_config_path(),
                    cfg.join("opencode").join("opencode.jsonc")
                );
            },
        );
        // OPENCODE_CONFIG_DIR replaces the XDG directory in OpenCode 2.
        temp_env::with_vars(
            [
                ("XDG_CONFIG_HOME", Some(cfg.as_path())),
                ("OPENCODE_CONFIG_DIR", Some(own.as_path())),
            ],
            || {
                assert_eq!(resolve_opencode_config_path(), own.join("opencode.json"));
            },
        );
    }

    #[test]
    fn opencode_config_text_round_trips_with_comments() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg = tmp.path().join("xdg-config");
        temp_env::with_vars(
            [
                ("XDG_CONFIG_HOME", Some(cfg.as_path())),
                ("OPENCODE_CONFIG_DIR", None::<&std::path::Path>),
            ],
            || {
                let dir = cfg.join("opencode");
                fs::create_dir_all(&dir).expect("mkdir");
                let text = "{\n  // my model\n  \"model\": \"a/b\",\n}\n";
                fs::write(dir.join("opencode.jsonc"), format!("\u{feff}{text}")).expect("seed");
                // Loaded as written (BOM aside): comments and trailing commas
                // reach the panel instead of a re-serialized copy.
                assert_eq!(
                    load_agent_local_config_json(AgentType::OpenCode).as_deref(),
                    Some(text)
                );

                let edited = "{\n  // my model\n  \"model\": \"c/d\",\n}";
                persist_agent_local_config_json(AgentType::OpenCode, Some(edited))
                    .expect("persist");
                assert_eq!(
                    fs::read_to_string(dir.join("opencode.jsonc")).expect("read"),
                    format!("{edited}\n")
                );
                // No stray opencode.json next to it.
                assert!(!dir.join("opencode.json").exists());

                // Text OpenCode could not load is refused, and the file kept.
                let err = persist_agent_local_config_json(AgentType::OpenCode, Some("{'a': 1}"))
                    .expect_err("single quotes are not JSONC");
                assert!(err.to_string().contains("invalid OpenCode config"), "{err}");
                assert_eq!(
                    fs::read_to_string(dir.join("opencode.jsonc")).expect("read"),
                    format!("{edited}\n")
                );

                // Invalid text on disk still reaches the panel, so a save
                // cannot silently replace it with an empty config.
                fs::write(dir.join("opencode.jsonc"), "{ \"model\": ").expect("broken");
                assert_eq!(
                    load_agent_local_config_json(AgentType::OpenCode).as_deref(),
                    Some("{ \"model\": ")
                );
            },
        );
    }

    /// The settings writers that replace a file the MCP page also edits take
    /// the MCP write lock (`commands::mcp_engine::lock`): while another
    /// writer holds it they write nothing, and they go ahead once it is let
    /// go. OpenCode's configuration is redirected to a temporary directory.
    #[test]
    fn settings_writers_wait_for_the_mcp_write_lock() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let opencode = tmp.path().join("opencode");
        temp_env::with_var(
            "OPENCODE_CONFIG_DIR",
            Some(opencode.as_path()),
            || {
                let held = crate::commands::mcp_engine::lock::acquire_blocking().expect("lock");
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let writers = std::thread::spawn(move || {
                    let outcome = persist_opencode_config_text("{\"model\": \"a/b\"}")
                        .and_then(|()| {
                            opencode_plugins::add_plugin("some-plugin")
                                .map(|_| ())
                                .map_err(AcpError::Protocol)
                        });
                    let _ = done_tx.send(());
                    outcome
                });
                assert!(
                    done_rx.recv_timeout(Duration::from_millis(250)).is_err(),
                    "a writer went ahead while the lock was someone else's"
                );
                assert!(!opencode.join("opencode.json").exists());

                drop(held);
                writers.join().expect("join").expect("the writers finish");
                let config = fs::read_to_string(opencode.join("opencode.json")).expect("opencode");
                assert!(config.contains("\"a/b\""), "{config}");
                assert!(config.contains("some-plugin"), "{config}");
            },
        );
    }

    #[test]
    fn codex_config_projection_tracks_model_provider_for_fingerprint() {
        // Two configs sharing one base_url but naming different providers must
        // produce different projections, so `fingerprint_config` (which hashes
        // this projection) flags a provider switch even though the resolved
        // endpoint is unchanged. codex-acp 1.0.1 reads `model_provider` from
        // config.toml directly, so it is no longer pinned into the launch env
        // where the fingerprint previously caught it incidentally.
        let heph_work_config = r#"
model = "gpt-5-codex"
model_provider = "heph-work"

[model_providers.heph-work]
base_url = "https://gateway.example/v1"
wire_api = "responses"

[model_providers.other]
base_url = "https://gateway.example/v1"
wire_api = "chat"
"#;
        let other = heph_work_config.replace(
            "model_provider = \"heph-work\"",
            "model_provider = \"other\"",
        );

        let p_heph_work = codex_config_projection_from_toml(heph_work_config);
        let p_other = codex_config_projection_from_toml(&other);

        assert_eq!(
            p_heph_work.get("modelProvider").and_then(|v| v.as_str()),
            Some("heph-work")
        );
        assert_eq!(
            p_other.get("modelProvider").and_then(|v| v.as_str()),
            Some("other")
        );
        // Same endpoint resolved for both providers...
        assert_eq!(p_heph_work.get("apiBaseUrl"), p_other.get("apiBaseUrl"));
        // ...yet the projections differ, so the launch-config fingerprint does too.
        assert_ne!(p_heph_work, p_other);

        // Deterministic for identical input.
        assert_eq!(codex_config_projection_from_toml(heph_work_config), p_heph_work);

        // `modelProvider` must NOT be an AgentRuntimeConfig key, or
        // build_runtime_env_from_setting would mirror it back into a runtime env
        // var (reintroducing the very MODEL_PROVIDER pin we removed).
        assert!(
            serde_json::from_value::<AgentRuntimeConfig>(serde_json::Value::Object(
                p_heph_work.clone()
            ))
            .is_ok()
        );

        // No model_provider declared (official OpenAI / ChatGPT) → no
        // modelProvider key, matching the pre-1.0.1 "leave MODEL_PROVIDER unset"
        // behavior; the bare `model` still projects.
        let bare = codex_config_projection_from_toml("model = \"gpt-5-codex\"\n");
        assert!(!bare.contains_key("modelProvider"));
        assert_eq!(bare.get("model").and_then(|v| v.as_str()), Some("gpt-5-codex"));

        // Malformed TOML must not panic — yields an empty projection.
        assert!(codex_config_projection_from_toml("model_provider = ").is_empty());
    }

    fn unique_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("heph-work-acp-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create test directory");
        dir
    }

    #[test]
    fn kimi_code_skill_storage_spec_targets_kimi_home() {
        // `resolve_kimi_code_home_dir()` reads the process-wide `$HOME` (when
        // `KIMI_CODE_HOME` is unset), and other tests mutate HOME via `temp_env`.
        // Pin it (and clear `KIMI_CODE_HOME`) so the spec and the expected path
        // resolve against one consistent home instead of racing a concurrent
        // HOME-mutating test. Deriving `expected` from the same production helper
        // keeps it correct on Windows, where `dirs::home_dir()` ignores HOME.
        let tmp = tempfile::tempdir().expect("tempdir");
        temp_env::with_vars(
            [
                ("HOME", Some(tmp.path())),
                ("KIMI_CODE_HOME", None::<&std::path::Path>),
            ],
            || {
                let spec =
                    skill_storage_spec(AgentType::KimiCode).expect("Kimi Code supports skills");
                assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOnly);
                assert_eq!(
                    spec.project_rel_dirs,
                    vec![".kimi-code/skills", ".agents/skills"]
                );
                // Kimi-native dir first (preferred link target), shared
                // cross-agent store second. The two hang off DIFFERENT bases:
                // the brand dir off the data home `KIMI_CODE_HOME` moves, the
                // shared store off the OS home it does not.
                let expected = vec![
                    crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("skills"),
                    home_dir_or_default().join(".agents").join("skills"),
                ];
                assert_eq!(spec.global_dirs, expected);
            },
        );
    }

    #[test]
    fn kimi_code_skill_storage_spec_shared_store_ignores_kimi_code_home() {
        // `KIMI_CODE_HOME` relocates Kimi's own `skills/` dir but NOT the
        // shared `~/.agents/skills` store: upstream's `userRoots(homeDir,
        // osHomeDir)` joins the brand dirs onto the data home and the generic
        // dirs onto the OS home. Getting this backwards would silently point
        // the shared column at a directory nothing reads.
        let home = tempfile::tempdir().expect("tempdir");
        let kimi_home = tempfile::tempdir().expect("tempdir");
        temp_env::with_vars(
            [
                ("HOME", Some(home.path())),
                ("KIMI_CODE_HOME", Some(kimi_home.path())),
            ],
            || {
                let spec =
                    skill_storage_spec(AgentType::KimiCode).expect("Kimi Code supports skills");
                assert_eq!(
                    spec.global_dirs[0],
                    kimi_home.path().join("skills"),
                    "the brand dir follows KIMI_CODE_HOME"
                );
                assert_eq!(
                    spec.global_dirs[1],
                    home_dir_or_default().join(".agents").join("skills"),
                    "the shared store follows the OS home, not KIMI_CODE_HOME"
                );
            },
        );
    }

    #[test]
    fn deepseek_skill_storage_spec_mirrors_dsh_skill_roots() {
        // Both resolvers read the process-wide `$HOME` when their env override
        // is unset, and other tests mutate HOME via `temp_env`. Pin it (and
        // clear both overrides) so the spec and the expected paths resolve
        // against one consistent home. `expected` comes from the same
        // production helpers so this stays correct on Windows, where
        // `dirs::home_dir()` ignores the pinned HOME.
        let tmp = tempfile::tempdir().expect("tempdir");
        temp_env::with_vars(
            [
                ("HOME", Some(tmp.path())),
                ("DSH_HOME", None::<&std::path::Path>),
                ("DSH_AGENTS_HOME", None::<&std::path::Path>),
            ],
            || {
                let spec =
                    skill_storage_spec(AgentType::DeepSeek).expect("DeepSeek supports skills");
                // `dsh-skill-filesystem` discovers directory bundles AND flat
                // `.md` files, like Codex and pi.
                assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
                assert_eq!(spec.project_rel_dirs, vec![".dsh/skills", ".agents/skills"]);
                // Harness-native dir first (preferred link target), shared
                // cross-agent store second.
                let expected = vec![
                    crate::parsers::deepseek::resolve_dsh_home_dir().join("skills"),
                    crate::parsers::deepseek::resolve_dsh_agents_home_dir().join("skills"),
                ];
                assert_eq!(spec.global_dirs, expected);
                // The product CLI owns `$DSH_HOME/skills/.system` (the provider
                // sets `skipSystem` on that root), so Heph Work never writes there.
                assert!(is_read_only_skill_path(
                    AgentType::DeepSeek,
                    &expected[0].join(".system").join("imagegen")
                ));
                assert!(!is_read_only_skill_path(
                    AgentType::DeepSeek,
                    &expected[0].join("my-skill")
                ));
            },
        );
    }

    #[test]
    fn deepseek_project_skills_hang_off_the_git_root() {
        // `dsh-skill-filesystem` resolves project roots by walking up to the
        // nearest `.git`, so opening a package subdirectory must still target
        // the repo root — otherwise Heph Work writes a skill the agent never scans.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let nested = repo.join("packages").join("app");
        std::fs::create_dir_all(&nested).expect("create nested");
        // A linked worktree records `.git` as a FILE, which upstream's
        // `pathExists` accepts — so must this.
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n").expect("write .git file");

        let dirs = scoped_skill_dirs(
            AgentType::DeepSeek,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("project dirs");
        assert_eq!(
            dirs,
            vec![repo.join(".dsh/skills"), repo.join(".agents/skills")]
        );

        // No `.git` anywhere above ⇒ fall back to the workspace itself.
        let bare = tmp.path().join("bare");
        std::fs::create_dir_all(&bare).expect("create bare");
        let fallback = scoped_skill_dirs(
            AgentType::DeepSeek,
            AgentSkillScope::Project,
            Some(bare.to_str().expect("utf-8 path")),
        )
        .expect("fallback dirs");
        assert_eq!(fallback[0], bare.join(".dsh/skills"));

        // Every other agent keeps the plain workspace-relative layout.
        let codex = scoped_skill_dirs(
            AgentType::Codex,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("codex dirs");
        assert_eq!(codex[0], nested.join(".codex/skills"));

        // ...and the LIST path must resolve the same base as the WRITE path:
        // a skill saved from the nested workspace lands at the repo root, so
        // listing the workspace directly would show it as missing.
        let saved = repo.join(".dsh/skills").join("demo");
        std::fs::create_dir_all(&saved).expect("create skill dir");
        std::fs::write(saved.join("SKILL.md"), "---\nname: demo\n---\nbody\n")
            .expect("write SKILL.md");
        // Under a home of the test's own: the listing also reads Heph Work's skill
        // store (who owns each skill), which must not be the real one.
        let home = tmp.path().join("home");
        let listed = temp_env::with_vars(
            [
                ("HOME", Some(home.as_os_str())),
                ("USERPROFILE", Some(home.as_os_str())),
                ("DSH_HOME", None),
                ("DSH_AGENTS_HOME", None),
            ],
            || {
                tokio::runtime::Runtime::new()
                    .expect("runtime")
                    .block_on(acp_list_agent_skills(
                        AgentType::DeepSeek,
                        Some(nested.to_string_lossy().to_string()),
                    ))
            },
        )
        .expect("list skills");
        assert!(
            listed.skills.iter().any(|s| s.id == "demo"),
            "skill saved at the git root must be listed from a nested workspace: {:?}",
            listed.skills
        );
        assert!(
            listed
                .locations
                .iter()
                .any(|l| l.path == repo.join(".dsh/skills").to_string_lossy()),
            "the listed project location must be the git root: {:?}",
            listed.locations
        );
    }

    #[test]
    fn kimi_code_project_skills_hang_off_the_git_root() {
        // Kimi's `skillRoots.projectRoots` walks up to the nearest `.git`
        // exactly like DeepSeek's, so opening a package subdirectory must still
        // target the repo root. Confirmed live: `kimi acp` with `cwd` at
        // `<repo>/sub` advertised `<repo>/.kimi-code/skills` and
        // `<repo>/.agents/skills` and ignored both `<repo>/sub` copies.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let nested = repo.join("packages").join("app");
        std::fs::create_dir_all(&nested).expect("create nested");
        // A linked worktree records `.git` as a FILE, and upstream probes it
        // with a bare `stat`, which accepts that — so must this.
        std::fs::write(repo.join(".git"), "gitdir: /elsewhere\n").expect("write .git file");

        let dirs = scoped_skill_dirs(
            AgentType::KimiCode,
            AgentSkillScope::Project,
            Some(nested.to_str().expect("utf-8 path")),
        )
        .expect("project dirs");
        assert_eq!(
            dirs,
            vec![repo.join(".kimi-code/skills"), repo.join(".agents/skills")]
        );

        // No `.git` anywhere above ⇒ fall back to the workspace itself, which
        // is also what `findUpwardRoot` does when it reaches the filesystem
        // root.
        let bare = tmp.path().join("bare");
        std::fs::create_dir_all(&bare).expect("create bare");
        let fallback = scoped_skill_dirs(
            AgentType::KimiCode,
            AgentSkillScope::Project,
            Some(bare.to_str().expect("utf-8 path")),
        )
        .expect("fallback dirs");
        assert_eq!(fallback[0], bare.join(".kimi-code/skills"));

        // The LIST path must resolve the same base as the WRITE path.
        let saved = repo.join(".kimi-code/skills").join("demo");
        std::fs::create_dir_all(&saved).expect("create skill dir");
        std::fs::write(saved.join("SKILL.md"), "---\nname: demo\n---\nbody\n")
            .expect("write SKILL.md");
        // Under a home of the test's own: the listing also reads Heph Work's skill
        // store (who owns each skill), which must not be the real one.
        let home = tmp.path().join("home");
        let listed = temp_env::with_vars(
            [
                ("HOME", Some(home.as_os_str())),
                ("USERPROFILE", Some(home.as_os_str())),
                ("KIMI_CODE_HOME", None),
            ],
            || {
                tokio::runtime::Runtime::new()
                    .expect("runtime")
                    .block_on(acp_list_agent_skills(
                        AgentType::KimiCode,
                        Some(nested.to_string_lossy().to_string()),
                    ))
            },
        )
        .expect("list skills");
        assert!(
            listed.skills.iter().any(|s| s.id == "demo"),
            "skill saved at the git root must be listed from a nested workspace: {:?}",
            listed.skills
        );
        assert!(
            listed
                .locations
                .iter()
                .any(|l| l.path == repo.join(".kimi-code/skills").to_string_lossy()),
            "the listed project location must be the git root: {:?}",
            listed.locations
        );
    }

    #[test]
    fn parse_provider_model_emits_claude_custom_model_option_trio() {
        // A Claude provider that defines the custom model option must surface all
        // three ANTHROPIC_CUSTOM_MODEL_OPTION* env vars (Some => set) alongside
        // the standard model fields.
        let raw = r#"{
            "main": "gw/opus",
            "customOption": "gw/opus-preview",
            "customOptionName": "Gateway Opus",
            "customOptionDescription": "via gateway"
        }"#;
        let out = parse_provider_model(AgentType::ClaudeCode, Some(raw));
        assert_eq!(
            out.get("ANTHROPIC_CUSTOM_MODEL_OPTION"),
            Some(&Some("gw/opus-preview".to_string()))
        );
        assert_eq!(
            out.get("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
            Some(&Some("Gateway Opus".to_string()))
        );
        assert_eq!(
            out.get("ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION"),
            Some(&Some("via gateway".to_string()))
        );
        assert_eq!(out.get("ANTHROPIC_MODEL"), Some(&Some("gw/opus".to_string())));

        // Omitted custom keys are authoritative clears (None => remove from env),
        // matching the five model fields' overwrite semantics.
        let bare = parse_provider_model(AgentType::ClaudeCode, Some(r#"{"main":"x"}"#));
        assert_eq!(bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION"), Some(&None));
        assert_eq!(bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"), Some(&None));
        assert_eq!(
            bare.get("ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION"),
            Some(&None)
        );
    }

    #[test]
    fn parse_provider_model_emits_claude_default_fable_model() {
        // `fable` is a provider-owned pin like the other model fields: a value
        // sets ANTHROPIC_DEFAULT_FABLE_MODEL (trimmed), and an omitted one is an
        // authoritative clear, so the previous provider's Fable pin cannot
        // survive a bind or a provider edit.
        let out = parse_provider_model(
            AgentType::ClaudeCode,
            Some(r#"{"opus":"gw/opus","fable":" gw/fable "}"#),
        );
        assert_eq!(
            out.get("ANTHROPIC_DEFAULT_FABLE_MODEL"),
            Some(&Some("gw/fable".to_string()))
        );
        assert_eq!(
            out.get("ANTHROPIC_DEFAULT_OPUS_MODEL"),
            Some(&Some("gw/opus".to_string()))
        );

        let bare = parse_provider_model(AgentType::ClaudeCode, Some(r#"{"main":"x"}"#));
        assert_eq!(bare.get("ANTHROPIC_DEFAULT_FABLE_MODEL"), Some(&None));
    }

    #[test]
    fn parse_provider_model_codex_uses_default_slug() {
        // A structured codex catalog resolves OPENAI_MODEL to its default slug,
        // not the whole JSON blob.
        let raw = r#"{"models":[{"slug":"gw/a","base":"gpt-5.4"},{"slug":"gw/b","base":"gpt-5.4"}],"default":"gw/b"}"#;
        let out = parse_provider_model(AgentType::Codex, Some(raw));
        assert_eq!(out.get("OPENAI_MODEL"), Some(&Some("gw/b".to_string())));

        // A legacy plain slug passes through as the model.
        let legacy = parse_provider_model(AgentType::Codex, Some("gpt-5.5"));
        assert_eq!(legacy.get("OPENAI_MODEL"), Some(&Some("gpt-5.5".to_string())));

        // No models → OPENAI_MODEL cleared (None).
        let empty = parse_provider_model(AgentType::Codex, Some(r#"{"models":[]}"#));
        assert_eq!(empty.get("OPENAI_MODEL"), Some(&None));
    }

    #[test]
    fn merge_json_values_clears_stale_custom_model_option_via_null() {
        // The local-config cascade (cascade_update_agent_config) encodes a
        // cleared model key as JSON-null. merge_json_values must DELETE that key
        // from the on-disk config (nested under `env`) while preserving sibling
        // keys — this is what stops a stale ANTHROPIC_CUSTOM_MODEL_OPTION* in
        // ~/.claude/settings.json from winning after binding to a provider that
        // omits the trio (parse_provider_model yields `None` => null here).
        let mut base = serde_json::json!({
            "env": {
                "ANTHROPIC_CUSTOM_MODEL_OPTION": "gw/opus-stale",
                "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": "Stale",
                "ANTHROPIC_MODEL": "keep-me"
            }
        });
        let patch = serde_json::json!({
            "env": {
                "ANTHROPIC_CUSTOM_MODEL_OPTION": null,
                "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": null
            }
        });
        merge_json_values(&mut base, &patch);
        let env = base
            .get("env")
            .and_then(|v| v.as_object())
            .expect("env object survives the merge");
        assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION"));
        assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"));
        assert_eq!(
            env.get("ANTHROPIC_MODEL").and_then(|v| v.as_str()),
            Some("keep-me")
        );
    }

    #[test]
    fn merge_json_values_never_materializes_a_removal_into_a_missing_parent() {
        // The regression: binding a Claude provider that configures NO models
        // against a ~/.claude/settings.json that has no `env` object yet. Every
        // ANTHROPIC_*_MODEL entry of the cascade patch is a removal, and the old
        // merge copied the whole `env` subtree in verbatim because the key was
        // absent — writing the sentinels out as real JSON nulls. The Claude Code
        // CLI stringifies settings env into `process.env`, so those became the
        // model name "null" and every row of the composer's model picker read
        // `null`.
        let mut base = serde_json::json!({ "effortLevel": "high" });
        let patch = serde_json::json!({
            "env": {
                "ANTHROPIC_BASE_URL": "https://gw.example",
                "ANTHROPIC_AUTH_TOKEN": "sk-1",
                "ANTHROPIC_MODEL": null,
                "ANTHROPIC_DEFAULT_OPUS_MODEL": null,
                "ANTHROPIC_CUSTOM_MODEL_OPTION": null
            }
        });
        merge_json_values(&mut base, &patch);
        let env = base
            .get("env")
            .and_then(|v| v.as_object())
            .expect("env object created for the real values");
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").and_then(|v| v.as_str()),
            Some("https://gw.example")
        );
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN").and_then(|v| v.as_str()),
            Some("sk-1")
        );
        // Not "present and null" — absent.
        assert!(!env.contains_key("ANTHROPIC_MODEL"));
        assert!(!env.contains_key("ANTHROPIC_DEFAULT_OPUS_MODEL"));
        assert!(!env.contains_key("ANTHROPIC_CUSTOM_MODEL_OPTION"));
        // Untouched siblings survive.
        assert_eq!(
            base.get("effortLevel").and_then(|v| v.as_str()),
            Some("high")
        );
    }

    #[test]
    fn merge_json_values_skips_a_patch_subtree_that_is_only_removals() {
        // Same missing-parent case, but the patch has nothing real to add:
        // creating an empty `env` husk in a config that never had one would be
        // writing a key the user never asked for.
        let mut base = serde_json::json!({});
        merge_json_values(
            &mut base,
            &serde_json::json!({ "env": { "ANTHROPIC_MODEL": null } }),
        );
        assert!(!base.as_object().expect("object").contains_key("env"));

        // An object the patch author wrote as empty IS a value — it still lands.
        let mut base = serde_json::json!({});
        merge_json_values(&mut base, &serde_json::json!({ "env": {} }));
        assert_eq!(base.get("env"), Some(&serde_json::json!({})));
    }

    #[test]
    fn merge_json_values_strips_removals_when_replacing_a_mistyped_base() {
        // A base whose `env` is not an object can't be merged into, so the patch
        // replaces it — still without materializing the sentinels.
        let mut base = serde_json::json!({ "env": "not-an-object" });
        merge_json_values(
            &mut base,
            &serde_json::json!({ "env": { "ANTHROPIC_BASE_URL": "https://gw", "ANTHROPIC_MODEL": null } }),
        );
        assert_eq!(
            base.get("env"),
            Some(&serde_json::json!({ "ANTHROPIC_BASE_URL": "https://gw" }))
        );

        // Arrays are data, not key/value maps: a null element is preserved.
        let mut base = serde_json::json!({});
        merge_json_values(&mut base, &serde_json::json!({ "xs": [1, null, 2] }));
        assert_eq!(base.get("xs"), Some(&serde_json::json!([1, null, 2])));
    }

    #[test]
    fn agent_runtime_config_env_survives_a_non_string_value() {
        // A settings.json corrupted by the old merge (env values as JSON null)
        // must not cost the launch env everything else in the file: the bad
        // entries are skipped, the rest — including the credentials — still land.
        let config: AgentRuntimeConfig = serde_json::from_str(
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://gw","ANTHROPIC_MODEL":null,"PORT":8080}}"#,
        )
        .expect("a null env value must not fail the whole parse");
        assert_eq!(
            config.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://gw")
        );
        assert!(!config.env.contains_key("ANTHROPIC_MODEL"));
        assert!(!config.env.contains_key("PORT"));
    }

    #[test]
    fn fingerprint_config_is_deterministic() {
        let agent = AgentType::Codex;
        let mut env = BTreeMap::new();
        env.insert("OPENAI_BASE_URL".to_string(), "https://a".to_string());
        env.insert("OPENAI_API_KEY".to_string(), "k1".to_string());

        // `fingerprint_config` folds in the on-disk native config, so this test
        // must pin CODEX_HOME the way the Grok/Cursor fingerprint tests below
        // pin theirs. Reading the developer's real ~/.codex would make the
        // "same inputs → same fingerprint" assertions depend on whether another
        // test happened to be inside its own `temp_env` CODEX_HOME scope at the
        // time — temp_env mutates the process environment, and only tests that
        // take its lock are serialized against each other.
        let dir = tempfile::tempdir().expect("tempdir");
        temp_env::with_var("CODEX_HOME", Some(dir.path()), || {
            // Same inputs → same fingerprint (the native-config read is
            // identical across all calls in this test, so only the env varies).
            let fp1 = fingerprint_config(agent, &env);
            assert_eq!(fp1, fingerprint_config(agent, &env));

            // Changing a real config value changes the fingerprint.
            let mut env_changed = env.clone();
            env_changed.insert("OPENAI_API_KEY".to_string(), "k2".to_string());
            assert_ne!(fp1, fingerprint_config(agent, &env_changed));
        });
    }

    #[test]
    fn grok_fingerprint_tracks_config_toml_changes() {
        // Grok's ~/.grok/config.toml is edited via the Grok settings panel but
        // is NOT in `agent_local_config_path`, so `fingerprint_config` must fold
        // it in explicitly — otherwise `refresh_config_staleness` never marks a
        // running Grok session restart-required after a config.toml change.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        temp_env::with_var("GROK_HOME", Some(dir.path()), || {
            let env: BTreeMap<String, String> = BTreeMap::new();
            let empty_fp = fingerprint_config(AgentType::Grok, &env);

            std::fs::write(&path, "[models]\ndefault_reasoning_effort = \"low\"\n")
                .expect("write low");
            let low_fp = fingerprint_config(AgentType::Grok, &env);
            assert_ne!(
                empty_fp, low_fp,
                "adding ~/.grok/config.toml must change the fingerprint"
            );

            std::fs::write(&path, "[models]\ndefault_reasoning_effort = \"high\"\n")
                .expect("write high");
            let high_fp = fingerprint_config(AgentType::Grok, &env);
            assert_ne!(
                low_fp, high_fp,
                "changing default_reasoning_effort must change the fingerprint"
            );
        });
    }

    #[test]
    fn cursor_fingerprint_tracks_cli_config_changes() {
        // Cursor's ~/.cursor/cli-config.json (permission rules / sandbox) is
        // edited via the Cursor settings panel but is NOT in
        // `agent_local_config_path`, so `fingerprint_config` must fold it in
        // explicitly — otherwise a permission-rule change never marks a running
        // Cursor session restart-required.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cli-config.json");
        temp_env::with_var("CURSOR_CONFIG_DIR", Some(dir.path()), || {
            let env: BTreeMap<String, String> = BTreeMap::new();
            let empty_fp = fingerprint_config(AgentType::Cursor, &env);

            std::fs::write(&path, "{\"permissions\":{\"allow\":[\"Shell(ls)\"]}}")
                .expect("write allow");
            let allow_fp = fingerprint_config(AgentType::Cursor, &env);
            assert_ne!(
                empty_fp, allow_fp,
                "adding cli-config.json must change the fingerprint"
            );

            std::fs::write(&path, "{\"permissions\":{\"deny\":[\"Shell(rm)\"]}}")
                .expect("write deny");
            let deny_fp = fingerprint_config(AgentType::Cursor, &env);
            assert_ne!(
                allow_fp, deny_fp,
                "changing permission rules must change the fingerprint"
            );
        });
    }

    #[test]
    fn cursor_structured_config_merges_preserving_unknown_keys() {
        // The panel's structured save must only touch the managed keys —
        // editor prefs and other CLI-owned keys survive verbatim, and
        // empty-string scalars remove their key.
        let base = r#"{
  "version": 1,
  "editor": { "vimMode": true },
  "approvalMode": "allowlist",
  "sandbox": { "mode": "disabled", "networkAccess": "full" },
  "permissions": { "allow": ["Shell(ls)"], "deny": [] }
}"#;
        let patch = crate::acp::types::CursorStructuredConfig {
            sandbox_mode: Some("enabled".to_string()),
            permissions_allow: Some(vec![
                "Shell(npm run build)".to_string(),
                "  ".to_string(), // blank rows are dropped
            ]),
            permissions_deny: None, // untouched
        };
        let merged = apply_cursor_structured_config(base, &patch).expect("merge");
        let v: serde_json::Value = serde_json::from_str(&merged).expect("valid json");
        assert_eq!(v.pointer("/editor/vimMode"), Some(&serde_json::json!(true)));
        assert_eq!(
            v.pointer("/sandbox/networkAccess"),
            Some(&serde_json::json!("full"))
        );
        assert!(
            v.get("approvalMode").is_none(),
            "the legacy approvalMode key is dropped: the CLI never reads it \
             from cli-config.json"
        );
        assert_eq!(v.pointer("/sandbox/mode"), Some(&serde_json::json!("enabled")));
        assert_eq!(
            v.pointer("/permissions/allow"),
            Some(&serde_json::json!(["Shell(npm run build)"]))
        );
        assert_eq!(v.pointer("/permissions/deny"), Some(&serde_json::json!([])));
    }

    #[tokio::test]
    async fn cursor_probe_env_materializes_key_and_scrubs_base_url() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;

        // API-key mode: the form value wins over saved env and is trimmed; the
        // base URL is always scrubbed to empty (⇒ removed by run_cursor_probe).
        let env = cursor_probe_env(&db, Some("  my-key  ")).await;
        assert_eq!(env.get("CURSOR_API_KEY").map(String::as_str), Some("my-key"));
        assert_eq!(
            env.get("CURSOR_API_BASE_URL").map(String::as_str),
            Some("")
        );

        // Subscription passes an empty key → present but empty, so the probe
        // strips any inherited value instead of leaking it.
        let cleared = cursor_probe_env(&db, Some("")).await;
        assert_eq!(cleared.get("CURSOR_API_KEY").map(String::as_str), Some(""));
        assert_eq!(
            cleared.get("CURSOR_API_BASE_URL").map(String::as_str),
            Some("")
        );

        // No override + empty DB → key still materialized empty.
        let none = cursor_probe_env(&db, None).await;
        assert_eq!(none.get("CURSOR_API_KEY").map(String::as_str), Some(""));
        assert_eq!(
            none.get("CURSOR_API_BASE_URL").map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn parse_cursor_models_reads_id_label_and_default() {
        // Verbatim shape of `cursor-agent models` (id - label [(default)]).
        let stdout = "Available models\n\n\
             auto - Auto (default)\n\
             claude-opus-4-8-high - Opus 4.8 1M\n\
             gpt-5.3-codex - Codex 5.3\n\
             claude-fable-5-thinking-high - Fable 5 1M Thinking (NO ZDR)\n";
        let (models, default_model) = parse_cursor_models(stdout);

        // The "Available models" header (has whitespace, no " - ") is skipped.
        assert_eq!(models.len(), 4);
        assert_eq!(default_model.as_deref(), Some("auto"));

        assert_eq!(models[0].id, "auto");
        assert_eq!(models[0].label, "Auto");
        assert!(models[0].is_default);

        assert_eq!(models[1].id, "claude-opus-4-8-high");
        assert_eq!(models[1].label, "Opus 4.8 1M");
        assert!(!models[1].is_default);

        // A parenthetical that isn't the default marker stays in the label.
        assert_eq!(models[3].label, "Fable 5 1M Thinking (NO ZDR)");
    }

    // `cursor-agent status` reports a login from token PRESENCE alone, so it
    // keeps saying "authenticated" long after the access token has aged out —
    // while `cursor-agent acp` refuses every `session/new` for exactly that
    // token. The one thing in the status output that tells them apart is the
    // `getMe` branch, and the panel's card is read off it.
    #[test]
    fn cursor_credential_verified_separates_a_stored_login_from_a_working_one() {
        // Real shape when the token still works.
        let working = serde_json::json!({
            "status": "authenticated",
            "isAuthenticated": true,
            "hasAccessToken": true,
            "hasRefreshToken": true,
            "userInfo": { "email": "itpkcn@gmail.com" }
        });
        assert_eq!(cursor_credential_verified(&working), Some(true));

        // Real shape when it does not: `isAuthenticated` is STILL true.
        let expired = serde_json::json!({
            "status": "authenticated",
            "isAuthenticated": true,
            "hasAccessToken": true,
            "hasRefreshToken": true,
            "message": "Logged in (unable to fetch user details)"
        });
        assert_eq!(cursor_credential_verified(&expired), Some(false));

        // The CLI's other "no email" branch means `getMe` SUCCEEDED; it must
        // not be read as a broken credential.
        let no_details = serde_json::json!({
            "status": "authenticated",
            "isAuthenticated": true,
            "message": "Logged in (user details not available)"
        });
        assert_eq!(cursor_credential_verified(&no_details), Some(true));

        // Nothing to verify — the card already says "not signed in".
        for absent in [
            serde_json::json!({ "status": "unauthenticated", "isAuthenticated": false }),
            serde_json::json!({
                "status": "partially-authenticated",
                "isAuthenticated": false,
                "message": "Partially authenticated (missing refresh token)"
            }),
            serde_json::json!({}),
        ] {
            assert_eq!(cursor_credential_verified(&absent), None);
        }
    }

    #[test]
    fn parse_cursor_models_tolerates_ansi_markers_and_bare_ids() {
        // ANSI SGR + a leading list marker + a bare-id line with no label.
        let stdout =
            "\u{1b}[1mAvailable models\u{1b}[0m\n- gpt-5.2 - GPT-5.2\ncomposer-2.5\n";
        let (models, default_model) = parse_cursor_models(stdout);
        assert_eq!(default_model, None);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-5.2");
        assert_eq!(models[0].label, "GPT-5.2");
        // Bare id (no " - <label>") → id kept, label empty.
        assert_eq!(models[1].id, "composer-2.5");
        assert_eq!(models[1].label, "");
    }

    /// A Claude launch carries the `/model` picker ids of whoever owns the
    /// model list: the bound provider, else the unbound panel; never an id the
    /// per-agent env slipped under the launch key.
    #[tokio::test]
    async fn a_claude_launch_carries_the_picker_of_whoever_owns_the_models() {
        use crate::acp::claude_model_picker::{decode, LAUNCH_KEY};
        use crate::db::entities::agent_setting;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let setting = |provider: Option<i32>| agent_setting::Model {
            id: 1,
            agent_type: "claude_code".to_string(),
            registry_id: "claude-code".to_string(),
            enabled: true,
            sort_order: 0,
            installed_version: None,
            env_json: None,
            model_provider_id: provider,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let picked = |env: &BTreeMap<String, String>| env.get(LAUNCH_KEY).map(|raw| decode(raw));
        let gateway = || {
            BTreeMap::from([(
                "ANTHROPIC_BASE_URL".to_string(),
                "https://relay.example".to_string(),
            )])
        };

        store_claude_model_picker(
            &[
                " glm-5.2 ".to_string(),
                "kimi-k3".to_string(),
                "glm-5.2".to_string(),
            ],
            &db.conn,
        )
        .await
        .unwrap();
        let mut env = gateway();
        env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
        apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
        assert_eq!(
            picked(&env),
            Some(vec!["glm-5.2".to_string(), "kimi-k3".to_string()])
        );

        let provider = model_provider_service::create(
            &db.conn,
            "Relay".to_string(),
            "https://relay.example".to_string(),
            "sk".to_string(),
            "claude_code".to_string(),
            Some(r#"{"main":"qwen-4","pickerModels":["qwen-4"]}"#.to_string()),
        )
        .await
        .unwrap();
        let mut env = gateway();
        apply_claude_model_picker_env(Some(&setting(Some(provider.id))), &mut env, &db.conn).await;
        assert_eq!(picked(&env), Some(vec!["qwen-4".to_string()]));

        // A bound provider without picker ids adds none, the panel's included.
        let bare = model_provider_service::create(
            &db.conn,
            "Bare".to_string(),
            "https://relay.example".to_string(),
            "sk".to_string(),
            "claude_code".to_string(),
            Some(r#"{"main":"qwen-4"}"#.to_string()),
        )
        .await
        .unwrap();
        let mut env = gateway();
        env.insert(LAUNCH_KEY.to_string(), "[\"slipped\"]".to_string());
        apply_claude_model_picker_env(Some(&setting(Some(bare.id))), &mut env, &db.conn).await;
        assert_eq!(picked(&env), None);

        // Against Anthropic's own API (no gateway), none are added.
        store_claude_model_picker(&["glm-5.2".to_string()], &db.conn)
            .await
            .unwrap();
        let mut env = BTreeMap::new();
        apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
        assert_eq!(picked(&env), None);

        // Storing none clears the panel's.
        store_claude_model_picker(&[], &db.conn).await.unwrap();
        let mut env = gateway();
        apply_claude_model_picker_env(Some(&setting(None)), &mut env, &db.conn).await;
        assert_eq!(picked(&env), None);
        let too_many: Vec<String> = (0..=crate::acp::claude_model_picker::MAX_MODELS)
            .map(|i| format!("m{i}"))
            .collect();
        assert!(store_claude_model_picker(&too_many, &db.conn)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn find_connection_for_conversation_core_returns_info_when_bound() {
        // A live connection bound to the conversation → discovery returns its
        // id plus the current event_seq (informational; the viewer cold-attaches
        // with a full snapshot, not a cursor replay).
        use crate::acp::manager::ConnectionManager;
        use crate::models::AgentType;
        use crate::web::event_bridge::EventEmitter;

        let mgr = ConnectionManager::new();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        {
            let state = mgr.get_state("c1").await.expect("state present");
            let mut s = state.write().await;
            s.conversation_id = Some(42);
            s.event_seq = 7;
        }

        let info = acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            42,
            None,
            AgentType::ClaudeCode,
        )
        .await
        .expect("ok")
        .expect("a live connection is bound to conversation 42");
        assert_eq!(info.connection_id, "c1");
        assert_eq!(info.event_seq, 7);
    }

    #[tokio::test]
    async fn find_connection_for_conversation_core_none_when_unbound() {
        // No live connection owns the conversation → None (the client spawns +
        // owns one instead of attaching as a viewer).
        use crate::acp::manager::ConnectionManager;
        use crate::models::AgentType;
        use crate::web::event_bridge::EventEmitter;

        let mgr = ConnectionManager::new();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        assert!(acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            999,
            None,
            AgentType::ClaudeCode
        )
        .await
        .expect("ok")
        .is_none());
    }

    #[tokio::test]
    async fn find_connection_for_conversation_core_falls_back_to_session_id() {
        // A live connection exists with its external_id set but its
        // conversation_id NOT yet bound (the pre-first-prompt window). The
        // by-conversation lookup misses; the session_id fallback finds it, so a
        // second client opening the same historical conversation attaches as a
        // viewer instead of reusing-as-owner and later killing the connection.
        use crate::acp::manager::ConnectionManager;
        use crate::models::AgentType;
        use crate::web::event_bridge::EventEmitter;

        let mgr = ConnectionManager::new();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        {
            let state = mgr.get_state("c1").await.expect("state present");
            let mut s = state.write().await;
            s.external_id = Some("sess-abc".to_string());
            s.event_seq = 3;
            // conversation_id intentionally left None.
        }

        // by-conversation misses, no session fallback → None.
        assert!(
            acp_find_connection_for_conversation_core(
                &mgr,
                &db.conn,
                42,
                None,
                AgentType::ClaudeCode
            )
            .await
            .expect("ok")
            .is_none(),
            "without a session_id fallback an unbound connection is undiscoverable"
        );

        // session fallback finds the live owner (matching agent_type).
        let info = acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            42,
            Some("sess-abc"),
            AgentType::ClaudeCode,
        )
        .await
        .expect("ok")
        .expect("session_id fallback finds the unbound live connection");
        assert_eq!(info.connection_id, "c1");
        assert_eq!(info.event_seq, 3);

        // a non-matching session id still misses.
        assert!(acp_find_connection_for_conversation_core(
            &mgr,
            &db.conn,
            42,
            Some("other"),
            AgentType::ClaudeCode
        )
        .await
        .expect("ok")
        .is_none());

        // the SAME session id but a DIFFERENT agent_type must NOT match
        // (external_id is unique only per agent) — otherwise a viewer could
        // attach to the wrong agent's connection.
        assert!(
            acp_find_connection_for_conversation_core(
                &mgr,
                &db.conn,
                42,
                Some("sess-abc"),
                AgentType::Codex
            )
            .await
            .expect("ok")
            .is_none(),
            "external_id fallback must be scoped by agent_type"
        );
    }

    #[tokio::test]
    async fn find_connection_for_conversation_core_none_when_terminal_status() {
        // A connection bound to the conversation but already in a terminal
        // status (teardown wrote it before the map entry was removed) is NOT a
        // live attach target → None, so the viewer reads persisted detail
        // instead of attaching to a dying stream.
        use crate::acp::manager::ConnectionManager;
        use crate::models::AgentType;
        use crate::web::event_bridge::EventEmitter;

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        for terminal in [ConnectionStatus::Disconnected, ConnectionStatus::Error] {
            let mgr = ConnectionManager::new();
            mgr.insert_test_connection("c1", AgentType::ClaudeCode, None, EventEmitter::Noop)
                .await;
            {
                let state = mgr.get_state("c1").await.expect("state present");
                let mut s = state.write().await;
                s.conversation_id = Some(42);
                s.status = terminal.clone();
            }
            assert!(
                acp_find_connection_for_conversation_core(
                    &mgr,
                    &db.conn,
                    42,
                    None,
                    AgentType::ClaudeCode
                )
                .await
                .expect("ok")
                .is_none(),
                "terminal status {terminal:?} must not be returned as a live connection"
            );
        }
    }

    #[test]
    fn sanitize_custom_version_accepts_version_like_inputs() {
        assert_eq!(sanitize_custom_version("0.44.1").as_deref(), Some("0.44.1"));
        assert_eq!(
            sanitize_custom_version("  v1.2.3 ").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(
            sanitize_custom_version("2026.5.20").as_deref(),
            Some("2026.5.20")
        );
        assert_eq!(
            sanitize_custom_version("1.2.3-beta.1").as_deref(),
            Some("1.2.3-beta.1")
        );
        assert_eq!(
            sanitize_custom_version("1.0.0+build.5").as_deref(),
            Some("1.0.0+build.5")
        );
    }

    #[test]
    fn sanitize_custom_version_rejects_invalid_inputs() {
        for bad in [
            "",
            "   ",
            "latest",
            "next",
            "v",
            "2",
            "v9",
            "1.2 .3",
            "1.2.3@evil",
            "../etc",
        ] {
            assert_eq!(
                sanitize_custom_version(bad),
                None,
                "expected {bad:?} rejected"
            );
        }
    }

    #[test]
    fn build_npm_install_spec_uses_registry_when_no_override() {
        assert_eq!(
            build_npm_install_spec("@google/gemini-cli@0.44.1", None).unwrap(),
            "@google/gemini-cli@0.44.1"
        );
        assert_eq!(
            build_npm_install_spec("@google/gemini-cli@0.44.1", Some("  ")).unwrap(),
            "@google/gemini-cli@0.44.1"
        );
    }

    #[test]
    fn build_npm_install_spec_applies_custom_version() {
        assert_eq!(
            build_npm_install_spec("@google/gemini-cli@0.44.1", Some("0.43.0")).unwrap(),
            "@google/gemini-cli@0.43.0"
        );
        // Scoped/plain package name is preserved; a leading `v` is stripped.
        assert_eq!(
            build_npm_install_spec("cline@3.0.9", Some("v2.0.0")).unwrap(),
            "cline@2.0.0"
        );
    }

    #[test]
    fn build_npm_install_spec_rejects_invalid_override() {
        assert!(build_npm_install_spec("cline@3.0.9", Some("latest")).is_err());
    }

    #[test]
    fn apply_custom_version_to_url_substitutes_all_occurrences() {
        // Codex URL embeds the version twice (path tag + asset filename).
        let codex = "https://github.com/zed-industries/codex-acp/releases/download/v0.15.0/codex-acp-0.15.0-aarch64-apple-darwin.tar.gz";
        assert_eq!(
            apply_custom_version_to_url(codex, "0.15.0", "0.14.0"),
            "https://github.com/zed-industries/codex-acp/releases/download/v0.14.0/codex-acp-0.14.0-aarch64-apple-darwin.tar.gz"
        );

        // OpenCode URL embeds the version once (path tag only).
        let opencode = "https://github.com/anomalyco/opencode/releases/download/v1.15.12/opencode-darwin-arm64.zip";
        assert_eq!(
            apply_custom_version_to_url(opencode, "1.15.12", "1.16.0"),
            "https://github.com/anomalyco/opencode/releases/download/v1.16.0/opencode-darwin-arm64.zip"
        );
    }

    #[test]
    fn parses_npm_global_prefix_stdout() {
        let prefix = npm_global_prefix_from_stdout(b"npm-prefix\n");
        assert_eq!(prefix.as_deref(), Some(Path::new("npm-prefix")));

        assert_eq!(npm_global_prefix_from_stdout(b"\n"), None);
    }

    #[test]
    fn resolves_npx_command_from_npm_prefix_bin_dir() {
        let prefix = unique_test_dir("npm-prefix");
        let bin_dir = npm_prefix_bin_dir(&prefix);
        std::fs::create_dir_all(&bin_dir).expect("create npm prefix bin directory");

        #[cfg(windows)]
        let command_path = bin_dir.join("gemini.cmd");
        #[cfg(not(windows))]
        let command_path = bin_dir.join("gemini");

        std::fs::write(&command_path, "").expect("write command shim");
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;

            let mut permissions = std::fs::metadata(&command_path)
                .expect("read command shim metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&command_path, permissions)
                .expect("mark command shim executable");
        }

        let resolved = resolve_npx_command_from_npm_prefix("gemini", &prefix);

        assert_eq!(resolved.as_deref(), Some(command_path.as_path()));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[tokio::test]
    async fn does_not_cache_failed_npm_global_prefix_resolution() {
        let cache = tokio::sync::OnceCell::const_new();
        let first = cached_npm_global_prefix_with(&cache, || async { None }).await;
        assert_eq!(first, None);

        let expected = PathBuf::from("npm-prefix");
        let second =
            cached_npm_global_prefix_with(&cache, || async { Some(expected.clone()) }).await;

        assert_eq!(second, Some(expected));
    }

    #[cfg(not(windows))]
    #[test]
    fn ignores_non_executable_npx_command_from_npm_prefix_bin_dir() {
        let prefix = unique_test_dir("npm-prefix-non-executable");
        let bin_dir = npm_prefix_bin_dir(&prefix);
        std::fs::create_dir_all(&bin_dir).expect("create npm prefix bin directory");
        let command_path = bin_dir.join("gemini");
        std::fs::write(&command_path, "").expect("write command shim");

        let resolved = resolve_npx_command_from_npm_prefix("gemini", &prefix);

        assert_eq!(resolved, None);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn npx_command_resolution_checks_local_bin_before_npm_prefix() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().expect("tempdir");
        let bin_dir = home.path().join(".local").join("bin");
        let prefix = home.path().join("npm-prefix");
        let prefix_bin_dir = npm_prefix_bin_dir(&prefix);
        let cmd = "heph-work-test-local-bin-npx-agent";
        let command_path = bin_dir.join(cmd);
        // Only in the npm prefix: the list path must still fall through to it.
        let prefix_only_cmd = "heph-work-test-npm-prefix-only-npx-agent";
        let prefix_only_path = prefix_bin_dir.join(prefix_only_cmd);
        for path in [
            bin_dir.join(cmd),
            prefix_bin_dir.join(cmd),
            prefix_only_path.clone(),
        ] {
            std::fs::create_dir_all(path.parent().expect("bin directory"))
                .expect("create bin directory");
            std::fs::write(&path, "").expect("write command");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("mark command executable");
        }

        let (direct, listed, listed_prefix_only) =
            temp_env::async_with_vars([("HOME", Some(home.path()))], async {
                let direct = resolve_npx_command(cmd).await;
                let mut resolver = NpxCommandResolver {
                    request_npm_prefix: Some(Some(prefix.clone())),
                    ..Default::default()
                };
                let listed = resolver.resolve_for_list(AgentType::KimiCode, cmd).await;
                let listed_prefix_only = resolver
                    .resolve_for_list(AgentType::KimiCode, prefix_only_cmd)
                    .await;
                (direct, listed, listed_prefix_only)
            })
            .await;

        assert_eq!(direct.as_deref(), Some(command_path.as_path()));
        assert_eq!(listed.as_deref(), Some(command_path.as_path()));
        assert_eq!(
            listed_prefix_only.as_deref(),
            Some(prefix_only_path.as_path())
        );
    }

    /// A `grok` in `~/.grok/bin` (`grok.exe` on Windows) counts as Grok's
    /// native install unless it is the npm package's copy, the one `npm
    /// uninstall -g` leaves behind: recorded as npm's, or, with no record,
    /// laid out as the npm package lays it out (see the layout tests below).
    #[test]
    fn grok_native_install_counts_any_copy_but_the_npm_packages() {
        let home = tempfile::tempdir().expect("tempdir");
        let grok_dir = home.path().join(".grok");
        let bin = grok_dir
            .join("bin")
            .join(binary_cache::executable_file_name("grok"));
        let config = grok_dir.join("config.toml");
        let found = || grok_native_install(home.path(), "grok");

        std::fs::create_dir_all(&grok_dir).expect("create grok dir");
        std::fs::write(&config, "[cli]\r\ninstaller = \"internal\"\r\n").expect("write config");
        assert_eq!(found(), None, "an installer record alone is not an install");

        std::fs::create_dir_all(bin.parent().expect("bin dir")).expect("create bin dir");
        std::fs::write(&bin, "").expect("write grok");
        // The record as `install.ps1` writes it, with CRLF line endings.
        assert_eq!(found().as_deref(), Some(bin.as_path()));

        // Without an npm record, a copy with no build of the npm package's
        // beside it still counts.
        for other in ["", "[cli]\nauto_update = false\n", "not = [toml"] {
            std::fs::write(&config, other).expect("write config");
            assert_eq!(found().as_deref(), Some(bin.as_path()), "config: {other:?}");
        }
        std::fs::remove_file(&config).expect("remove config");
        assert_eq!(found().as_deref(), Some(bin.as_path()), "no config");

        // What `@xai-official/grok`'s postinstall writes; its copy outlives
        // `npm uninstall -g`.
        std::fs::write(&config, "[cli]\ninstaller = \"npm\"\nauto_update = true\n")
            .expect("write config");
        assert_eq!(found(), None);
    }

    /// Where npm skipped the postinstall, the package's launcher unpacks the
    /// build on its first run and records no installer, and the copy is told
    /// apart by its layout. This is the Windows one, which the test can build
    /// on any host: `grok.exe` copied from the `grok-<version>.exe` beside it.
    #[test]
    fn grok_native_install_skips_an_unrecorded_copy_of_an_npm_build() {
        let home = tempfile::tempdir().expect("tempdir");
        let grok_dir = home.path().join(".grok");
        let bin_dir = grok_dir.join("bin");
        let bin = bin_dir.join(binary_cache::executable_file_name("grok"));
        let build_name = |stem: &str| format!("{stem}{}", std::env::consts::EXE_SUFFIX);
        let build = bin_dir.join(build_name("grok-1.0.70"));
        let config = grok_dir.join("config.toml");
        let found = || grok_native_install(home.path(), "grok");

        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::fs::write(&build, "build 1.0.70").expect("write build");
        std::fs::write(&bin, "build 1.0.70").expect("write copy");
        // The launcher's first run leaves no config; a turn then writes one
        // with a `[cli]` table and still no installer.
        assert_eq!(found(), None, "no config");
        std::fs::write(&config, "[cli]\nauto_update = true\n").expect("write config");
        assert_eq!(found(), None, "no installer");

        // A record decides over the layout.
        std::fs::write(&config, "[cli]\ninstaller = \"internal\"\n").expect("write config");
        assert_eq!(found().as_deref(), Some(bin.as_path()));
        std::fs::remove_file(&config).expect("remove config");

        // A `grok` that is no copy of that build counts, and so does one beside
        // files that only look like builds (the pager's, another `grok-…`).
        std::fs::write(&bin, "another build").expect("write other");
        assert_eq!(found().as_deref(), Some(bin.as_path()));
        std::fs::remove_file(&build).expect("remove build");
        for name in ["grok-pager-1.0.70", "grok-latest"] {
            let lookalike = bin_dir.join(build_name(name));
            std::fs::write(&lookalike, "another build").expect("write lookalike");
            assert_eq!(found().as_deref(), Some(bin.as_path()), "{name}");
            std::fs::remove_file(&lookalike).expect("remove lookalike");
        }
    }

    /// The Unix layout: npm links `grok` to the bare name of the build beside
    /// it, where Grok's own installers link it into `~/.grok/downloads`.
    #[cfg(unix)]
    #[test]
    fn grok_native_install_skips_an_unrecorded_link_to_an_npm_build() {
        use std::os::unix::fs::symlink;

        let home = tempfile::tempdir().expect("tempdir");
        let grok_dir = home.path().join(".grok");
        let bin_dir = grok_dir.join("bin");
        let downloads = grok_dir.join("downloads");
        let bin = bin_dir.join("grok");
        let found = || grok_native_install(home.path(), "grok");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::fs::create_dir_all(&downloads).expect("create downloads");
        std::fs::write(bin_dir.join("grok-1.0.70"), "build 1.0.70").expect("write build");
        std::fs::write(downloads.join("grok-macos-aarch64"), "build").expect("write download");
        let relink = |target: &Path| {
            let _ = std::fs::remove_file(&bin);
            symlink(target, &bin).expect("link grok");
        };

        // What the npm launcher and postinstall leave, with no record.
        relink(Path::new("grok-1.0.70"));
        assert_eq!(found(), None);
        std::fs::write(grok_dir.join("config.toml"), "[cli]\nauto_update = true\n")
            .expect("write config");
        assert_eq!(found(), None, "a config without an installer");

        // install.sh's relative link, and the absolute one it makes when the
        // bin and download directories have different parents.
        let absolute = downloads.join("grok-macos-aarch64");
        for target in [
            Path::new("../downloads/grok-macos-aarch64"),
            absolute.as_path(),
        ] {
            relink(target);
            assert_eq!(found().as_deref(), Some(bin.as_path()), "{target:?}");
        }
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn grok_native_install_is_the_last_npx_fallback() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().expect("tempdir");
        let grok_dir = home.path().join(".grok");
        let native_bin = grok_dir.join("bin");
        let local_bin = home.path().join(".local").join("bin");
        let prefix = home.path().join("npm-prefix");
        let prefix_bin = npm_prefix_bin_dir(&prefix);
        // Names nothing on the real PATH or npm prefix can answer.
        let native_only = "heph-work-test-grok-native-only";
        let with_local_bin = "heph-work-test-grok-native-and-local-bin";
        let with_npm = "heph-work-test-grok-native-and-npm-prefix";
        for path in [
            native_bin.join(native_only),
            native_bin.join(with_local_bin),
            local_bin.join(with_local_bin),
            native_bin.join(with_npm),
            prefix_bin.join(with_npm),
        ] {
            std::fs::create_dir_all(path.parent().expect("bin directory"))
                .expect("create bin directory");
            std::fs::write(&path, "").expect("write command");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("mark command executable");
        }
        std::fs::write(
            grok_dir.join("config.toml"),
            "[cli]\ninstaller = \"internal\"\n",
        )
        .expect("write config");

        let got = temp_env::async_with_vars([("HOME", Some(home.path()))], async {
            let mut resolver = NpxCommandResolver {
                request_npm_prefix: Some(Some(prefix.clone())),
                ..Default::default()
            };
            (
                resolve_npx_command(native_only).await,
                resolve_npx_command_for(AgentType::Grok, native_only).await,
                resolve_npx_command_for(AgentType::KimiCode, native_only).await,
                is_cmd_available(AgentType::Grok, native_only).await,
                resolver
                    .resolve_for_list(AgentType::Grok, native_only)
                    .await,
                // Asked after Grok's lookup cached the command.
                resolver
                    .resolve_for_list(AgentType::KimiCode, native_only)
                    .await,
                resolve_npx_command_for(AgentType::Grok, with_local_bin).await,
                resolver.resolve_for_list(AgentType::Grok, with_npm).await,
            )
        })
        .await;

        let native = native_bin.join(native_only);
        assert_eq!(got.0, None);
        assert_eq!(got.1.as_deref(), Some(native.as_path()));
        assert_eq!(got.2, None, "only Grok looks in ~/.grok/bin");
        assert!(got.3, "the connect guard agrees");
        assert_eq!(got.4.as_deref(), Some(native.as_path()), "the list agrees");
        assert_eq!(
            got.5, None,
            "the list cache does not leak it to another agent"
        );
        assert_eq!(
            got.6.as_deref(),
            Some(local_bin.join(with_local_bin).as_path()),
            "~/.local/bin still wins"
        );
        assert_eq!(
            got.7.as_deref(),
            Some(prefix_bin.join(with_npm).as_path()),
            "the npm copy still wins"
        );
    }

    fn write_skill_md(name: &str, body: &str) -> (PathBuf, PathBuf) {
        let dir = unique_test_dir(name);
        let path = dir.join("SKILL.md");
        std::fs::write(&path, body).expect("write skill markdown");
        (dir, path)
    }

    #[test]
    fn frontmatter_scalar_strips_quotes_and_rejects_blocks() {
        assert_eq!(
            parse_frontmatter_scalar(" \"hello world\"  ").as_deref(),
            Some("hello world")
        );
        assert_eq!(
            parse_frontmatter_scalar(" 'single quoted' ").as_deref(),
            Some("single quoted")
        );
        assert_eq!(
            parse_frontmatter_scalar("  unquoted value  ").as_deref(),
            Some("unquoted value")
        );
        assert_eq!(parse_frontmatter_scalar("   ").as_deref(), None);
        assert_eq!(parse_frontmatter_scalar(" |").as_deref(), None);
        assert_eq!(parse_frontmatter_scalar(" > folded").as_deref(), None);
    }

    #[test]
    fn skill_description_reads_top_level_description() {
        let (dir, path) = write_skill_md(
            "skill-top-desc",
            "---\nname: demo\ndescription: top level desc\n---\nbody\n",
        );
        assert_eq!(
            read_skill_description(&path).as_deref(),
            Some("top level desc")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_prefers_nested_short_description() {
        let (dir, path) = write_skill_md(
            "skill-short-desc",
            "---\nname: demo\ndescription: long fallback\nmetadata:\n  short-description: pithy summary\n---\nbody\n",
        );
        assert_eq!(
            read_skill_description(&path).as_deref(),
            Some("pithy summary")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_falls_back_when_no_short() {
        let (dir, path) = write_skill_md(
            "skill-fallback",
            "---\nname: demo\ndescription: \"quoted fallback\"\nmetadata:\n  other: value\n---\nbody\n",
        );
        assert_eq!(
            read_skill_description(&path).as_deref(),
            Some("quoted fallback")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_ignores_nested_description_key() {
        // A nested `description:` (e.g. inside `metadata:` or a tool block)
        // must not be picked up as the top-level fallback.
        let (dir, path) = write_skill_md(
            "skill-nested-desc",
            "---\nname: demo\nmetadata:\n  description: nested only\n---\nbody\n",
        );
        assert_eq!(read_skill_description(&path), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_requires_frontmatter_fence() {
        let (dir, path) = write_skill_md(
            "skill-no-fence",
            "name: demo\ndescription: not really frontmatter\n",
        );
        assert_eq!(read_skill_description(&path), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_stops_at_closing_fence() {
        let (dir, path) = write_skill_md(
            "skill-closed",
            "---\nname: demo\n---\ndescription: in body, not frontmatter\n",
        );
        assert_eq!(read_skill_description(&path), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_handles_utf8_content() {
        let (dir, path) = write_skill_md(
            "skill-utf8",
            "---\nname: demo\ndescription: 中文 描述 🚀\n---\nbody\n",
        );
        assert_eq!(
            read_skill_description(&path).as_deref(),
            Some("中文 描述 🚀")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn skill_description_returns_none_for_missing_file() {
        let dir = unique_test_dir("skill-missing");
        let path = dir.join("does-not-exist.md");
        assert_eq!(read_skill_description(&path), None);
        let _ = std::fs::remove_dir_all(dir);
    }

     #[test]
    fn uvx_python_args_pins_interpreter_or_is_empty() {
        assert_eq!(
            uvx_python_args(Some("3.13")),
            vec!["--python".to_string(), "3.13".to_string()]
        );
        assert!(uvx_python_args(None).is_empty());
    }

    /// The script flags reach exactly the packages whose install needs their
    /// scripts, and name the package, which npm 12 needs before it runs a
    /// script of a global install or an `npx` run.
    #[test]
    fn installs_name_the_packages_whose_scripts_npm_must_run() {
        for (specs, name) in [
            (
                &["@xai-official/grok@1.0.92", "@xai-official/grok"][..],
                "@xai-official/grok",
            ),
        ] {
            for spec in specs {
                assert_eq!(
                    npm_run_scripts_args(spec),
                    [
                        "--ignore-scripts=false".to_string(),
                        format!("--allow-scripts={name}"),
                    ],
                    "{spec}"
                );
            }
        }
        // Every other agent keeps the user's own script policy, and so does a
        // package whose name only starts like one of those.
        for spec in [
            "deepseek-acp@0.13.0",
            "@xai-official/grok-darwin-arm64@1.0.77",
            "@xai-official/grok-plugin@1.0.0",
        ] {
            assert!(npm_run_scripts_args(spec).is_empty(), "{spec}");
        }
    }

    #[test]
    fn kimi_parse_provider_model_uses_kimi_model_name() {
        let out = parse_provider_model(AgentType::KimiCode, Some("kimi-for-coding"));
        assert_eq!(
            out.get("KIMI_MODEL_NAME"),
            Some(&Some("kimi-for-coding".to_string()))
        );
        assert!(!out.contains_key("OPENAI_MODEL"));
    }

    #[test]
    fn kimi_managed_block_writes_provider_model_and_default() {
        let spec = KimiManagedSpec {
            interface_type: "anthropic".to_string(),
            base_url: Some("https://api.anthropic.com".to_string()),
            api_key: Some("sk-ant".to_string()),
            env: BTreeMap::new(),
            model: "claude-opus-4-7".to_string(),
            max_context_size: Some(200_000),
            capabilities: Vec::new(),
            support_efforts: Vec::new(),
            default_effort: None,
        };
        let mut doc = toml::Value::Table(toml::map::Map::new());
        // Pre-existing user content that must survive a managed-block write.
        doc.as_table_mut()
            .unwrap()
            .insert("telemetry".to_string(), toml::Value::Boolean(true));
        apply_kimi_managed_block(&mut doc, Some(&spec)).expect("write managed block");
        // Round-trip through the serializer the real writer uses.
        let serialized = toml::to_string_pretty(&doc).expect("serialize");
        let reparsed: toml::Value = serialized.parse().expect("valid toml");
        let t = reparsed.as_table().unwrap();
        assert_eq!(t.get("telemetry").and_then(toml::Value::as_bool), Some(true));
        assert_eq!(
            t.get("default_model").and_then(toml::Value::as_str),
            Some(KIMI_MANAGED_MODEL_ALIAS)
        );
        let provider = t
            .get("providers")
            .and_then(|p| p.get(KIMI_MANAGED_PROVIDER))
            .and_then(toml::Value::as_table)
            .expect("managed provider present");
        assert_eq!(
            provider.get("type").and_then(toml::Value::as_str),
            Some("anthropic")
        );
        assert_eq!(
            provider.get("api_key").and_then(toml::Value::as_str),
            Some("sk-ant")
        );
        let model = t
            .get("models")
            .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
            .and_then(toml::Value::as_table)
            .expect("managed model present");
        assert_eq!(
            model.get("provider").and_then(toml::Value::as_str),
            Some(KIMI_MANAGED_PROVIDER)
        );
        assert_eq!(
            model.get("model").and_then(toml::Value::as_str),
            Some("claude-opus-4-7")
        );
        assert_eq!(
            model.get("max_context_size").and_then(toml::Value::as_integer),
            Some(200_000)
        );
    }

    #[test]
    fn kimi_managed_block_always_writes_positive_max_context_size() {
        // Regression: kimi's schema requires `max_context_size` to be a positive
        // integer and silently discards the whole `[models.*]` block when it is
        // missing — leaving `default_model` dangling so every prompt ends with no
        // reply. A blank field MUST therefore still serialize a positive default.
        for ctx in [None, Some(0), Some(-5)] {
            let spec = KimiManagedSpec {
                interface_type: "kimi".to_string(),
                base_url: Some("https://api.moonshot.cn/v1".to_string()),
                api_key: Some("sk-test".to_string()),
                env: BTreeMap::new(),
                model: "kimi-k2.7-code".to_string(),
                max_context_size: ctx,
                capabilities: Vec::new(),
                support_efforts: Vec::new(),
                default_effort: None,
            };
            let mut doc = toml::Value::Table(toml::map::Map::new());
            apply_kimi_managed_block(&mut doc, Some(&spec)).expect("write managed block");
            let serialized = toml::to_string_pretty(&doc).expect("serialize");
            let reparsed: toml::Value = serialized.parse().expect("valid toml");
            let written = reparsed
                .get("models")
                .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
                .and_then(|m| m.get("max_context_size"))
                .and_then(toml::Value::as_integer)
                .expect("max_context_size present for ctx input");
            assert!(
                written > 0,
                "expected a positive max_context_size for input {ctx:?}, got {written}"
            );
            assert_eq!(written, KIMI_DEFAULT_MAX_CONTEXT_SIZE);
        }
    }

    #[test]
    fn kimi_managed_block_clear_preserves_user_sections() {
        let mut doc: toml::Value = r#"
default_model = "mine"
[providers.heph-work]
type = "openai"
api_key = "sk"
[providers.mine]
type = "openai"
api_key = "sk-user"
[models.heph-work-managed]
provider = "heph-work"
model = "x"
[models.mine]
provider = "mine"
model = "gpt"
"#
        .parse()
        .expect("valid toml");
        apply_kimi_managed_block(&mut doc, None).expect("clear managed block");
        let t = doc.as_table().unwrap();
        // A user-owned default_model (not our alias) survives untouched.
        assert_eq!(
            t.get("default_model").and_then(toml::Value::as_str),
            Some("mine")
        );
        let providers = t.get("providers").and_then(toml::Value::as_table).unwrap();
        assert!(!providers.contains_key(KIMI_MANAGED_PROVIDER));
        assert!(providers.contains_key("mine"));
        let models = t.get("models").and_then(toml::Value::as_table).unwrap();
        assert!(!models.contains_key(KIMI_MANAGED_MODEL_ALIAS));
        assert!(models.contains_key("mine"));
    }

    #[test]
    fn kimi_managed_block_clear_resets_our_default_and_empties() {
        let mut doc: toml::Value = r#"
default_model = "heph-work-managed"
[providers.heph-work]
type = "kimi"
[models.heph-work-managed]
provider = "heph-work"
model = "kimi-for-coding"
"#
        .parse()
        .expect("valid toml");
        apply_kimi_managed_block(&mut doc, None).expect("clear");
        let t = doc.as_table().unwrap();
        assert!(t.get("default_model").is_none());
        // Emptied tables are dropped entirely.
        assert!(t.get("providers").is_none());
        assert!(t.get("models").is_none());
    }

    #[test]
    fn kimi_build_spec_env_auth_writes_provider_key_var() {
        let update = KimiCodeConfigUpdate {
            mode: "apikey".to_string(),
            interface_type: Some("openai".to_string()),
            auth_type: Some("env".to_string()),
            base_url: Some("https://api.deepseek.com/v1".to_string()),
            api_key: Some("sk-deep".to_string()),
            model: Some("deepseek-chat".to_string()),
            max_context_size: None,
            vertex_project: None,
            vertex_location: None,
            raw_config_toml: None,
            reasoning_enabled: None,
            always_thinking: None,
            support_efforts: None,
            default_effort: None,
        };
        let spec = build_kimi_managed_spec(&update).expect("valid spec");
        // env auth → key lands in the provider env sub-table, NOT the inline field.
        assert!(spec.api_key.is_none());
        assert_eq!(spec.env.get("OPENAI_API_KEY"), Some(&"sk-deep".to_string()));
    }

    #[test]
    fn kimi_build_spec_vertex_uses_adc_not_api_key() {
        let update = KimiCodeConfigUpdate {
            mode: "apikey".to_string(),
            interface_type: Some("vertexai".to_string()),
            auth_type: None,
            base_url: None,
            api_key: Some("ignored".to_string()),
            model: Some("gemini-2.5-pro".to_string()),
            max_context_size: None,
            vertex_project: Some("my-proj".to_string()),
            vertex_location: Some("us-central1".to_string()),
            raw_config_toml: None,
            reasoning_enabled: None,
            always_thinking: None,
            support_efforts: None,
            default_effort: None,
        };
        let spec = build_kimi_managed_spec(&update).expect("valid vertex spec");
        assert!(spec.api_key.is_none());
        assert_eq!(
            spec.env.get("GOOGLE_CLOUD_PROJECT"),
            Some(&"my-proj".to_string())
        );
        assert_eq!(
            spec.env.get("GOOGLE_CLOUD_LOCATION"),
            Some(&"us-central1".to_string())
        );
    }

    #[test]
    fn kimi_build_spec_rejects_unknown_type_and_missing_model() {
        let base = KimiCodeConfigUpdate {
            mode: "apikey".to_string(),
            interface_type: Some("nope".to_string()),
            auth_type: None,
            base_url: None,
            api_key: None,
            model: Some("m".to_string()),
            max_context_size: None,
            vertex_project: None,
            vertex_location: None,
            raw_config_toml: None,
            reasoning_enabled: None,
            always_thinking: None,
            support_efforts: None,
            default_effort: None,
        };
        assert!(build_kimi_managed_spec(&base).is_err());
        let no_model = KimiCodeConfigUpdate {
            interface_type: Some("kimi".to_string()),
            model: None,
            ..base.clone()
        };
        assert!(build_kimi_managed_spec(&no_model).is_err());
    }

    /// A minimal valid api-key update; reasoning fields are filled per test.
    fn kimi_reasoning_update(
        reasoning_enabled: Option<bool>,
        always_thinking: Option<bool>,
        support_efforts: Option<Vec<String>>,
        default_effort: Option<&str>,
    ) -> KimiCodeConfigUpdate {
        KimiCodeConfigUpdate {
            mode: "apikey".to_string(),
            interface_type: Some("kimi".to_string()),
            auth_type: None,
            base_url: None,
            api_key: Some("sk-x".to_string()),
            model: Some("kimi-k2".to_string()),
            max_context_size: None,
            vertex_project: None,
            vertex_location: None,
            raw_config_toml: None,
            reasoning_enabled,
            always_thinking,
            support_efforts,
            default_effort: default_effort.map(str::to_string),
        }
    }

    #[test]
    fn kimi_reasoning_off_writes_no_capability_keys() {
        // With reasoning off the model block must stay byte-identical to the
        // pre-feature shape: an ABSENT `capabilities` is what keeps kimi's
        // permissive "allow every modality" default in force.
        let spec = build_kimi_managed_spec(&kimi_reasoning_update(None, None, None, None))
            .expect("valid spec");
        assert!(spec.capabilities.is_empty());
        assert!(spec.support_efforts.is_empty());
        assert!(spec.default_effort.is_none());

        let mut doc = toml::Value::Table(toml::map::Map::new());
        apply_kimi_managed_block(&mut doc, Some(&spec)).expect("applied");
        let model = doc
            .get("models")
            .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
            .and_then(toml::Value::as_table)
            .expect("model block");
        assert!(model.get("capabilities").is_none());
        assert!(model.get("support_efforts").is_none());
        assert!(model.get("default_effort").is_none());
    }

    #[test]
    fn kimi_reasoning_on_declares_thinking_plus_the_permissive_modalities() {
        // `thinking` alone would REVOKE image/video input, because kimi only
        // treats an absent capabilities array as "allow all".
        let spec = build_kimi_managed_spec(&kimi_reasoning_update(
            Some(true),
            None,
            Some(vec!["low".into(), "high".into()]),
            Some("high"),
        ))
        .expect("valid spec");
        assert_eq!(
            spec.capabilities,
            vec!["thinking", "image_in", "video_in", "tool_use"]
        );
        assert_eq!(spec.support_efforts, vec!["low", "high"]);
        assert_eq!(spec.default_effort.as_deref(), Some("high"));

        let mut doc = toml::Value::Table(toml::map::Map::new());
        apply_kimi_managed_block(&mut doc, Some(&spec)).expect("applied");
        let model = doc
            .get("models")
            .and_then(|m| m.get(KIMI_MANAGED_MODEL_ALIAS))
            .and_then(toml::Value::as_table)
            .expect("model block");
        let caps: Vec<&str> = model["capabilities"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert!(caps.contains(&"thinking") && caps.contains(&"image_in"));
        assert_eq!(
            model["default_effort"].as_str(),
            Some("high"),
            "default_effort must reach config.toml"
        );
    }

    #[test]
    fn kimi_reasoning_off_clears_keys_a_previous_save_wrote() {
        // Turning reasoning back off must REMOVE the keys, not just stop
        // refreshing them: a lingering `capabilities` array would keep kimi in
        // whitelist mode (and keep advertising a Thinking picker) forever.
        let mut doc = toml::Value::Table(toml::map::Map::new());
        let on = build_kimi_managed_spec(&kimi_reasoning_update(
            Some(true),
            Some(true),
            Some(vec!["low".into(), "high".into()]),
            Some("high"),
        ))
        .expect("valid spec");
        apply_kimi_managed_block(&mut doc, Some(&on)).expect("write reasoning on");
        assert!(doc["models"][KIMI_MANAGED_MODEL_ALIAS]
            .get("capabilities")
            .is_some());

        let off = build_kimi_managed_spec(&kimi_reasoning_update(Some(false), None, None, None))
            .expect("valid spec");
        apply_kimi_managed_block(&mut doc, Some(&off)).expect("write reasoning off");
        let model = doc["models"][KIMI_MANAGED_MODEL_ALIAS]
            .as_table()
            .expect("model block");
        assert!(model.get("capabilities").is_none(), "capabilities must go");
        assert!(model.get("support_efforts").is_none());
        assert!(model.get("default_effort").is_none());
        // The keys that are NOT part of reasoning must survive the rewrite.
        assert_eq!(model["model"].as_str(), Some("kimi-k2"));
        assert!(model.get("max_context_size").is_some());
    }

    #[test]
    fn kimi_reasoning_always_thinking_swaps_the_capability() {
        let spec = build_kimi_managed_spec(&kimi_reasoning_update(
            Some(true),
            Some(true),
            Some(vec!["high".into()]),
            None,
        ))
        .expect("valid spec");
        assert!(spec.capabilities.contains(&"always_thinking".to_string()));
        assert!(!spec.capabilities.contains(&"thinking".to_string()));
    }

    #[test]
    fn kimi_reasoning_normalizes_efforts_and_drops_an_unlisted_default() {
        let spec = build_kimi_managed_spec(&kimi_reasoning_update(
            Some(true),
            None,
            Some(vec![
                "  low  ".into(),
                "".into(),
                "low".into(),
                "high".into(),
            ]),
            // kimi clamps an unlisted default to the middle entry anyway, so
            // writing it would only misreport what the composer will show.
            Some("max"),
        ))
        .expect("valid spec");
        assert_eq!(spec.support_efforts, vec!["low", "high"]);
        assert!(spec.default_effort.is_none());
    }

    #[test]
    fn kimi_reasoning_rejects_a_newline_in_an_effort() {
        let err = build_kimi_managed_spec(&kimi_reasoning_update(
            Some(true),
            None,
            Some(vec!["hi\ngh".into()]),
            None,
        ));
        assert!(err.is_err());
    }

    #[test]
    fn kimi_project_managed_config_round_trips_reasoning_metadata() {
        let value: toml::Value = r#"
default_model = "heph-work-managed"
[providers.heph-work]
type = "openai_responses"
[models.heph-work-managed]
provider = "heph-work"
model = "gpt-5.6-sol"
max_context_size = 1000000
capabilities = ["thinking", "image_in", "video_in", "tool_use"]
support_efforts = ["low", "medium", "high"]
default_effort = "high"
"#
        .parse()
        .expect("valid toml");
        let proj = project_kimi_managed_config(&value);
        let caps: Vec<&str> = proj["capabilities"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(caps.contains(&"thinking"));
        let efforts: Vec<&str> = proj["supportEfforts"]
            .as_array()
            .expect("array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(efforts, vec!["low", "medium", "high"]);
        assert_eq!(proj.get("defaultEffort").and_then(|v| v.as_str()), Some("high"));
    }

    #[test]
    fn kimi_project_managed_config_omits_reasoning_keys_when_absent() {
        // The shape the panel wrote before this feature — the projection must
        // not invent empty arrays, or the panel would read reasoning as "on".
        let value: toml::Value = r#"
[providers.heph-work]
type = "kimi"
[models.heph-work-managed]
provider = "heph-work"
model = "kimi-k2"
max_context_size = 262144
"#
        .parse()
        .expect("valid toml");
        let proj = project_kimi_managed_config(&value);
        assert!(proj.get("capabilities").is_none());
        assert!(proj.get("supportEfforts").is_none());
        assert!(proj.get("defaultEffort").is_none());
    }

    #[test]
    fn kimi_project_managed_config_uses_non_colliding_keys() {
        // The projection MUST avoid AgentRuntimeConfig keys (apiKey / apiBaseUrl /
        // model / env); otherwise `build_runtime_env_from_setting` would mirror the
        // config.toml values back into the KIMI_MODEL_* runtime env, defeating the
        // single-source-of-truth between env override and config.toml.
        let value: toml::Value = r#"
default_model = "heph-work-managed"
[providers.heph-work]
type = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "sk-ant"
[models.heph-work-managed]
provider = "heph-work"
model = "claude-opus-4-7"
max_context_size = 200000
"#
        .parse()
        .expect("valid toml");
        let proj = project_kimi_managed_config(&value);
        assert_eq!(
            proj.get("interfaceType").and_then(|v| v.as_str()),
            Some("anthropic")
        );
        assert_eq!(
            proj.get("baseUrl").and_then(|v| v.as_str()),
            Some("https://api.anthropic.com")
        );
        assert_eq!(proj.get("key").and_then(|v| v.as_str()), Some("sk-ant"));
        assert_eq!(proj.get("authType").and_then(|v| v.as_str()), Some("api_key"));
        assert_eq!(
            proj.get("modelId").and_then(|v| v.as_str()),
            Some("claude-opus-4-7")
        );
        assert_eq!(
            proj.get("maxContextSize").and_then(|v| v.as_i64()),
            Some(200000)
        );
        assert_eq!(proj.get("hasManagedBlock"), Some(&serde_json::Value::Bool(true)));
        for forbidden in [
            "apiKey",
            "apiBaseUrl",
            "api_key",
            "api_base_url",
            "model",
            "env",
        ] {
            assert!(
                !proj.contains_key(forbidden),
                "projection must not contain colliding key {forbidden}"
            );
        }
    }

    #[test]
    fn kimi_project_managed_config_env_subtable_surfaces_as_env_auth() {
        let value: toml::Value = r#"
[providers.heph-work]
type = "openai"
[providers.heph-work.env]
OPENAI_API_KEY = "sk-x"
[models.heph-work-managed]
provider = "heph-work"
model = "gpt"
"#
        .parse()
        .expect("valid toml");
        let proj = project_kimi_managed_config(&value);
        assert_eq!(proj.get("key").and_then(|v| v.as_str()), Some("sk-x"));
        assert_eq!(proj.get("authType").and_then(|v| v.as_str()), Some("env"));
    }

    #[test]
    fn kimi_seed_synthetic_credential_opens_gate() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("credentials").join("kimi-code.json");
        seed_kimi_synthetic_credential_at(&path).expect("seed");
        let token = read_kimi_token_at(&path).expect("token written");
        // A non-empty access_token is exactly what `kimi acp`'s session gate
        // (`harnessIsAuthed`) checks — and it must be flagged as ours.
        assert!(kimi_token_has_access(&token));
        assert!(kimi_token_is_synthetic(&token));
        assert_eq!(
            token.get("access_token").and_then(|v| v.as_str()),
            Some(KIMI_SYNTHETIC_TOKEN_ACCESS)
        );
    }

    #[test]
    fn kimi_seed_preserves_a_real_login_token() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("credentials").join("kimi-code.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A real OAuth login: non-empty access_token, no synthetic marker.
        std::fs::write(
            &path,
            r#"{"access_token":"real-oauth-abc","token_type":"Bearer"}"#,
        )
        .unwrap();
        seed_kimi_synthetic_credential_at(&path).expect("seed");
        let token = read_kimi_token_at(&path).expect("token");
        assert_eq!(
            token.get("access_token").and_then(|v| v.as_str()),
            Some("real-oauth-abc"),
            "a real login must never be clobbered by the synthetic seed"
        );
        assert!(!kimi_token_is_synthetic(&token));
    }

    #[test]
    fn kimi_remove_if_ours_deletes_synthetic_but_keeps_real() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("credentials").join("kimi-code.json");
        // Synthetic → removed.
        seed_kimi_synthetic_credential_at(&path).expect("seed");
        assert!(path.exists());
        remove_kimi_synthetic_credential_if_ours_at(&path).expect("remove");
        assert!(!path.exists());
        // Real login → preserved.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"access_token":"real-oauth-abc"}"#).unwrap();
        remove_kimi_synthetic_credential_if_ours_at(&path).expect("remove");
        assert!(path.exists(), "a real login token must not be removed");
    }

    /// The proxy hint is keyed on npm's URL-parse failure, so every other way an
    /// install can die has to pass through untouched. (The positive branch also
    /// requires a scheme-less proxy in the process env; asserting that would
    /// mean mutating env under a parallel test binary.)
    #[test]
    fn npm_proxy_url_hint_leaves_unrelated_failures_alone() {
        for err in [
            AcpError::Protocol("failed to install npm package globally: EACCES".to_string()),
            AcpError::Protocol("failed to install npm package globally: ETIMEDOUT".to_string()),
            AcpError::SdkNotInstalled("npm is not installed".to_string()),
        ] {
            let before = err.to_string();
            assert_eq!(
                annotate_npm_proxy_url_failure(err).to_string(),
                before,
                "only an ERR_INVALID_URL failure may be annotated"
            );
        }
    }

    #[test]
    fn minimax_code_installer_discovery_finds_only_an_existing_launcher() {
        let home = tempfile::tempdir().unwrap();
        assert!(resolve_system_agent_installer_binary(
            AgentType::MiniMaxCode,
            "mcode",
            home.path()
        )
        .is_none());
        #[cfg(not(windows))]
        let relative = ".minimax-code/bin/mcode";
        #[cfg(windows)]
        let relative = ".minimax-code/mcode.cmd";
        let launcher = home.path().join(relative);
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, "not executed").unwrap();
        assert_eq!(
            resolve_system_agent_installer_binary(AgentType::MiniMaxCode, "mcode", home.path()),
            Some(launcher)
        );
    }

    #[test]
    fn minimax_code_keeps_explicit_env_without_inventing_provider_overrides() {
        let config = serde_json::json!({
            "apiBaseUrl": "https://example.test", "apiKey": "not-used",
            "model": "not-used",
            "env": {"MINIMAX_DATA_DIR": "/profiles/selected", "EXPLICIT": "value"}
        });
        let env =
            build_runtime_env_from_setting(AgentType::MiniMaxCode, None, Some(&config.to_string()));
        assert_eq!(env.len(), 2);
        assert_eq!(
            env.get("MINIMAX_DATA_DIR").map(String::as_str),
            Some("/profiles/selected")
        );
        assert_eq!(env.get("EXPLICIT").map(String::as_str), Some("value"));
        assert!(skill_storage_spec(AgentType::MiniMaxCode).is_none());
    }

    // OpenCode's local config is its own opencode.json: its `model` is
    // OpenCode's default model and must not turn into `OPENAI_MODEL` (nor
    // anything else) in the launch env.
    #[test]
    fn opencode_config_never_reaches_the_launch_env() {
        let config = "{\n  // comment\n  \"model\": \"anthropic/claude-x\",\n  \"env\": {\"X\": \"y\"},\n}";
        let env = build_runtime_env_from_setting(AgentType::OpenCode, None, Some(config));
        assert!(env.is_empty(), "{env:?}");
    }

    // Model providers are not offered for MiniMax Code, but the API accepts one
    // for any agent type; binding it would persist OPENAI_MODEL.
    #[tokio::test]
    async fn minimax_code_refuses_a_model_provider_binding() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let provider = crate::db::service::model_provider_service::create(
            &db.conn,
            "p".to_string(),
            "https://example.test/v1".to_string(),
            "k".to_string(),
            "minimax_code".to_string(),
            Some("unexpected-model".to_string()),
        )
        .await
        .unwrap();
        let err = acp_update_agent_env_core(
            AgentType::MiniMaxCode,
            true,
            BTreeMap::new(),
            Some(provider.id),
            &db,
            &EventEmitter::Noop,
        )
        .await
        .expect_err("the bind is refused");
        assert!(err.to_string().contains("cannot be bound"), "{err}");
        let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::MiniMaxCode)
            .await
            .unwrap()
            .expect("the defaults row exists");
        assert_eq!(setting.model_provider_id, None);
        assert!(
            !setting
                .env_json
                .as_deref()
                .unwrap_or_default()
                .contains("OPENAI_MODEL"),
            "{:?}",
            setting.env_json
        );
    }

    #[test]
    fn instructions_write_creates_the_file_and_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent").join("AGENTS.md");
        write_instructions_file(&path, "# Rules\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "# Rules\n");
        write_instructions_file(&path, "").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn instructions_write_of_empty_text_never_creates_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let agent_dir = dir.path().join("agent");
        write_instructions_file(&agent_dir.join("AGENTS.md"), "").unwrap();
        assert!(!agent_dir.exists());
    }

    #[test]
    fn instructions_write_refuses_a_file_it_cannot_read_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(write_instructions_file(&path, "# Rules").is_err());
        assert_eq!(fs::read(&path).unwrap(), vec![0xff, 0xfe, 0x00]);
    }

    #[cfg(unix)]
    #[test]
    fn instructions_write_goes_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dotfiles-CLAUDE.md");
        fs::write(&target, "old").unwrap();
        let link = dir.path().join("CLAUDE.md");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_instructions_file(&link, "new").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn test_agent_system_instructions_paths() {
        let file_name = |agent: AgentType| {
            agent_system_instructions_path(agent)
                .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        };
        assert_eq!(file_name(AgentType::ClaudeCode).as_deref(), Some("CLAUDE.md"));
        for agent in [
            AgentType::Antigravity,
            AgentType::OpenCode,
            AgentType::KimiCode,
            AgentType::Grok,
            AgentType::DeepSeek,
            AgentType::ZCode,
        ] {
            assert_eq!(file_name(agent).as_deref(), Some("AGENTS.md"), "{agent:?}");
        }
        let antigravity = agent_system_instructions_path(AgentType::Antigravity).unwrap();
        assert!(antigravity.ends_with(".gemini/AGENTS.md"));
        assert!(agent_system_instructions_path(AgentType::Codex).is_some());
        for agent in [
            AgentType::Cursor,
            AgentType::MiniMaxCode,
            AgentType::Custom("my-bot"),
        ] {
            assert_eq!(agent_system_instructions_path(agent), None, "{agent:?}");
        }
    }

    #[test]
    fn codex_style_instructions_use_a_non_blank_override() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(codex_style_instructions_file(dir.path()), dir.path().join("AGENTS.md"));
        fs::write(dir.path().join("AGENTS.override.md"), " \n").unwrap();
        assert_eq!(codex_style_instructions_file(dir.path()), dir.path().join("AGENTS.md"));
        fs::write(dir.path().join("AGENTS.override.md"), "# Override").unwrap();
        assert_eq!(
            codex_style_instructions_file(dir.path()),
            dir.path().join("AGENTS.override.md")
        );
    }

    #[test]
    fn instructions_save_stays_on_the_shown_file_when_the_resolution_flips() {
        let dir = tempfile::tempdir().unwrap();
        let override_file = dir.path().join("AGENTS.override.md");
        let agents_file = dir.path().join("AGENTS.md");
        fs::write(&override_file, "# Override").unwrap();
        fs::write(&agents_file, "# Fallback").unwrap();
        let candidates = || vec![override_file.clone(), agents_file.clone()];
        let shown = override_file.display().to_string();

        // Blanking the shown override flips Codex's resolution to AGENTS.md…
        write_instructions_file(&override_file, "").unwrap();
        let resolved = codex_style_instructions_file(dir.path());
        assert_eq!(resolved, agents_file);
        // …but the next save still lands on the file the editor showed.
        let target = instructions_write_target(resolved, candidates(), Some(&shown)).unwrap();
        assert_eq!(target, override_file);
        write_instructions_file(&target, "# New").unwrap();
        assert_eq!(fs::read_to_string(&agents_file).unwrap(), "# Fallback");
        assert_eq!(fs::read_to_string(&override_file).unwrap(), "# New");
    }

    #[test]
    fn instructions_save_refuses_a_path_that_is_not_the_agents_file() {
        let dir = tempfile::tempdir().unwrap();
        let agents_file = dir.path().join("AGENTS.md");
        let elsewhere = dir.path().join("elsewhere.md").display().to_string();
        assert!(instructions_write_target(
            agents_file.clone(),
            vec![agents_file.clone()],
            Some(&elsewhere)
        )
        .is_err());
        assert_eq!(
            instructions_write_target(agents_file.clone(), vec![agents_file.clone()], None)
                .unwrap(),
            agents_file
        );
    }

}
