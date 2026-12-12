//! Instant Time-Travel Undo for FileSystem write/patch and Batch edits.
//! Captures lightweight pre-image snapshots (<= 2 MiB per file, 64-entry ring buffer)
//! so one call (`Batch(undo_last=true)`, `SiteMemory(action="undo")`, or `/ui/control`)
//! reverts edits in milliseconds.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ENTRIES: usize = 64;
const MAX_BYTES_PER_FILE: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct UndoEntry {
    pub id: u64,
    pub path: PathBuf,
    pub existed: bool,
    pub prev_bytes: Vec<u8>,
    pub ts_ms: u64,
    pub label: String,
}

struct UndoState {
    next_id: u64,
    ring: VecDeque<UndoEntry>,
}

fn state() -> &'static Mutex<UndoState> {
    static S: OnceLock<Mutex<UndoState>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(UndoState {
            next_id: 1,
            ring: VecDeque::with_capacity(MAX_ENTRIES),
        })
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Snapshot `path` before a write or patch. Silently skips files > 2 MiB.
pub fn record_before_write(path: &Path, label: &str) {
    let (existed, prev_bytes) = match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_BYTES_PER_FILE => {
            match std::fs::read(path) {
                Ok(b) => (true, b),
                Err(_) => return,
            }
        }
        Ok(m) if m.is_file() => return, // > 2 MiB, skip snapshot
        _ => (false, Vec::new()),
    };

    let mut st = match state().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let id = st.next_id;
    st.next_id += 1;
    if st.ring.len() >= MAX_ENTRIES {
        st.ring.pop_front();
    }
    st.ring.push_back(UndoEntry {
        id,
        path: path.to_path_buf(),
        existed,
        prev_bytes,
        ts_ms: now_ms(),
        label: label.to_string(),
    });
}

/// Revert the most recent `count` recorded file mutations (default 1, max 20).
pub fn undo_last(count: usize) -> Result<String, String> {
    let n = count.clamp(1, 20);
    let mut popped = Vec::with_capacity(n);
    {
        let mut st = match state().lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        for _ in 0..n {
            if let Some(e) = st.ring.pop_back() {
                popped.push(e);
            } else {
                break;
            }
        }
    }
    if popped.is_empty() {
        return Ok("Nothing to undo (undo history is empty).".into());
    }
    let mut lines = Vec::new();
    for e in popped {
        if e.existed {
            if let Some(parent) = e.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&e.path, &e.prev_bytes)
                .map_err(|err| format!("undo #{} failed restoring {}: {err}", e.id, e.path.display()))?;
            lines.push(format!(
                "Reverted #{} ({}) -> restored {} ({} bytes)",
                e.id,
                e.label,
                e.path.display(),
                e.prev_bytes.len()
            ));
        } else {
            let _ = std::fs::remove_file(&e.path);
            lines.push(format!(
                "Reverted #{} ({}) -> removed newly created {}",
                e.id,
                e.label,
                e.path.display()
            ));
        }
    }
    Ok(lines.join("\n"))
}

pub fn list_undo(limit: usize) -> String {
    let st = match state().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if st.ring.is_empty() {
        return "Undo history is empty.".into();
    }
    let lim = limit.clamp(1, MAX_ENTRIES);
    let mut lines = vec![format!("Undo history ({} snapshots, newest first):", st.ring.len())];
    for e in st.ring.iter().rev().take(lim) {
        let kind = if e.existed {
            format!("{} bytes", e.prev_bytes.len())
        } else {
            "new file".into()
        };
        lines.push(format!("  #{} [{}] {} ({})", e.id, e.label, e.path.display(), kind));
    }
    lines.join("\n")
}


/// Revert the most recent recorded mutation for a specific file path.
pub fn undo_path(target: &Path) -> Result<String, String> {
    let entry = {
        let mut st = match state().lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        st.ring
            .iter()
            .rposition(|e| e.path == target)
            .and_then(|pos| st.ring.remove(pos))
    };
    let Some(e) = entry else {
        return Ok(format!("No undo snapshot found for {}", target.display()));
    };
    if e.existed {
        if let Some(parent) = e.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&e.path, &e.prev_bytes)
            .map_err(|err| format!("undo #{} failed restoring {}: {err}", e.id, e.path.display()))?;
        Ok(format!("Reverted #{} ({}) -> restored {} ({} bytes)", e.id, e.label, e.path.display(), e.prev_bytes.len()))
    } else {
        let _ = std::fs::remove_file(&e.path);
        Ok(format!("Reverted #{} ({}) -> removed newly created {}", e.id, e.label, e.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_undo_restores_and_removes() {
        let dir = std::env::temp_dir().join(format!("wmcp_undo_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f_existing = dir.join("a.txt");
        std::fs::write(&f_existing, "original").unwrap();

        record_before_write(&f_existing, "patch");
        std::fs::write(&f_existing, "modified").unwrap();
        assert_eq!(std::fs::read_to_string(&f_existing).unwrap(), "modified");

        let msg = undo_path(&f_existing).unwrap();
        assert!(msg.contains("Reverted"));
        assert_eq!(std::fs::read_to_string(&f_existing).unwrap(), "original");

        let f_new = dir.join("new.txt");
        record_before_write(&f_new, "write");
        std::fs::write(&f_new, "fresh").unwrap();
        let _ = undo_path(&f_new).unwrap();
        assert!(!f_new.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
