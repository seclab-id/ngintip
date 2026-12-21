//! App-wide settings (shared by every project), stored as JSON in the app data dir.

use std::{fs, path::Path};

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub auth: ProxyAuth,
    /// Upstream proxy URL (`http://[user:pass@]host:port`); empty = connect directly.
    pub upstream: String,
    /// Invisible proxying for non-proxy-aware clients (routes by SNI/Host).
    pub invisible: bool,
    /// Auto-add / recompute Content-Length on Repeater & Intruder sends. Turn off
    /// to send the Content-Length exactly as written (e.g. request smuggling).
    pub auto_content_length: bool,
    /// MCP server (lets an LLM drive Ngintip): the last on/off state, its port
    /// (0 = 8082) and the docs path served for the LLM. On/off is informational only:
    /// whether the server runs is a per-project switch (project setting `mcp`), never
    /// carried over to another or a new project.
    pub mcp: bool,
    pub mcp_port: u16,
    pub mcp_docs_path: String,
    /// Path to a Chromium/Chrome binary used by the "Open browser" button (empty =
    /// not configured). Set manually, auto-detected, or filled by a download.
    pub browser_path: String,
    /// Extra command-line flags to pass when launching the browser (space-split).
    pub browser_flags: String,
    /// LEGACY: the extension interpreter, custom venv, script list and master on/off
    /// used to be global. They now live per-project (in the project's settings). These
    /// fields are only read once at startup to migrate an old global config into the open
    /// project, then cleared. Kept for that migration.
    #[serde(default)]
    pub python_path: String,
    #[serde(default)]
    pub venv_path: String,
    #[serde(default)]
    pub extensions: Vec<crate::extensions::ExtensionSpec>,
    #[serde(default)]
    pub extensions_enabled: bool,
    /// Fixed tokio worker-thread count for the proxy runtime. 0 = auto (one per CPU core).
    /// Read at startup (see lib.rs), so a change takes effect on the next app launch.
    #[serde(default)]
    pub threads: u16,
    /// Proxy listeners (bind addresses). Several can run at once; each is started and
    /// stopped independently. A missing key (old config) falls back to one default
    /// listener via the container-level `default`; an explicit empty list means none.
    pub listeners: Vec<Listener>,
    /// Force a hostname to connect to a given IP for direct outbound connections, like
    /// an app-scoped hosts file. The TLS SNI and forged cert keep the real hostname.
    pub host_overrides: Vec<HostOverride>,
}

/// One proxy listener bind address. `id` is stable so the UI can start, stop, edit or
/// remove a specific one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Listener {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub enabled: bool,
}

impl Default for Listener {
    fn default() -> Self {
        Self { id: String::new(), host: "127.0.0.1".to_string(), port: 8080, enabled: true }
    }
}

/// Force `host` to resolve to `ip` on direct connections (like a hosts-file entry).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HostOverride {
    pub host: String,
    pub ip: String,
    pub enabled: bool,
}

impl Default for HostOverride {
    fn default() -> Self {
        Self { host: String::new(), ip: String::new(), enabled: true }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auth: ProxyAuth::default(),
            upstream: String::new(),
            invisible: false,
            auto_content_length: true,
            mcp: false,
            mcp_port: 0,
            mcp_docs_path: "/docs".to_string(),
            browser_path: String::new(),
            browser_flags: String::new(),
            python_path: String::new(),
            venv_path: String::new(),
            extensions: Vec::new(),
            extensions_enabled: false,
            threads: 0,
            listeners: vec![Listener { id: "default".to_string(), host: "127.0.0.1".to_string(), port: 8080, enabled: true }],
            host_overrides: Vec::new(),
        }
    }
}

/// Basic credentials clients must send in `Proxy-Authorization`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyAuth {
    pub enabled: bool,
    pub username: String,
    pub password: String,
}

impl ProxyAuth {
    /// `user:pass` to compare against, or None when auth is off.
    pub fn credentials(&self) -> Option<String> {
        self.enabled.then(|| format!("{}:{}", self.username, self.password))
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.username.is_empty() || self.password.is_empty() {
            return Err("Username and password are required".into());
        }
        if self.username.contains(':') {
            return Err("Username cannot contain ':'".into());
        }
        Ok(())
    }
}

/// Missing file means defaults, which is the ordinary first run.
///
/// A file that is PRESENT but will not parse is a different thing, and returning defaults
/// for it silently was a quiet way to lose settings: the proxy password, the upstream
/// proxy and the host overrides all come from here, and the very next `save` writes the
/// defaults back over the file, so a torn write or a half-synced copy turned into
/// permanent loss with nothing said. The damaged file is moved aside first, under a name
/// that says what it is, and the path is printed. Starting with defaults is still what
/// happens, because the alternative is an app that will not open at all, but the original
/// is still there to look at and the user is told.
/// Note on where the message goes: the only caller is the window's startup, so `eprintln!`
/// reaches a terminal launch and nothing else. That is the same channel the upstream-proxy
/// complaint beside it uses, and a config that will not parse is a startup-time problem
/// with no window yet to put it in. The file kept next to the original is what survives
/// for somebody to find either way.
pub fn load(path: &Path) -> Config {
    let Ok(text) = fs::read_to_string(path) else {
        return Config::default();
    };
    match serde_json::from_str(&text) {
        Ok(c) => c,
        Err(e) => {
            // Appended, not substituted, so `config.json` becomes
            // `config.json.unreadable-<stamp>` and still reads as the file it came from.
            //
            // Nanoseconds, not seconds. `fs::rename` replaces an existing target without
            // a word on Unix, so two of these in the same second would lose the first
            // copy, which is the one thing this branch exists to keep; on Windows it
            // fails outright instead and the damaged file stays where the next save
            // overwrites it. Neither is worth a collision.
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let mut aside = path.as_os_str().to_os_string();
            aside.push(format!(".unreadable-{stamp}"));
            let aside = std::path::PathBuf::from(aside);
            let moved = fs::rename(path, &aside).is_ok();
            eprintln!(
                "[config] {} could not be read ({e}); starting with defaults. {}",
                path.display(),
                if moved {
                    format!("The file it had is kept at {}.", aside.display())
                } else {
                    "It could not be moved aside, so saving settings will replace it.".to_string()
                },
            );
            Config::default()
        }
    }
}

/// Holds the proxy password, and an upstream URL that can carry credentials of its own,
/// so the file is private to the user from the moment it exists. It used to be written
/// with `fs::write` and chmod-ed afterwards, which is the same two-step the root CA key
/// was fixed out of: see [`crate::private_file`] for what sits in the gap between the two
/// calls.
pub fn save(path: &Path, config: &Config) -> Result<()> {
    crate::private_file::write(path, &serde_json::to_vec_pretty(config)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("{}-config-{tag}-{}", crate::brand::ID, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// The proxy password goes in this file, and the upstream URL can carry credentials
    /// of its own. It was written with `fs::write` and chmod-ed afterwards, so between
    /// those two calls the password sat at whatever the umask gave it, usually 0644. The
    /// root CA key had the same shape and was fixed; nobody noticed this one was the same
    /// file pattern until it was looked for.
    ///
    /// What this proves is the final state: the file ends up private, and a build that
    /// dropped the mode handling entirely would fail here. It does NOT prove the window
    /// is closed, because after the fact the two ways of writing it look identical. That
    /// part is pinned in `private_file`: the mode-while-empty test, which the two-step
    /// pattern cannot satisfy, and the source rule that keeps chmod in that one module.
    #[cfg(unix)]
    #[test]
    fn the_file_holding_the_proxy_password_is_never_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("mode");
        let path = d.join("config.json");

        let mut c = Config::default();
        c.auth.enabled = true;
        c.auth.username = "operator".into();
        c.auth.password = "a password worth not leaking".into();
        c.upstream = "http://user:pass@upstream.example:8080".into();
        save(&path, &c).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        // And over a file an older build already left wide open, which is the case a
        // create-time mode alone does not cover.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        save(&path, &c).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "an existing config left readable by everyone stayed that way",
        );
        assert_eq!(load(&path).auth.password, c.auth.password, "the round trip lost the password");
        let _ = fs::remove_dir_all(&d);
    }

    /// A file that is there but will not parse is not the same as no file. Returning
    /// defaults for it silently meant the next save wrote them back over it, so a torn
    /// write turned into permanent loss of the proxy auth, the upstream proxy and the
    /// host overrides with nothing said about it.
    #[test]
    fn a_damaged_config_is_kept_rather_than_quietly_replaced_by_defaults() {
        let d = dir("torn");
        let path = d.join("config.json");
        fs::write(&path, br#"{"upstream": "http://real.example:3128", "auth": {"enab"#).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.upstream, "", "a half-written file parsed, so this test proves nothing");

        let kept: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("unreadable"))
            .collect();
        assert_eq!(kept.len(), 1, "the damaged file was not kept: {:?}", kept);
        assert!(
            fs::read_to_string(d.join(&kept[0])).unwrap().contains("real.example"),
            "what was kept is not the file that was there",
        );
        // Out of the way, so the save that follows is not blocked by it.
        assert!(!path.exists(), "the damaged file is still where a save would overwrite it");

        // A missing file is the ordinary first run and must not leave anything behind.
        let fresh = dir("fresh");
        assert_eq!(load(&fresh.join("config.json")), Config::default());
        assert_eq!(fs::read_dir(&fresh).unwrap().count(), 0, "loading a missing config wrote something");

        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&fresh);
    }
}
