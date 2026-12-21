//! Reversible MCP setup through a vendor CLI or the app's local server list.
//! Existing client entries belong to the user; never silently replace one.
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
const ENTRY: &str = "circuitpaw_pilot";
const INVALID: &str = "Check the agent settings";
const CONFLICT: &str = "That name is already in use";
type R<T> = Result<T, &'static str>;
#[derive(Copy, Clone, PartialEq)]
enum Client {
    Codex,
    Claude,
    ClaudeDesktop,
    LMStudio,
    Antigravity,
    Gemini,
    Cursor,
    /// VS Code's Copilot and the Copilot CLI read the same file.
    Copilot,
    /// Devin Desktop, which was Windsurf.
    Devin,
}
impl Client {
    fn uses_json(self) -> bool {
        !matches!(self, Self::Codex | Self::Claude)
    }
    fn present(self, home: &Path, name: &str) -> bool {
        let exists = |p: &Path| p.is_file() && !p.is_symlink();
        let installed_app = |n: &str| {
            home.join("Applications").join(n).is_dir() || Path::new("/Applications").join(n).is_dir()
        };
        match self {
            Self::Cursor => installed_app("Cursor.app") || home.join(".cursor").is_dir(),
            Self::Copilot => {
                installed_app("Visual Studio Code.app")
                    || home.join(".copilot").is_dir()
                    || super::which::installed(home, "copilot").is_ok()
            }
            Self::Devin => {
                installed_app("Devin.app")
                    || installed_app("Windsurf.app")
                    || home.join(".config/devin").is_dir()
                    || super::which::installed(home, "devin").is_ok()
            }
            Self::ClaudeDesktop | Self::LMStudio | Self::Antigravity => {
                let app = |n: &str| {
                    home.join("Applications").join(n).is_dir()
                        || Path::new("/Applications").join(n).is_dir()
                };
                match self {
                    Self::ClaudeDesktop => app("Claude.app"),
                    Self::LMStudio => {
                        app("LM Studio.app") || exists(&home.join(".lmstudio/bin/lms"))
                    }
                    _ => app("Antigravity.app") || super::which::installed(home, "agy").is_ok(),
                }
            }
            Self::Gemini => super::which::installed(home, "gemini").is_ok(),
            _ => super::which::installed(home, name).is_ok(),
        }
    }
}
#[derive(Eq, PartialEq, Debug)]
enum Entry {
    Free,
    Ours,
    Alias,
    OtherCopy,
    Disabled,
    Other,
}

// macOS can retain ../ components in current_exe(). Registration, status
// and launch must describe one real bundle independent of the caller's cwd.
// Resolve only our executable. Never normalize a third party config in place.
fn installed_core() -> std::io::Result<PathBuf> {
    std::env::current_exe()?.canonicalize()
}

fn state(client: Client, path: &Path, command: &str) -> R<Entry> {
    if path.is_symlink() {
        return Err(INVALID);
    }
    let data = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Entry::Free),
        _ => return Err(INVALID),
    };
    let entries = if client == Client::Codex {
        let cfg: toml::Value = data.parse().map_err(|_| INVALID)?;
        serde_json::to_value(cfg.get("mcp_servers")).map_err(|_| INVALID)?
    } else {
        let mut cfg: Value = serde_json::from_str(&data).map_err(|_| INVALID)?;
        cfg.get_mut("mcpServers")
            .map(Value::take)
            .unwrap_or_default()
    };
    if entries.is_null() {
        return Ok(Entry::Free);
    }
    let entries = entries.as_object().ok_or(INVALID)?;
    let matches = |v: &Value| {
        let Some(path) = v["command"].as_str() else {
            return false;
        };
        let same = path == command
            || (path.ends_with("/PilotCore")
                && (path.contains("/CircuitPaw Pilot.app/Contents/MacOS/")
                    || std::fs::canonicalize(path)
                        .is_ok_and(|a| std::fs::canonicalize(command).is_ok_and(|b| a == b))));
        same && v["args"] == serde_json::json!(["--stdio"])
    };
    if let Some(v) = entries.get(ENTRY) {
        if matches(v) && v["command"] != command {
            return Ok(Entry::OtherCopy);
        }
        if v["command"] != command || !matches(v) {
            return Ok(Entry::Other);
        }
        return Ok(if v["enabled"] == false || v["disabled"] == true {
            Entry::Disabled
        } else {
            Entry::Ours
        });
    }
    Ok(if entries.values().any(matches) {
        Entry::Alias
    } else {
        Entry::Free
    })
}
/// Report only status. Never return paths, server definitions, tokens or
/// settings owned by other clients to the companion.
pub fn status() -> Value {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let exe = installed_core().ok();
    let status_for = |name: &str, client| {
        let Some(home) = home.as_ref().filter(|p| p.is_absolute()) else {
            return "unknown";
        };
        let Some(cmd) = exe.as_ref().and_then(|p| p.to_str()) else {
            return "unknown";
        };
        match state(client, &settings(client, home), cmd) {
            Ok(Entry::Free) if !client.present(home, name) => "missing",
            Ok(Entry::Free) => "available",
            Ok(Entry::Ours) => "registered",
            Ok(Entry::Other) => "conflict",
            Ok(Entry::OtherCopy) => "otherCopy",
            Ok(Entry::Alias) => "alias",
            Ok(Entry::Disabled) => "disabled",
            Err(_) => "unknown",
        }
    };
    serde_json::json!({"codex":status_for("codex",Client::Codex),"claude":status_for("claude",Client::Claude),
      "desktop":status_for("desktop",Client::ClaudeDesktop),"lmstudio":status_for("lmstudio",Client::LMStudio),
      "antigravity":status_for("antigravity",Client::Antigravity),"gemini":status_for("gemini",Client::Gemini),
      "cursor":status_for("cursor",Client::Cursor),"copilot":status_for("copilot",Client::Copilot),
      "devin":status_for("devin",Client::Devin)})
}
fn settings(client: Client, home: &Path) -> PathBuf {
    let from = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    match client {
        Client::ClaudeDesktop => {
            home.join("Library/Application Support/Claude/claude_desktop_config.json")
        }
        Client::LMStudio => home.join(".lmstudio/mcp.json"),
        Client::Antigravity => home.join(".gemini/config/mcp_config.json"),
        Client::Gemini => home.join(".gemini/settings.json"),
        Client::Cursor => home.join(".cursor/mcp.json"),
        Client::Copilot => from("COPILOT_HOME")
            .unwrap_or_else(|| home.join(".copilot"))
            .join("mcp-config.json"),
        Client::Devin => home.join(".config/devin/mcp_config.json"),
        Client::Codex => from("CODEX_HOME")
            .unwrap_or_else(|| home.join(".codex"))
            .join("config.toml"),
        // Claude uses ~/.claude.json unless its config root is explicit.
        // A stale ~/.claude/.claude.json can coexist with the real user file.
        Client::Claude => from("CLAUDE_CONFIG_DIR")
            .unwrap_or_else(|| home.to_owned())
            .join(".claude.json"),
    }
}
fn backup(config: &Path) -> R<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if !config.exists() {
        return Ok(());
    }
    if !config.is_file() || config.is_symlink() {
        return Err(INVALID);
    }
    let name = config.file_name().ok_or(INVALID)?.to_string_lossy();
    let path = config.with_file_name(format!(
        ".{name}.before-pilot-{}",
        crate::util::rand_token(10)
    ));
    let mut src = std::fs::File::open(config).map_err(|_| INVALID)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| "Could not save settings backup")?;
    std::io::copy(&mut src, &mut dst).map_err(|_| INVALID)?;
    dst.sync_all().map_err(|_| INVALID)
}
pub fn change(client_name: &str, remove: bool) -> R<&'static str> {
    let client = match client_name {
        "codex" => Client::Codex,
        "claude" => Client::Claude,
        "desktop" => Client::ClaudeDesktop,
        "lmstudio" => Client::LMStudio,
        "antigravity" => Client::Antigravity,
        "gemini" => Client::Gemini,
        "cursor" => Client::Cursor,
        "copilot" => Client::Copilot,
        "devin" => Client::Devin,
        _ => return Err("Unknown MCP client"),
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(INVALID)?;
    let program = if client.uses_json() {
        None
    } else {
        Some(super::which::installed(&home, client_name)?)
    };
    let core = installed_core().map_err(|_| "Cannot locate Pilot")?;
    if core.starts_with("/Volumes")
        || core
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err("Move Pilot to Applications first");
    }
    let command = core.to_str().ok_or("Cannot read app location")?;
    let cfg = settings(client, &home);
    match (state(client, &cfg, command)?, remove) {
        (Entry::Other, _) => return Err(CONFLICT),
        (Entry::OtherCopy, _) => return Err("Already linked to another copy of Pilot"),
        (Entry::Alias, _) => return Err("Pilot is already listed under another name"),
        (Entry::Disabled, _) => return Err("Pilot is disabled in this agent"),
        (Entry::Ours, false) => return Ok("Already connected"),
        (Entry::Free, true) => return Ok("Already removed"),
        _ => {}
    }
    if client.uses_json() {
        if !remove && !client.present(&home, client_name) {
            return Err("That agent is not installed on this computer");
        }
        // An app that was never opened has no settings file. An existing one is left alone.
        if !remove {
            create_empty(&cfg)?;
        }
        return edit_client(client, &cfg, command, remove);
    }
    backup(&cfg)?;
    let mut cli = Command::new(program.ok_or(INVALID)?);
    cli.current_dir(&home)
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    cli.args(["mcp", if remove { "remove" } else { "add" }]);
    if client == Client::Claude {
        cli.args(["--scope", "user"]);
        if !remove {
            cli.args(["--transport", "stdio"]);
        }
    }
    cli.arg(ENTRY);
    if !remove {
        cli.args(["--", command, "--stdio"]);
    }
    let result = cli
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "Agent not available")?;
    let expected = if remove { Entry::Free } else { Entry::Ours };
    if !result.success() || state(client, &cfg, command)? != expected {
        return Err("Could not verify agent settings");
    }
    Ok(if remove {
        "Removed Pilot from this client"
    } else {
        "Connected. Use a new chat."
    })
}
/// Locates the installed Claude Code CLI binary without inspecting credentials.
pub(super) fn claude_binary() -> R<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or(INVALID)?;
    super::which::installed(&home, "claude").map_err(|_| "Install the Claude Code CLI to use Claude here")
}

/// Checks whether Claude Code has an active OAuth plan sign-in.
/// Pilot never reads or prints raw credentials.
pub(super) fn claude_oauth_logged_in(path: &Path) -> bool {
    let Ok(result) = Command::new(path)
        .args(["auth", "status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let Ok(record) = serde_json::from_slice::<Value>(&result.stdout) else {
        return false;
    };
    result.status.success()
        && record["loggedIn"] == true
        && matches!(
            record["authMethod"].as_str(),
            Some("claude.ai" | "oauth_token")
        )
}

/// Checks whether a Claude API key is saved in Keychain (never returns the secret).
pub(super) fn claude_api_key_saved() -> bool {
    #[cfg(target_os = "macos")]
    {
        if cfg!(test) {
            return false;
        }
        super::wallet::saved(super::wallet::CLAUDE).is_some()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Returns the Claude CLI path when ready for `billing`:
/// - `Plan`: requires Claude Code OAuth login
/// - `Api`: requires a saved Claude API key in Keychain
/// - `Auto`: ready when EITHER Claude OAuth OR a saved Claude API key exists
#[cfg(target_os = "macos")]
pub(super) fn claude_cli_for_billing(billing: super::picker::BillingMode) -> R<PathBuf> {
    let path = claude_binary()?;
    match billing {
        super::picker::BillingMode::Plan => {
            if claude_oauth_logged_in(&path) {
                Ok(path)
            } else {
                Err("Sign in to Claude Code with a Claude account")
            }
        }
        super::picker::BillingMode::Api => {
            if claude_api_key_saved() {
                Ok(path)
            } else {
                Err("Add a Claude API key in Models settings")
            }
        }
        super::picker::BillingMode::Auto => {
            if claude_api_key_saved() || claude_oauth_logged_in(&path) {
                Ok(path)
            } else {
                Err("Sign in to Claude Code or add a Claude API key")
            }
        }
    }
}

/// Check Claude readiness for Pilot (OAuth sign-in OR saved Claude API key in Keychain).
#[cfg(target_os = "macos")]
pub(super) fn claude_cli() -> R<PathBuf> {
    claude_cli_for_billing(super::picker::BillingMode::Auto)
}

/// Pure, secret-free readiness snapshot for `--provider-readiness` and Settings UI.
/// Never reads or prints raw API keys, OAuth tokens, account IDs, or email addresses.
pub fn provider_readiness_snapshot(
    codex_plan_ready: bool,
    openai_api_saved: bool,
    openai_api_dry: bool,
    claude_cli_installed: bool,
    claude_plan_ready: bool,
    claude_api_saved: bool,
    gemini_cli_installed: bool,
    gemini_app_installed: bool,
    local_active_model: Option<&str>,
    local_verified: bool,
) -> Value {
    let chatgpt_ready = codex_plan_ready || (openai_api_saved && !openai_api_dry);
    let chatgpt_status = match (codex_plan_ready, openai_api_saved, openai_api_dry) {
        (true, true, false) => "Plan ready, API key saved",
        (true, true, true) => "Credit dry -> Plan ready",
        (true, false, _) => "Plan ready",
        (false, true, false) => "API key saved",
        (false, true, true) => "API credit dry",
        (false, false, _) => "Needs sign-in or API key",
    };
    let claude_ready = claude_cli_installed && (claude_plan_ready || claude_api_saved);
    let claude_status = match (claude_cli_installed, claude_plan_ready, claude_api_saved) {
        (true, true, true) => "Plan ready, API key saved",
        (true, true, false) => "Plan ready",
        (true, false, true) => "API key saved",
        (true, false, false) => "Needs sign-in or API key",
        (false, _, true) => "API key saved (install Claude CLI)",
        (false, _, false) => "Needs Claude CLI or API key",
    };
    let gemini_ready = gemini_cli_installed;
    let gemini_status = match (gemini_cli_installed, gemini_app_installed) {
        (true, _) => "Ready via Antigravity",
        (false, true) => "Gemini app installed (install agy CLI)",
        (false, false) => "Install Antigravity CLI",
    };
    let local_ready = local_active_model.is_some();
    let local_status = match (local_active_model, local_verified) {
        (Some(name), true) => format!("{name} verified"),
        (Some(name), false) => format!("{name} ready"),
        (None, _) => "No verified local model found".into(),
    };
    let recommended = if chatgpt_ready {
        "chatgpt"
    } else if claude_ready {
        "claude"
    } else if gemini_ready {
        "gemini"
    } else if local_ready {
        "local"
    } else {
        "none"
    };
    serde_json::json!({
        "chatgpt": {
            "plan_ready": codex_plan_ready,
            "api_key_saved": openai_api_saved,
            "api_credit_dry": openai_api_dry,
            "ready": chatgpt_ready,
            "status": chatgpt_status,
        },
        "claude": {
            "cli_installed": claude_cli_installed,
            "plan_ready": claude_plan_ready,
            "api_key_saved": claude_api_saved,
            "ready": claude_ready,
            "status": claude_status,
        },
        "gemini": {
            "cli_installed": gemini_cli_installed,
            "app_installed": gemini_app_installed,
            "ready": gemini_ready,
            "status": gemini_status,
        },
        "local": {
            "installed": local_ready,
            "active_model": local_active_model.unwrap_or(""),
            "verified": local_verified,
            "ready": local_ready,
            "status": local_status,
        },
        "recommended": recommended,
    })
}

/// Fast, non-network readiness probe across all Pilot providers (`--provider-readiness`).
/// Never touches the network, never spends tokens, and never prints secrets.
#[cfg(target_os = "macos")]
pub fn provider_readiness() -> Value {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let config_dir = crate::config::config_dir();
    let codex_installed = home
        .as_ref()
        .is_some_and(|h| super::which::installed(h, "codex").is_ok());
    let codex_auth = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".codex")))
        .map(|d| d.join("auth.json"))
        .is_some_and(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 2));
    let codex_plan_ready = codex_installed && codex_auth;
    let openai_api_saved = super::openai::key_saved();
    let openai_api_dry = super::openai::is_dry(&config_dir);

    let claude_bin = claude_binary().ok();
    let claude_cli_installed = claude_bin.is_some();
    let claude_plan_ready = claude_bin
        .as_deref()
        .is_some_and(claude_oauth_logged_in);
    let claude_api_saved = claude_api_key_saved();

    let gemini_cli_installed = antigravity_cli().is_ok();
    let gemini_app_installed = Path::new("/Applications/Gemini.app").is_dir()
        || home
            .as_ref()
            .is_some_and(|h| h.join("Applications/Gemini.app").is_dir());

    let local_inv = super::local_models::collect_live_local_inventory(None);
    let local_active = local_inv.active_key.as_deref();
    let local_verified = local_inv
        .cards
        .iter()
        .find(|c| c.is_active)
        .is_some_and(|c| c.integrity_verified);

    provider_readiness_snapshot(
        codex_plan_ready,
        openai_api_saved,
        openai_api_dry,
        claude_cli_installed,
        claude_plan_ready,
        claude_api_saved,
        gemini_cli_installed,
        gemini_app_installed,
        local_active,
        local_verified,
    )
}
/// Antigravity signs in through its own window, so finding it is enough here.
pub(super) fn antigravity_cli() -> R<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or(INVALID)?;
    super::which::installed(&home, "agy").map_err(|_| "Install the Antigravity CLI to use Gemini here")
}
fn interactive_args(core: &Path, model: &str, effort: &str) -> R<Vec<String>> {
    if !matches!(model, "" | "opus" | "sonnet" | "haiku")
        || !match model {
            "opus" => matches!(effort, "" | "low" | "medium" | "high" | "xhigh" | "max"),
            "sonnet" => matches!(effort, "" | "low" | "medium" | "high"),
            _ => effort.is_empty(),
        }
    {
        return Err("Select a supported model and effort");
    }
    let config = serde_json::json!({"mcpServers":{ENTRY:{"command":core,"args":["--stdio"],"type":"stdio"}}});
    let mut args = vec![
        "--strict-mcp-config".into(),
        "--mcp-config".into(),
        config.to_string(),
    ];
    if !model.is_empty() {
        args.extend(["--model".to_owned(), model.to_owned()])
    }
    if !effort.is_empty() {
        args.extend(["--effort".to_owned(), effort.to_owned()])
    }
    Ok(args)
}
pub fn interactive_claude(launch: bool) -> R<&'static str> {
    use std::os::unix::process::CommandExt;
    let path = claude_binary()?;
    let oauth_ok = claude_oauth_logged_in(&path);
    let api_ok = claude_api_key_saved();
    if !launch {
        return match (oauth_ok, api_ok) {
            (true, true) => Ok("Claude Code is signed in (plan and API key ready). No request made."),
            (true, false) => Ok("Claude Code is signed in. No request made."),
            (false, true) => Ok("Claude API key saved in Keychain. No request made."),
            (false, false) => Err("Sign in to Claude Code or add a Claude API key"),
        };
    }
    if !oauth_ok && !api_ok {
        return Err("Sign in to Claude Code or add a Claude API key");
    }
    if unsafe { isatty(0) } != 1 {
        return Err("Open the launcher in Terminal");
    }
    let socket = super::stdio::default_ui_path().map_err(|_| INVALID)?;
    let base = socket.parent().ok_or(INVALID)?;
    let item = base.join("interactive.json");
    let ready = "Choose Open Claude Code in Pilot first";
    if !item.is_file() || item.is_symlink() {
        return Err(ready);
    }
    let data = std::fs::read(&item).map_err(|_| ready)?;
    let route: Value = serde_json::from_slice(&data).map_err(|_| ready)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| ready)?
        .as_secs_f64();
    if !(0.0..=90.).contains(&(now - route["created"].as_f64().unwrap_or_default())) {
        return Err(ready);
    }
    let args = interactive_args(
        &installed_core().map_err(|_| ready)?,
        route["model"].as_str().ok_or(ready)?,
        route["effort"].as_str().ok_or(ready)?,
    )?;
    let directory = base.join("Claude Work");
    std::fs::create_dir_all(&directory).map_err(|_| ready)?;
    if directory.is_symlink() {
        return Err(INVALID);
    }
    std::fs::remove_file(item).map_err(|_| ready)?;
    let _err = Command::new(path).args(args).current_dir(directory).exec();
    Err("Could not open Claude Code")
}
unsafe extern "C" {
    fn isatty(fd: i32) -> i32;
}

#[test]
fn launch_has_no_prompt_no_key_and_a_single_mcp() {
    let argv = interactive_args(Path::new("/my app/PilotCore"), "opus", "high").unwrap();
    assert_eq!(argv.len(), 7);
    let v: Value = serde_json::from_str(&argv[2]).unwrap();
    assert_eq!(
        v["mcpServers"]["circuitpaw_pilot"]["command"],
        "/my app/PilotCore"
    );
    assert!(interactive_args(Path::new("/pilot"), "sonnet", "ultra").is_err());
    assert!(interactive_args(Path::new("/pilot"), "new option", "high").is_err());
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_command_is_canonical() {
        let path=installed_core().unwrap();
        assert!(path.is_absolute());
        assert_eq!(path,std::env::current_exe().unwrap().canonicalize().unwrap());
        assert!(!path.components().any(|item|item==std::path::Component::ParentDir));
    }

    #[test]
    fn newer_agents_are_added_and_removed_beside_what_is_there() {
        let home = std::env::temp_dir().join(crate::util::rand_token(16));
        std::fs::create_dir(&home).unwrap();
        for client in [Client::Cursor, Client::Copilot, Client::Devin] {
            let cfg = settings(client, &home);
            create_empty(&cfg).unwrap();
            std::fs::write(&cfg, r#"{"mcpServers":{"theirs":{"command":"/bin/theirs"}},"kept":1}"#).unwrap();
            create_empty(&cfg).unwrap();
            edit_client(client, &cfg, "/path/Pilot", false).unwrap();
            assert_eq!(state(client, &cfg, "/path/Pilot"), Ok(Entry::Ours));
            let added: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
            assert_eq!(added["mcpServers"]["theirs"]["command"], "/bin/theirs");
            assert_eq!(added["kept"], 1);
            assert_eq!(added["mcpServers"][ENTRY]["args"], serde_json::json!(["--stdio"]));
            assert_eq!(added["mcpServers"][ENTRY]["tools"] == serde_json::json!(["*"]), client == Client::Copilot);
            edit_client(client, &cfg, "/path/Pilot", true).unwrap();
            assert_eq!(state(client, &cfg, "/path/Pilot"), Ok(Entry::Free));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn never_overwrite_another_installation() {
        let dir = std::env::temp_dir().join(crate::util::rand_token(16));
        std::fs::create_dir(&dir).unwrap();
        for (client, ext, text) in [
            (
                Client::Codex,
                "toml",
                "[mcp_servers.circuitpaw_pilot]\ncommand='/path/Pilot'\nargs=['--stdio']",
            ),
            (
                Client::Claude,
                "json",
                r#"{"mcpServers":{"circuitpaw_pilot":{"command":"/path/Pilot","args":["--stdio"]}}}"#,
            ),
        ] {
            let p = dir.join(ext);
            assert_eq!(state(client, &p, "/path/Pilot"), Ok(Entry::Free));
            std::fs::write(&p, text).unwrap();
            assert_eq!(state(client, &p, "/path/Pilot"), Ok(Entry::Ours));
            assert_eq!(state(client, &p, "/new/location"), Ok(Entry::Other));
            backup(&p).unwrap();
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// One explicit installation command. Never retried on each app launch, and
/// never re-enable a disabled connection or take another installation's name.
pub fn connect_installed(selection: &[String]) -> Value {
    let before = status();
    let mut added = Vec::new();
    let mut failed = Vec::new();
    for name in [
        "codex",
        "claude",
        "desktop",
        "lmstudio",
        "antigravity",
        "gemini",
        "cursor",
        "copilot",
        "devin",
    ] {
        if before[name] == "available"
            && (selection.is_empty() || selection.iter().any(|s| s == name))
        {
            if change(name, false).is_ok() {
                added.push(name)
            } else {
                failed.push(name)
            }
        }
    }
    serde_json::json!({"added":added,"check":failed,"clients":status()})
}
/// A settings file for an app that has none yet. One that exists is left alone.
fn create_empty(cfg: &Path) -> R<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if cfg.symlink_metadata().is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(cfg.parent().ok_or(INVALID)?).map_err(|_| INVALID)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(cfg)
        .and_then(|mut file| file.write_all(b"{}\n"))
        .map_err(|_| INVALID)
}
fn edit_client(client: Client, cfg: &Path, command: &str, remove: bool) -> R<&'static str> {
    use std::{
        fs,
        io::Write,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let parent = cfg.parent().ok_or(INVALID)?;
    let m = cfg.symlink_metadata().map_err(|_| INVALID)?;
    if !m.is_file()
        || m.uid() != super::socket::uid()
        || m.nlink() != 1
        || m.len() > 4 * 1024 * 1024
        || parent.is_symlink()
    {
        return Err(INVALID);
    }
    let bytes = fs::read(cfg).map_err(|_| INVALID)?;
    let mut doc: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let section = doc
        .as_object_mut()
        .ok_or(INVALID)?
        .entry("mcpServers")
        .or_insert(Value::Null);
    if section.is_null() {
        *section = serde_json::json!({});
    }
    let map = section.as_object_mut().ok_or(INVALID)?;
    // Copilot also wants the transport and which tools to offer.
    let item = if client == Client::Copilot {
        serde_json::json!({"type":"stdio","command":command,"args":["--stdio"],"tools":["*"]})
    } else {
        serde_json::json!({"command":command,"args":["--stdio"]})
    };
    if remove {
        // An edited entry can have options of its own. Do not delete them.
        if map.get(ENTRY) != Some(&item) {
            return Err("The entry has custom settings. Remove it in the client.");
        }
        map.shift_remove(ENTRY);
    } else {
        if map.contains_key(ENTRY) {
            return Err(CONFLICT);
        }
        map.insert(ENTRY.into(), item);
    }
    let mut output = serde_json::to_vec_pretty(&doc).map_err(|_| INVALID)?;
    output.push(b'\n');
    backup(cfg)?;
    let temp = parent.join(format!(".pilot-{}.json", crate::util::rand_token(12)));
    let write = || -> R<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|_| INVALID)?;
        f.write_all(&output)
            .and_then(|_| f.sync_all())
            .map_err(|_| INVALID)?;
        let current = fs::symlink_metadata(cfg).map_err(|_| INVALID)?;
        if current.ino() != m.ino() || fs::read(cfg).map_err(|_| INVALID)? != bytes {
            return Err("Settings changed. Nothing replaced.");
        }
        fs::rename(&temp, cfg).map_err(|_| INVALID)
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    let verified = fs::read(cfg).map_err(|_| INVALID)?;
    if verified != output
        || state(client, cfg, command)? != if remove { Entry::Free } else { Entry::Ours }
    {
        return Err("Could not confirm this connection");
    }
    Ok(if remove {
        "Removed Pilot from this client"
    } else {
        "Added. Available next time this client loads its tools."
    })
}

#[cfg(test)]
mod never_opened {
    use super::*;

    #[test]
    fn an_installed_agent_with_no_settings_file_is_still_offered() {
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(crate::util::rand_token(16));
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["agy", "gemini"] {
            let path = bin.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for client in [Client::Antigravity, Client::Gemini] {
            assert!(client.present(&home, "gemini"));
            assert!(!settings(client, &home).exists());
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn test_v096_provider_readiness_reports_all_modes_without_leaking_secrets() {
        let snap = provider_readiness_snapshot(
            true,
            true,
            true,
            true,
            false,
            true,
            true,
            false,
            Some("holo-pilot-4b-v4"),
            true,
        );
        assert_eq!(snap["chatgpt"]["plan_ready"], true);
        assert_eq!(snap["chatgpt"]["api_key_saved"], true);
        assert_eq!(snap["chatgpt"]["api_credit_dry"], true);
        assert_eq!(snap["chatgpt"]["status"], "Credit dry -> Plan ready");
        let dry_only = provider_readiness_snapshot(
            false, true, true, false, false, false, false, false, None, false,
        );
        assert_eq!(dry_only["chatgpt"]["ready"], false);
        assert_eq!(dry_only["chatgpt"]["status"], "API credit dry");
        assert_eq!(dry_only["recommended"], "none");
        assert_eq!(snap["claude"]["plan_ready"], false);
        assert_eq!(snap["claude"]["api_key_saved"], true);
        assert_eq!(snap["claude"]["ready"], true);
        assert_eq!(snap["claude"]["status"], "API key saved");
        assert_eq!(snap["gemini"]["ready"], true);
        assert_eq!(snap["local"]["active_model"], "holo-pilot-4b-v4");
        assert_eq!(snap["local"]["verified"], true);
        assert_eq!(snap["recommended"], "chatgpt");

        let serialized = snap.to_string();
        for forbidden in ["sk-", "sk-ant-", "AIza", "Bearer ", "oauth_client_secret"] {
            assert!(!serialized.contains(forbidden), "readiness JSON must never contain {forbidden}");
        }
    }
}
