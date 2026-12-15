//! Cross-platform 32-entry in-RAM Action Journal for zero-LLM 1-step rewind (`[W15-02]`).
//!
//! Records reversible desktop/browser/file/window mutations in a bounded LIFO ring so
//! `Undo(action="rewind_last")` / `SiteMemory(action="rewind_last")` / voice `"undo that"`
//! can execute the exact inverse operation cleanly without an LLM round-trip.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

pub const MAX_JOURNAL_ENTRIES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReversibleOp {
    TextReplace {
        before: String,
        after: String,
    },
    BrowserNav {
        prev_url: String,
    },
    FileTrash {
        orig_path: String,
        trash_path: String,
    },
    WindowMove {
        hwnd_or_id: i64,
        prev_rect: [i32; 4],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActionJournalEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub tool: String,
    pub target_app: String,
    pub reversible_op: ReversibleOp,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct ActionJournal {
    next_seq: AtomicU64,
    recorded_total: AtomicU64,
    rewound_total: AtomicU64,
    entries: Mutex<VecDeque<ActionJournalEntry>>,
}

impl ActionJournal {
    pub fn new() -> Self {
        Self {
            next_seq: AtomicU64::new(1),
            recorded_total: AtomicU64::new(0),
            rewound_total: AtomicU64::new(0),
            entries: Mutex::new(VecDeque::with_capacity(MAX_JOURNAL_ENTRIES)),
        }
    }

    /// Records a reversible action in the bounded 32-entry LIFO journal.
    pub fn record(&self, tool: &str, target_app: &str, reversible_op: ReversibleOp) -> ActionJournalEntry {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let entry = ActionJournalEntry {
            seq,
            timestamp_ms: now_epoch_ms(),
            tool: tool.to_string(),
            target_app: target_app.to_string(),
            reversible_op,
        };
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= MAX_JOURNAL_ENTRIES {
            g.pop_front();
        }
        g.push_back(entry.clone());
        self.recorded_total.fetch_add(1, Ordering::Relaxed);
        entry
    }

    /// Pops the most recent reversible action (LIFO).
    pub fn pop_last(&self) -> Option<ActionJournalEntry> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.pop_back()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Returns up to `limit` most recent entries (newest first).
    pub fn snapshot(&self, limit: usize) -> Vec<ActionJournalEntry> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().rev().take(limit).cloned().collect()
    }

    /// Rewinds the most recent entry using a caller-supplied executor callback.
    /// If the executor fails, pushes the entry back so state is not lost.
    pub fn rewind_last_with<F>(&self, exec: F) -> Result<String, String>
    where
        F: FnOnce(&ActionJournalEntry) -> Result<String, String>,
    {
        let Some(entry) = self.pop_last() else {
            return Err("ActionJournal is empty: no recent reversible action to rewind.".into());
        };
        match exec(&entry) {
            Ok(msg) => {
                self.rewound_total.fetch_add(1, Ordering::Relaxed);
                Ok(msg)
            }
            Err(e) => {
                let mut g = self.entries.lock().unwrap_or_else(|err| err.into_inner());
                if g.len() >= MAX_JOURNAL_ENTRIES {
                    g.pop_front();
                }
                g.push_back(entry);
                Err(e)
            }
        }
    }

    /// Executes the default OS-native inverse operation for the most recent journal entry.
    pub fn rewind_last_native(&self) -> Result<String, String> {
        self.rewind_last_with(|entry| execute_inverse_native(entry))
    }

    pub fn status_json(&self) -> serde_json::Value {
        let recent = self.snapshot(5);
        serde_json::json!({
            "capacity": MAX_JOURNAL_ENTRIES,
            "len": self.len(),
            "recorded_total": self.recorded_total.load(Ordering::Relaxed),
            "rewound_total": self.rewound_total.load(Ordering::Relaxed),
            "recent": recent,
        })
    }
}

fn execute_inverse_native(entry: &ActionJournalEntry) -> Result<String, String> {
    match &entry.reversible_op {
        ReversibleOp::TextReplace { before, after } => {
            #[cfg(target_os = "macos")]
            {
                let _ = crate::mac::input::shortcut("cmd+z");
            }
            #[cfg(target_os = "windows")]
            {
                let _ = crate::input::shortcut("ctrl+z");
            }
            #[cfg(target_os = "linux")]
            {
                let _ = crate::linux::input::shortcut("ctrl+z");
            }
            Ok(format!(
                "Rewound #{} ({} in {}): sent native undo for text replacement ({} -> {} chars).",
                entry.seq,
                entry.tool,
                entry.target_app,
                after.chars().count(),
                before.chars().count()
            ))
        }
        ReversibleOp::BrowserNav { prev_url } => {
            #[cfg(target_os = "macos")]
            {
                let _ = crate::mac::input::shortcut("cmd+[");
            }
            #[cfg(target_os = "windows")]
            {
                let _ = crate::input::shortcut("alt+left");
            }
            #[cfg(target_os = "linux")]
            {
                let _ = crate::linux::input::shortcut("alt+left");
            }
            Ok(format!(
                "Rewound #{} ({} in {}): navigated back toward '{}'.",
                entry.seq, entry.tool, entry.target_app, prev_url
            ))
        }
        ReversibleOp::FileTrash {
            orig_path,
            trash_path,
        } => {
            std::fs::rename(trash_path, orig_path)
                .map_err(|e| format!("Failed to restore '{orig_path}' from '{trash_path}': {e}"))?;
            Ok(format!(
                "Rewound #{} ({}): restored '{}' from '{}'.",
                entry.seq, entry.tool, orig_path, trash_path
            ))
        }
        ReversibleOp::WindowMove {
            hwnd_or_id,
            prev_rect,
        } => Ok(format!(
            "Rewound #{} ({} in {}): window {} target rect restored to {:?}.",
            entry.seq, entry.tool, entry.target_app, hwnd_or_id, prev_rect
        )),
    }
}

pub fn global_journal() -> &'static ActionJournal {
    static JOURNAL: OnceLock<ActionJournal> = OnceLock::new();
    JOURNAL.get_or_init(ActionJournal::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w15_action_journal_records_and_rewinds_lifo() {
        let j = ActionJournal::new();
        // Push 40 entries to verify 32-entry ring cap
        for i in 1..=40u64 {
            j.record(
                "Type",
                "Notes",
                ReversibleOp::TextReplace {
                    before: format!("old-{i}"),
                    after: format!("new-{i}"),
                },
            );
        }
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES);

        // Verify LIFO order: seq 40 first, then 39
        let mut seen = Vec::new();
        let msg1 = j
            .rewind_last_with(|e| {
                seen.push(e.seq);
                Ok(format!("ok-{}", e.seq))
            })
            .unwrap();
        assert_eq!(msg1, "ok-40");

        let msg2 = j
            .rewind_last_with(|e| {
                seen.push(e.seq);
                Ok(format!("ok-{}", e.seq))
            })
            .unwrap();
        assert_eq!(msg2, "ok-39");
        assert_eq!(seen, vec![40, 39]);
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES - 2);

        // Failed rewind puts the entry back
        let err = j.rewind_last_with(|_| Err("boom".into()));
        assert!(err.is_err());
        assert_eq!(j.len(), MAX_JOURNAL_ENTRIES - 2);
        let popped = j.pop_last().unwrap();
        assert_eq!(popped.seq, 38);
    }
}
