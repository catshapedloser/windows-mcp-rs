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
    /// [W37-P0-LIVE] Opt-in auto human-takeover pause on passive mouse/keyboard input (default false: independent dual-input).
    pub takeover_on_input: bool,
    /// true: show the animated cat-paw activity overlay while acting on windows (Windows only).
    pub overlay: bool,
    pub overlay_theme: String,
    /// User multiplier on top of the screen-relative overlay size (default 0.85).
    pub overlay_scale: f32,
    /// `[W38-03]` Global native pill summon hotkey: `"ctrl+space"` (default), `"alt+space"`, or `"ctrl+shift+space"`.
    pub pill_hotkey: String,
    /// Cursor movement physics mode: "warp" (default, instant benchmark speed), "fast", "glide", or "slow".
    pub cursor_mode: String,
    /// Base glide duration in milliseconds when cursor_mode != "warp" (default 220ms).
    pub cursor_glide_ms: u64,
    /// Hidden MediaProbe tool for testing which MCP media shapes a client passes through.
    pub media_probe: bool,
    /// Optional free-tier Gemini API key for Look (off unless configured; never logged).
    pub gemini_api_key: Option<String>,
    pub gemini_model: String,
    pub look_daily_cap: u32,
    pub control_pause_ttl_secs: u64,
    pub control_stop_ttl_secs: u64,
    /// [voice] gate mode: "vad" (default), "wake_word", or "ptt".
    pub voice_mode: String,
    /// [voice] RMS threshold for local AVAudioEngine VAD gate (default 0.015).
    pub voice_vad_rms_threshold: f32,
    /// [voice] silence hangover duration in ms before pausing SFSpeech buffer feeding (default 1800).
    pub voice_silence_hangover_ms: u64,
    /// [voice] wake word prefixes in wake_word mode (default ["hey gemini", "hey mochi"]).
    pub voice_wake_words: Vec<String>,
    pub dir: PathBuf,
    /// [security] api_keys: static bearer keys accepted on /mcp in addition to OAuth tokens
    /// (the hub uses one per computer; other agents can use them too).
    pub api_keys: Vec<String>,
    /// The parsed file, for optional sections ([hub], [node]).
    pub raw: toml::Value,
}

#[cfg(windows)]
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PILOT_STATE_DIR").map(PathBuf::from).filter(|path| path.is_absolute()) {
        return dir;
    }
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".windows-mcp")
}

#[cfg(not(windows))]
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PILOT_STATE_DIR").map(PathBuf::from).filter(|path| path.is_absolute()) {
        return dir;
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".mac-mcp")
}

impl Config {
    pub fn load() -> Result<Config, String> {
        Self::load_args(std::env::args().collect(),config_dir().join("config.toml"))
    }

    /// A first start by an agent, on a machine with no settings yet.
    pub fn load_or_default() -> Result<Config, String> {
        let dir = config_dir();
        let path = dir.join("config.toml");
        if !path.exists() {
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            return Self::parse(Vec::new(), path, "");
        }
        Self::load_args(Vec::new(), path)
    }

    #[cfg(test)]
    pub fn fixture() -> Result<Config, String> {
        let dir=std::env::temp_dir().join(format!("pilot-test-{}",crate::util::rand_token(10)));
        std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
        let path=dir.join("config.toml");
        std::fs::write(&path,"[server]\nhost='127.0.0.1'\nport=8010\n[rust]\noverlay=false\n").map_err(|e|e.to_string())?;
        Self::load_args(vec!["test".into(),"--local-only".into()],path)
    }

    pub(crate) fn load_args(args:Vec<String>, mut path:PathBuf) -> Result<Config,String> {
        if let Some(at) = args.iter().position(|a| a == "--config") {
            path = PathBuf::from(args.get(at + 1).ok_or("missing value for --config")?);
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(args, path, &text)
    }

    fn parse(args:Vec<String>, path:PathBuf, text:&str) -> Result<Config,String> {
        let mut host = "127.0.0.1".to_string();
        let mut port: Option<u16> = None;
        let mut public_url = None;

        let mut i = 1;
        while i < args.len() {
            let a = &args[i];
            let next = || args.get(i + 1).cloned().ok_or(format!("missing value for {a}"));
            match a.as_str() {
                "--config" => { next()?; i += 1; }
                "--host" => { host = next()?; i += 1; }
                "--port" => { port = Some(next()?.parse().map_err(|e| format!("--port: {e}"))?); i += 1; }
                "--public-url" => { public_url = Some(next()?); i += 1; }
                "serve" | "--local-only" | "--transport" | "streamable-http" => {}
                other => return Err(format!("unknown argument {other}")),
            }
            i += 1;
        }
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
        let voice_tbl = v.get("voice");
        let voice_mode = voice_tbl
            .and_then(|vt| vt.get("mode"))
            .and_then(|x| x.as_str())
            .map(|x| x.trim().to_ascii_lowercase())
            .filter(|x| matches!(x.as_str(), "vad" | "wake_word" | "ptt"))
            .unwrap_or_else(|| "vad".into());
        let voice_vad_rms_threshold = voice_tbl
            .and_then(|vt| vt.get("vad_rms_threshold"))
            .and_then(|x| x.as_float().or_else(|| x.as_integer().map(|i| i as f64)))
            .unwrap_or(0.015)
            .clamp(0.001, 0.5) as f32;
        let voice_silence_hangover_ms = voice_tbl
            .and_then(|vt| vt.get("silence_hangover_ms"))
            .and_then(|x| x.as_integer())
            .unwrap_or(1800)
            .clamp(250, 15_000) as u64;
        let voice_wake_words: Vec<String> = voice_tbl
            .and_then(|vt| vt.get("wake_words"))
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| vec!["hey gemini".into(), "hey mochi".into()]);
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
            takeover_on_input: std::env::var("WMCP_TAKEOVER_ON_INPUT")
                .or_else(|_| std::env::var("MAC_MCP_TAKEOVER_ON_INPUT"))
                .ok()
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
                .or_else(|| rust.and_then(|r| r.get("takeover_on_input").or_else(|| r.get("auto_takeover_pause"))).and_then(|x| x.as_bool()))
                .unwrap_or(false),
            images: rust.and_then(|r| r.get("images")).and_then(|x| x.as_bool()).unwrap_or(true),
            overlay: rust.and_then(|r| r.get("overlay")).and_then(|x| x.as_bool()).unwrap_or(true),
            overlay_theme: s("rust", "overlay_theme").unwrap_or_else(|| "halftone".into()),
            overlay_scale: rust.and_then(|r| r.get("overlay_scale")).and_then(|x| x.as_float().or_else(|| x.as_integer().map(|i| i as f64))).unwrap_or(0.85).clamp(0.35, 1.5) as f32,
            pill_hotkey: rust
                .and_then(|r| r.get("pill_hotkey"))
                .and_then(|x| x.as_str())
                .map(|x| x.trim().to_ascii_lowercase())
                .filter(|x| matches!(x.as_str(), "ctrl+space" | "alt+space" | "ctrl+shift+space"))
                .unwrap_or_else(|| "ctrl+space".to_string()),
            cursor_mode: std::env::var("MAC_MCP_CURSOR_MODE").ok().filter(|v| !v.trim().is_empty()).or_else(|| s("rust", "cursor_mode")).unwrap_or_else(|| {
                // Pilot's owner watches the pointer travel. Other clients get it there at once.
                if std::env::var_os("PILOT_DESKTOP").is_some() { "fast" } else { "warp" }.into()
            }),
            cursor_glide_ms: std::env::var("MAC_MCP_CURSOR_GLIDE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or_else(|| num("cursor_glide_ms", 220).max(20) as u64),
            media_probe: rust.and_then(|r| r.get("media_probe")).and_then(|x| x.as_bool()).unwrap_or(false),
            gemini_api_key: s("rust", "gemini_api_key"),
            gemini_model: s("rust", "gemini_model").unwrap_or_else(|| "gemini-2.5-flash".into()),
            look_daily_cap: num("look_daily_cap", 50).max(1) as u32,
            api_keys: crate::hub::str_list(v.get("security").and_then(|x| x.get("api_keys")))
                .into_iter()
                .filter(|k| k.len() >= 16)
                .collect(),
            control_pause_ttl_secs: num("control_pause_ttl_secs", num("control_ttl_secs", 300)).max(1) as u64,
            control_stop_ttl_secs: num("control_stop_ttl_secs", num("control_ttl_secs", 600)).max(1) as u64,
            voice_mode,
            voice_vad_rms_threshold,
            voice_silence_hangover_ms,
            voice_wake_words,
            dir: path.parent().map(|p| p.to_path_buf()).unwrap_or_else(config_dir),
            raw: v,
        })
    }
}
