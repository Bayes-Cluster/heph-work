//! Centralized resolution of heph-work-owned filesystem paths.
//!
//! Mirrors the conventions already used by `preferences.rs` (`~/.heph-work/`)
//! and `experts.rs` (`~/.heph-work/skills/`). New features that need a
//! user-scoped persistent directory should call into this module instead of
//! re-deriving `dirs::home_dir().join(".heph-work")` themselves.
//!
//! The `heph_work_*_root` data directories resolve `$HEPH_WORK_HOME`, then
//! `$HEPH_WORK_DATA_DIR`, then `~/.heph-work`. Both binaries export `HEPH_WORK_DATA_DIR`
//! before anything reads it — the desktop app from [`desktop_data_dir`] at the
//! top of `run()`, `heph-work-server` in `main` — so the data directory is what
//! they resolve to, and `~/.heph-work` only serves a process started without
//! either variable.

use std::path::{Path, PathBuf};

const HEPH_WORK_DIR_NAME: &str = ".heph-work";
const UPLOADS_DIR_NAME: &str = "uploads";
const LOGS_DIR_NAME: &str = "logs";
const TURN_TIMINGS_DIR_NAME: &str = "turn-timings";
const ACP_TRANSCRIPTS_DIR_NAME: &str = "acp-transcripts";
const BACKGROUNDS_DIR_NAME: &str = "backgrounds";
const TEXT_GENERATION_DIR_NAME: &str = "text-generation";

/// `$HEPH_WORK_HOME` if set (and non-empty), else `~/.heph-work/`.
///
/// Returns the relative `.heph-work` path when no home directory is available;
/// callers must still handle creation failures gracefully.
pub fn heph_work_home_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME))
}

/// Root directory for attachments uploaded from the web client.
///
/// Resolution order:
/// 1. `$HEPH_WORK_HOME/uploads`
/// 2. `$HEPH_WORK_DATA_DIR/uploads` (the data directory, see the module docs)
/// 3. `~/.heph-work/uploads` (neither set)
///
/// Files in this directory are not garbage-collected by Heph Work itself —
/// later conversations may still reference them via `file://` URIs
/// embedded in session history. To bound the long-term footprint on
/// shared / multi-tenant servers, operators can set
/// `HEPH_WORK_UPLOAD_MAX_TOTAL_BYTES` (see `web::handlers::files`): new
/// uploads beyond the cap are rejected at the API boundary while
/// existing files stay readable.
///
/// **Concurrency contract:** the quota check uses a process-local
/// in-flight reservation counter to make `HEPH_WORK_UPLOAD_MAX_TOTAL_BYTES`
/// a hard ceiling within one `heph-work-server` process. Multiple
/// `heph-work-server` processes sharing the same uploads root (e.g.
/// horizontally-scaled containers mounted on the same volume) will
/// each enforce the cap independently and can collectively exceed it.
/// Heph Work is designed for single-process deployments; horizontal
/// scaling would require external coordination (file lock, Redis,
/// reverse-proxy quota) that this codebase does not provide.
pub fn heph_work_uploads_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(UPLOADS_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(UPLOADS_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(UPLOADS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(UPLOADS_DIR_NAME))
}

/// Disposable forge image files, beside uploads under the active data root.
/// Entries expire after seven days and the cache has a bounded disk budget.
pub fn heph_work_forge_images_root() -> PathBuf {
    heph_work_uploads_root().with_file_name("cache").join("forge-images")
}

/// Root directory for the user-selected workspace background image.
///
/// Resolution order:
/// 1. `$HEPH_WORK_HOME/backgrounds` (explicit override)
/// 2. `$HEPH_WORK_DATA_DIR/backgrounds` (the data directory, see the module docs)
/// 3. `~/.heph-work/backgrounds` (neither set)
pub fn heph_work_backgrounds_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(BACKGROUNDS_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(BACKGROUNDS_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(BACKGROUNDS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(BACKGROUNDS_DIR_NAME))
}

/// Root directory for application diagnostic logs (rotating files written by
/// the `tracing` file appender; see `crate::logging`).
///
/// Resolution mirrors [`heph_work_uploads_root`] exactly so logs land on the same
/// filesystem root as uploads:
/// 1. `$HEPH_WORK_HOME/logs` (explicit override)
/// 2. `$HEPH_WORK_DATA_DIR/logs` (the data directory, see the module docs)
/// 3. `~/.heph-work/logs` (neither set)
///
/// Pure env + `dirs::home_dir()`, so it is callable at the very start of a
/// process — before the database (or, in `heph-work-server`, the tokio runtime)
/// exists — which is exactly when the subscriber must be installed. Both
/// binaries export the data directory before that point, so the logs sit
/// beside the database however the process was started.
pub fn heph_work_logs_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(LOGS_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(LOGS_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(LOGS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(LOGS_DIR_NAME))
}

/// Root directory for Heph Work's own per-turn timing observations (see
/// `crate::turn_timings`) — wall-clock turn spans the ACP connection layer
/// records for agents whose native session store carries no per-turn
/// timestamps (Cursor). Written by the live connection, read back by the
/// history parser.
///
/// Resolution mirrors [`heph_work_uploads_root`]:
/// 1. `$HEPH_WORK_HOME/turn-timings`
/// 2. `$HEPH_WORK_DATA_DIR/turn-timings` (the data directory, see the module docs)
/// 3. `~/.heph-work/turn-timings` (neither set)
pub fn heph_work_turn_timings_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(TURN_TIMINGS_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(TURN_TIMINGS_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(TURN_TIMINGS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(TURN_TIMINGS_DIR_NAME))
}

/// Root directory for Heph Work's own ACP transcripts (see
/// `crate::acp_transcript`) — the raw `session/update` stream and outgoing
/// prompts recorded for **custom ACP agents**, which have no heph-work-side
/// transcript parser of their own. Written by the live connection, read back
/// by `crate::parsers::acp_native`.
///
/// Resolution mirrors [`heph_work_turn_timings_root`]:
/// 1. `$HEPH_WORK_HOME/acp-transcripts`
/// 2. `$HEPH_WORK_DATA_DIR/acp-transcripts` (the data directory, see the module docs)
/// 3. `~/.heph-work/acp-transcripts` (neither set)
pub fn heph_work_acp_transcripts_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(ACP_TRANSCRIPTS_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(ACP_TRANSCRIPTS_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(ACP_TRANSCRIPTS_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(ACP_TRANSCRIPTS_DIR_NAME))
}

/// Working directory of the throwaway sessions Heph Work starts to have an agent
/// write a piece of text for it (see `crate::acp::one_shot`). Kept empty: the
/// agent gets everything it needs in the prompt, and running here rather than
/// in the user's repository keeps those sessions out of the repository's own
/// resume lists, its project instructions and its project MCP servers.
///
/// Resolution mirrors [`heph_work_acp_transcripts_root`]:
/// 1. `$HEPH_WORK_HOME/text-generation`
/// 2. `$HEPH_WORK_DATA_DIR/text-generation` (the data directory, see the module docs)
/// 3. `~/.heph-work/text-generation` (neither set)
pub fn heph_work_text_generation_root() -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom).join(TEXT_GENERATION_DIR_NAME);
    }
    if let Some(data) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(data).join(TEXT_GENERATION_DIR_NAME);
    }
    dirs::home_dir()
        .map(|h| h.join(HEPH_WORK_DIR_NAME).join(TEXT_GENERATION_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(HEPH_WORK_DIR_NAME).join(TEXT_GENERATION_DIR_NAME))
}

/// Single source of truth for "where does the database live, and where
/// do `paths::*` resolve their roots against."
///
/// Resolution:
/// 1. If `HEPH_WORK_DATA_DIR` is set and non-empty, return its absolutized
///    form. Honors the operator's choice even on desktop, where a
///    pre-set env var should override Tauri's identifier-derived path.
/// 2. Otherwise return the absolutized form of the caller's fallback.
///
/// Always returns an absolute path (`absolutize` re-bases against the
/// process CWD if needed). Callers should treat the result as
/// authoritative and not re-read `HEPH_WORK_DATA_DIR` themselves; the
/// startup code in `lib.rs` / `bin/heph_work_server.rs` writes the
/// resolved value back to the env so subprocess inheritance works,
/// but the in-process source of truth is this function.
///
/// This exists because Tauri's `app.path().app_data_dir()` does **not**
/// consult `HEPH_WORK_DATA_DIR` — it returns the identifier-derived path
/// unconditionally. Call sites that pass `app_data_dir()` straight
/// into git credential helpers, ACP, terminal sessions, etc. would
/// otherwise generate scripts pointing at an empty DB when the
/// operator pre-set `HEPH_WORK_DATA_DIR` to a custom location.
pub fn resolve_effective_data_dir(fallback: &Path) -> PathBuf {
    if let Some(custom) = std::env::var_os("HEPH_WORK_DATA_DIR").filter(|s| !s.is_empty()) {
        return crate::git_credential::absolutize(Path::new(&custom));
    }
    crate::git_credential::absolutize(fallback)
}

/// Drop the Windows extended-length ("verbatim") prefix from a path, so the
/// plain form is what leaves this process.
///
/// `fs::canonicalize` on Windows resolves through `GetFinalPathNameByHandleW`
/// and **always** returns the verbatim form — `\\?\C:\…`, or `\\?\UNC\server\
/// share\…` for a network share. That is the right thing to keep feeding back
/// into Rust filesystem calls, but it must not escape into a value some other
/// layer parses: the frontend's `buildFileUri` normalizes `\` to `/`, which
/// turns `\\?\C:\…` into `//?/C:/…` and trips its UNC-authority branch,
/// yielding a uri that decodes back to the bogus path `?/C:/…` (issue #392).
/// Callers that hand a canonical path to a client should route it through
/// here first; the canonical value itself stays in use for jail checks.
///
/// Only the two prefixes with a plain equivalent are rewritten. `\\?\Volume{…}`
/// and other device paths have none, so they pass through untouched — as does
/// every path that never had a verbatim prefix, which on Unix is all of them
/// (the prefix is not valid syntax there, and an upload path cannot acquire
/// one: `sanitize_upload_filename` strips backslashes and the bucket name is
/// alphanumeric). Non-UTF-8 paths are returned as-is rather than risk a lossy
/// rewrite.
pub fn simplify_verbatim_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = strip_prefix_ignore_ascii_case(text, r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

/// `str::strip_prefix` with an ASCII-case-insensitive comparison. Windows
/// accepts `\\?\unc\` as readily as `\\?\UNC\`, and the casing a path picked
/// up is not ours to predict.
fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape `fs::canonicalize` hands back on Windows, and the one that
    /// broke image attachments in issue #392.
    #[test]
    fn simplifies_a_verbatim_drive_path() {
        assert_eq!(
            simplify_verbatim_path(Path::new(r"\\?\C:\Users\song\.heph-work\uploads\b\img.png")),
            PathBuf::from(r"C:\Users\song\.heph-work\uploads\b\img.png")
        );
    }

    #[test]
    fn simplifies_a_verbatim_unc_path_in_either_casing() {
        assert_eq!(
            simplify_verbatim_path(Path::new(r"\\?\UNC\srv\share\img.png")),
            PathBuf::from(r"\\srv\share\img.png")
        );
        assert_eq!(
            simplify_verbatim_path(Path::new(r"\\?\unc\srv\share\img.png")),
            PathBuf::from(r"\\srv\share\img.png")
        );
    }

    /// Everything without a rewritable prefix must come back byte-identical —
    /// this is what keeps the Linux/macOS/Docker upload response unchanged.
    #[test]
    fn leaves_every_other_shape_untouched() {
        for path in [
            "/home/u/.heph-work/uploads/b/img.png",
            "/data/uploads/b/img.png",
            r"C:\Users\song\img.png",
            r"\\srv\share\img.png",
            r"\\?\Volume{7b2f1c40-0000-0000-0000-100000000000}\img.png",
            "relative/path.png",
        ] {
            assert_eq!(
                simplify_verbatim_path(Path::new(path)),
                PathBuf::from(path),
                "rewrote a path that has no verbatim prefix: {path}"
            );
        }
    }
}
