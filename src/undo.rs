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

/// Pre-image snapshot held locally until the mutation succeeds (`commit()`).
/// If the subsequent write fails (e.g. `Permission denied` on a `0444` file),
/// dropping `PendingUndo` without calling `commit()` ensures no phantom entry
/// pollutes the undo ring or blocks `undo_last(1)` from reverting earlier edits.
pub struct PendingUndo {
    path: PathBuf,
    existed: bool,
    prev_bytes: Vec<u8>,
    label: String,
}

impl PendingUndo {
    pub fn commit(self) {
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
            path: self.path,
            existed: self.existed,
            prev_bytes: self.prev_bytes,
            ts_ms: now_ms(),
            label: self.label,
        });
    }
}

/// Captures `path`'s pre-image without pushing onto the global undo ring yet.
/// Call `.commit()` only AFTER the write/patch succeeds. Silently skips files > 2 MiB.
pub fn capture_before_write(path: &Path, label: &str) -> Option<PendingUndo> {
    let (existed, prev_bytes) = match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_BYTES_PER_FILE => {
            match std::fs::read(path) {
                Ok(b) => (true, b),
                Err(_) => return None,
            }
        }
        Ok(m) if m.is_file() => return None, // > 2 MiB, skip snapshot
        _ => (false, Vec::new()),
    };
    Some(PendingUndo {
        path: path.to_path_buf(),
        existed,
        prev_bytes,
        label: label.to_string(),
    })
}

/// Snapshot `path` before a write or patch. Silently skips files > 2 MiB.
#[allow(dead_code)]
pub fn record_before_write(path: &Path, label: &str) {
    if let Some(pending) = capture_before_write(path, label) {
        pending.commit();
    }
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

    #[test]
    fn test_v089_failed_write_does_not_pollute_undo_ring() {
        let dir = std::env::temp_dir().join(format!(
            "wmcp_undo_failed_write_{}",
            crate::util::rand_token(6)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes.md");
        let locked = dir.join("locked.txt");
        std::fs::write(&notes, "orig-notes").unwrap();
        std::fs::write(&locked, "locked-body").unwrap();

        // 1) Successful edit commits to undo ring.
        let p1 = capture_before_write(&notes, "FileSystem.write");
        std::fs::write(&notes, "edited-notes").unwrap();
        if let Some(p) = p1 {
            p.commit();
        }

        // 2) Failed write drops PendingUndo without committing.
        let p2 = capture_before_write(&locked, "FileSystem.write");
        let simulated_write_err: Result<(), &str> = Err("permission denied");
        if simulated_write_err.is_ok() {
            if let Some(p) = p2 {
                p.commit();
            }
        }

        // 3) undo_last(1) reverts notes.md cleanly rather than trying to rewrite locked.txt.
        let msg = undo_last(1).unwrap();
        assert!(msg.contains("notes.md"), "unexpected undo msg: {msg}");
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "orig-notes");
        assert_eq!(std::fs::read_to_string(&locked).unwrap(), "locked-body");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
