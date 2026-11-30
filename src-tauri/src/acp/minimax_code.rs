//! MiniMax Code's client-owned MCP overlay. Native login, provider config,
//! skills and session state remain owned by `mcode` and are never rewritten.

use std::path::PathBuf;

/// Heph Work's MCP assignments, forwarded through ACP session/new/load. Keeping
/// them outside the CLI data directory also supports per-agent data-dir env
/// overrides without writing into the wrong native profile.
pub(crate) fn mcp_json_path() -> PathBuf {
    crate::paths::heph_work_acp_transcripts_root()
        .with_file_name("mcp")
        .join("minimax_code.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every read happens under temp_env's lock, HEPH_WORK_HOME pinned: the path
    // follows HEPH_WORK_HOME / HEPH_WORK_DATA_DIR, which other tests set in parallel.
    #[test]
    fn minimax_mcp_overlay_is_independent_of_native_profile_overrides() {
        let home = tempfile::tempdir().unwrap();
        temp_env::with_vars(
            [
                ("HEPH_WORK_HOME", Some(home.path().as_os_str())),
                ("HEPH_WORK_DATA_DIR", None),
            ],
            || {
                let expected = home.path().join("mcp").join("minimax_code.json");
                assert_eq!(mcp_json_path(), expected);
                temp_env::with_vars(
                    [
                        ("MINIMAX_DATA_DIR", Some("/native/primary")),
                        ("MAVIS_DATA_DIR", Some("/native/legacy")),
                    ],
                    || assert_eq!(mcp_json_path(), expected),
                );
            },
        );
    }
}
