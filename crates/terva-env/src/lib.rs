//! terva environment conventions for external processes (connectors and
//! extensions): home resolution, state-dir layout, and private atomic
//! persistence — the `envcompat.Home()` / `privfs` disciplines in Rust.
//!
//! What lives here is deliberately app-agnostic. A connector's own config
//! and session types stay in the connector; this crate only knows where
//! terva keeps things and how secrets must be written (0700 dirs, 0600
//! files, tmp + rename).
//!
//! # Protocol compatibility
//!
//! No wire protocol. Mirrors terva's host-environment conventions
//! (`envcompat.Home()` including the legacy `ZOT_HOME` fallback, the
//! connector state-dir layout, `privfs` permissions); these are contract
//! by convention, not version-negotiated.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Resolve terva's home the way `envcompat.Home()` does: `$TERVA_HOME`, then
/// `$ZOT_HOME` (deprecated, warned), then the OS-default terva dir if it
/// exists, then the legacy zot dir if it exists (unless migration disabled
/// it), then the OS-default terva dir regardless.
pub fn terva_home() -> PathBuf {
    if let Some(home) = env_nonempty("TERVA_HOME") {
        return PathBuf::from(home);
    }
    if let Some(home) = env_nonempty("ZOT_HOME") {
        eprintln!("[terva-env] warning: ZOT_HOME is deprecated; set TERVA_HOME instead");
        return PathBuf::from(home);
    }
    let terva = os_default_dir("terva");
    if let Some(dir) = &terva {
        if dir.is_dir() {
            return dir.clone();
        }
        if !dir.join(".zot-fallback-disabled").exists() {
            if let Some(zot) = os_default_dir("zot") {
                if zot.is_dir() {
                    return zot;
                }
            }
        }
    }
    terva.unwrap_or_else(|| PathBuf::from(".terva"))
}

/// A connector's state dir: `<terva home>/connectors/<name>`. The directory
/// basename must equal the manifest name for discovery, and the host-owned
/// entries inside it (`pairing.json`, `data/`) are never the connector's to
/// touch.
pub fn connector_state_dir(name: &str) -> PathBuf {
    terva_home().join("connectors").join(name)
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn os_default_dir(name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library/Application Support")
                .join(name)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(state) = env_nonempty("XDG_STATE_HOME") {
            return Some(PathBuf::from(state).join(name));
        }
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state").join(name))
    }
}

/// Serialize as pretty JSON with a trailing newline — the on-disk shape for
/// every state file.
pub fn pretty_json<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Write a secret-bearing file: 0700 parent dir, 0600 file, atomic
/// tmp + rename.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("state paths must have a parent directory"))?;
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)
}

/// Install a panic hook that lands the panic (with a backtrace) on stderr —
/// the host-captured log — instead of vanishing. The process still dies
/// non-zero, so the host's restart budget applies. `name` prefixes the line
/// the way the process's other stderr output does (e.g. `"matrix"`).
pub fn install_panic_hook(name: &'static str) {
    std::panic::set_hook(Box::new(move |info| {
        use io::Write;
        let mut err = io::stderr().lock();
        let _ = writeln!(
            err,
            "[{name}] panic (crashing; host restart budget applies): {info}\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_is_atomic_and_0600() {
        let dir = std::env::temp_dir().join(format!("terva-env-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("secret.json");
        write_private(&path, b"{\"token\":\"syt_secret\"}\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"token\":\"syt_secret\"}\n");
        assert!(
            !path.with_extension("json.tmp").exists(),
            "tmp file must be renamed away"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(file & 0o777, 0o600, "secret files must be private");
            let parent = fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(parent & 0o777, 0o700, "state dirs must be private");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pretty_json_ends_with_a_newline() {
        let bytes = pretty_json(&serde_json::json!({"a": 1})).unwrap();
        assert!(bytes.ends_with(b"\n"));
    }
}
