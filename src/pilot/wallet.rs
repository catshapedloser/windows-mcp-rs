//! API keys the owner saved for Pilot, kept in their Keychain.

pub const CLAUDE: &str = "Pilot Claude API key";
pub const OPENAI: &str = "Pilot OpenAI API key";

/// Read by the tool that wrote it, so that macOS asks for no password.
pub fn saved(item: &str) -> Option<String> {
    let found = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", item, "-w"])
        .output()
        .ok()?;
    let key = String::from_utf8(found.stdout).ok()?.trim().to_string();
    (found.status.success() && !key.is_empty()).then_some(key)
}
