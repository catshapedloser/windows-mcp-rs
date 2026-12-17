//! Live MCP sessions are distinct from local registrations and provider
//! sign-ins. Keep counts only. Client names are self reported, never trusted
//! for routing or access. Closing a stream releases its count.
#[cfg(target_os = "macos")]
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use tokio::sync::watch;
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Counts([u16; 10]);
#[derive(Debug)]
pub struct Presence {
    counts: watch::Sender<Counts>,
    family: OnceLock<usize>,
}
fn source() -> &'static watch::Sender<Counts> {
    static INSTANCE: OnceLock<watch::Sender<Counts>> = OnceLock::new();
    INSTANCE.get_or_init(|| watch::channel(Counts::default()).0)
}
fn family(name: &str) -> usize {
    let normalized: String = name
        .chars()
        .take(64)
        .flat_map(char::to_lowercase)
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if normalized.starts_with("codex") || normalized.starts_with("chatgpt") {
        0
    } else if normalized.starts_with("claudedesktop") || normalized == "claudeai" {
        4
    } else if normalized.starts_with("lmstudio") {
        5
    } else if normalized.starts_with("antigravity")
        || normalized.starts_with("googleantigravity")
        || normalized == "agy"
    {
        6
    } else if normalized.starts_with("cursor") {
        7
    } else if normalized.starts_with("visualstudiocode")
        || normalized.starts_with("vscode")
        || normalized.starts_with("copilot")
        || normalized.starts_with("githubcopilot")
    {
        8
    } else if normalized.starts_with("devin") || normalized.starts_with("windsurf") {
        9
    } else if normalized.starts_with("claude") {
        1
    } else if normalized.starts_with("gemini") || normalized.starts_with("googlegemini") {
        2
    } else {
        3
    }
}
impl Presence {
    pub fn session() -> Arc<Self> {
        Arc::new(Self {
            counts: source().clone(),
            family: OnceLock::new(),
        })
    }
    pub fn register(&self, name: &str) {
        self.family.get_or_init(|| {
            let slot = family(name);
            self.counts
                .send_modify(|c| c.0[slot] = c.0[slot].saturating_add(1));
            slot
        });
    }
}
impl Drop for Presence {
    fn drop(&mut self) {
        if let Some(slot) = self.family.get() {
            self.counts
                .send_modify(|c| c.0[*slot] = c.0[*slot].saturating_sub(1));
        }
    }
}
#[cfg(target_os = "macos")]
pub struct Watch(watch::Receiver<Counts>);
#[cfg(target_os = "macos")]
impl Watch {
    pub fn new() -> Self {
        Self(source().subscribe())
    }
    pub fn has_changed(&self) -> bool {
        self.0.has_changed().unwrap_or(false)
    }
    pub fn packet(&mut self) -> Value {
        let [codex, claude, gemini, other, desktop, lmstudio, antigravity, cursor, copilot, devin] =
            self.0.borrow_and_update().0;
        json!({"phase":"agents","live":{"codex":codex,"claude":claude,"gemini":gemini,"other":other,"desktop":desktop,"lmstudio":lmstudio,"antigravity":antigravity,"cursor":cursor,"copilot":copilot,"devin":devin}})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_initialize_does_not_double_count_or_publish_names() {
        let (counts, _) = watch::channel(Counts::default());
        let first = Presence {
            counts: counts.clone(),
            family: OnceLock::new(),
        };
        let second = Presence {
            counts: counts.clone(),
            family: OnceLock::new(),
        };
        first.register("claude-code");
        first.register("codex");
        second.register("Claude Desktop");
        assert_eq!(counts.borrow().0, [0, 1, 0, 0, 1, 0, 0, 0, 0, 0]);
        drop(first);
        assert_eq!(counts.borrow().0, [0, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        drop(second);
        assert_eq!(counts.borrow().0, [0; 10]);
        assert_eq!(family("cursor-vscode"), 7);
        assert_eq!(family("Visual Studio Code"), 8);
        assert_eq!(family("windsurf-client"), 9);
        assert_eq!(family("LM Studio"), 5);
        assert_eq!(family("Google Antigravity CLI"), 6);
        assert_eq!(family("Codex CLI"), 0);
        assert_eq!(family("gemini-cli"), 2);
        assert_eq!(family("MyOrg Private Client"), 3);
    }
}
