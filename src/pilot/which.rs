//! Where an agent's command line program lives. Only a copy that this user or
//! the system owns, and nobody else can write, is used.
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn installed(home: &Path, name: &str) -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let mut bins = vec![
        home.join(".local/bin").join(name),
        Path::new("/opt/homebrew/bin").join(name),
        Path::new("/usr/local/bin").join(name),
    ];
    if name == "codex" {
        bins.extend([
            home.join(".codex/packages/standalone/current/bin/codex"),
            home.join("Applications/Codex.app/Contents/Resources/codex"),
            PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
            home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            home.join("Library/Application Support/CircuitPaw Pilot/Providers/codex"),
        ]);
    }
    if let Some(p) = std::env::var_os("PATH") {
        bins.extend(
            std::env::split_paths(&p)
                .filter(|d| d.is_absolute())
                .map(|d| d.join(name)),
        );
    }
    let uid = super::socket::uid();
    // Codex runs tool calls through a helper that ships beside it. A copy
    // without the helper can talk but cannot act, so it is the last choice.
    let mut talks_only = None;
    for bin in bins {
        if let (Ok(real), Ok(m)) = (bin.canonicalize(), bin.metadata()) {
            if m.is_file()
                && (m.uid() == 0 || m.uid() == uid)
                && m.mode() & 0o022 == 0
                && m.mode() & 0o111 != 0
            {
                if name != "codex" || real.with_file_name("codex-code-mode-host").is_file() {
                    return Ok(real);
                }
                talks_only.get_or_insert(real);
            }
        }
    }
    if let Some(real) = talks_only {
        return Ok(real);
    }
    Err(if name == "codex" {
        "Install the Codex CLI"
    } else {
        "Install Claude Code"
    })
}
