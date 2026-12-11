//! Reads the same ~/.windows-mcp/config.toml as the Python server, plus an optional [rust] table.
//! On macOS the folder is ~/.mac-mcp.

use std::path::PathBuf;

pub struct Config {
    pub host: String,
    pub port: u16,
    pub auth_key: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    /// e.g. https://machine.tailnet.ts.net  (no trailing slash)
    pub public_url: Option<String>,
    /// Allowed https redirect_uri host suffixes (loopback is always allowed).
    pub redirect_host_suffixes: Vec<String>,
    pub max_image_width: u32,
    pub jpeg_quality: u8,
    /// false: never return image blocks (the Gemini app drops them); Screenshot returns the UI tree text instead.
    pub images: bool,
    /// true: Click/Type/Scroll on an element use UI Automation patterns first (no mouse/keyboard/focus change).
    pub background: bool,
    pub dir: PathBuf,
    /// [security] api_keys: static bearer keys accepted on /mcp in addition to OAuth tokens
    /// (the hub uses one per computer; other agents can use them too).
    pub api_keys: Vec<String>,
    /// The parsed file, for optional sections ([hub], [node]).
    pub raw: toml::Value,
}

#[cfg(windows)]
pub fn config_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".windows-mcp")
}

#[cfg(not(windows))]
pub fn config_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".mac-mcp")
}

impl Config {
    pub fn load() -> Result<Config, String> {
        let mut path = config_dir().join("config.toml");
        let mut host = "127.0.0.1".to_string();
        let mut port: Option<u16> = None;
        let mut public_url = None;
        let args: Vec<String> = std::env::args().collect();
        let mut i = 1;
        while i < args.len() {
            let a = &args[i];
            let next = || args.get(i + 1).cloned().ok_or(format!("missing value for {a}"));
            match a.as_str() {
                "--config" => { path = PathBuf::from(next()?); i += 1; }
                "--host" => { host = next()?; i += 1; }
                "--port" => { port = Some(next()?.parse().map_err(|e| format!("--port: {e}"))?); i += 1; }
                "--public-url" => { public_url = Some(next()?); i += 1; }
                "serve" | "--transport" | "streamable-http" => {}
                other => return Err(format!("unknown argument {other}")),
            }
            i += 1;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = text.trim_start_matches('\u{feff}');
        let v: toml::Value = toml::from_str(text).map_err(|e| format!("{}: {e}", path.display()))?;
        let s = |t: &str, k: &str| v.get(t).and_then(|x| x.get(k)).and_then(|x| x.as_str()).map(|x| x.to_string()).filter(|x| !x.is_empty());
        let rust = v.get("rust");
        if public_url.is_none() {
            public_url = s("rust", "public_url");
        }
        let suffixes = rust
            .and_then(|r| r.get("redirect_host_suffixes"))
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase())).collect())
            .unwrap_or_else(|| {
                ["google.com", "googleusercontent.com", "gemini.google", "withgoogle.com", "googleapis.com", "gstatic.com"]
                    .iter().map(|s| s.to_string()).collect()
            });
        let port = port.unwrap_or_else(|| {
            v.get("server").and_then(|x| x.get("port")).and_then(|x| x.as_integer()).unwrap_or(8000) as u16
        });
        let cfg_host = s("server", "host");
        if let Some(h) = cfg_host { if !args.iter().any(|a| a == "--host") { host = h; } }
        let num = |k: &str, d: i64| rust.and_then(|r| r.get(k)).and_then(|x| x.as_integer()).unwrap_or(d);
        Ok(Config {
            host,
            port,
            auth_key: s("server", "auth_key"),
            client_id: s("security", "oauth_client_id"),
            client_secret: s("security", "oauth_client_secret"),
            public_url: public_url.map(|u| u.trim_end_matches('/').to_string()),
            redirect_host_suffixes: suffixes,
            max_image_width: num("max_image_width", 1280) as u32,
            jpeg_quality: num("jpeg_quality", 75) as u8,
            background: rust.and_then(|r| r.get("background")).and_then(|x| x.as_bool()).unwrap_or(false),
            images: rust.and_then(|r| r.get("images")).and_then(|x| x.as_bool()).unwrap_or(true),
            api_keys: crate::hub::str_list(v.get("security").and_then(|x| x.get("api_keys")))
                .into_iter()
                .filter(|k| k.len() >= 16)
                .collect(),
            dir: path.parent().map(|p| p.to_path_buf()).unwrap_or_else(config_dir),
            raw: v,
        })
    }
}
