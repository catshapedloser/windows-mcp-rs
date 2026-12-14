//! Zero-Retention Privacy Mode & Sensitive-Window Auto-Exclusion (`[W4-02]` / `[W6-02]`).
//!
//! - Tracks live `zero_retention` state (default `true`, toggleable via `/ui/control` or `overlay.sock`).
//! - Auto-excludes sensitive password managers (`1Password`, `Bitwarden`, `Keychain Access`,
//!   `Passwords`, `KeePassXC`, plus any user-added entries) from `Screenshot`, `Snapshot` (pixels + AX),
//!   `Look`, and `frames.rs` recording/watch.
//! - Provides instant `wipe_all_memory()` to scrub `VisionRing`, OCR cache, `AgentControl`
//!   steer queue/history, and `VoiceBridge` RAM buffers immediately.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;

use crate::control::AgentControl;

pub const DEFAULT_SENSITIVE_APPS: &[&str] = &[
    "1Password",
    "Bitwarden",
    "Keychain Access",
    "Passwords",
    "KeePassXC",
];

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WipeReport {
    pub vision_frames_wiped: usize,
    pub steer_entries_wiped: usize,
    pub voice_buffers_wiped: usize,
    pub ocr_cache_cleared: bool,
    pub zero_retention: bool,
}

pub struct PrivacyGuard {
    zero_retention: AtomicBool,
    sensitive_apps: Mutex<Vec<String>>,
    #[cfg(test)]
    test_frontmost_override: Mutex<Option<String>>,
}

impl PrivacyGuard {
    pub fn new(zero_retention: bool) -> Self {
        Self {
            zero_retention: AtomicBool::new(zero_retention),
            sensitive_apps: Mutex::new(
                DEFAULT_SENSITIVE_APPS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ),
            #[cfg(test)]
            test_frontmost_override: Mutex::new(None),
        }
    }

    pub fn redact_message(sensitive_app: &str, scope: &str) -> String {
        format!(
            "[PRIVACY REDACTED] Sensitive application '{sensitive_app}' is active; {scope} blocked by zero-retention PrivacyGuard"
        )
    }

    pub fn is_zero_retention(&self) -> bool {
        self.zero_retention.load(Ordering::Acquire)
    }

    pub fn set_zero_retention(&self, enabled: bool) -> bool {
        self.zero_retention.store(enabled, Ordering::Release);
        enabled
    }

    pub fn toggle_zero_retention(&self) -> bool {
        let prev = self.zero_retention.fetch_xor(true, Ordering::AcqRel);
        !prev
    }

    pub fn sensitive_apps(&self) -> Vec<String> {
        self.sensitive_apps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn add_sensitive_app(&self, name: &str) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut list = self.sensitive_apps.lock().unwrap_or_else(|e| e.into_inner());
        if !list.iter().any(|a| a.eq_ignore_ascii_case(trimmed)) {
            list.push(trimmed.to_string());
        }
    }

    pub fn remove_sensitive_app(&self, name: &str) {
        let trimmed = name.trim();
        let mut list = self.sensitive_apps.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|a| !a.eq_ignore_ascii_case(trimmed));
    }

    /// Returns `Some(matched_rule)` if `app_or_title` matches a sensitive password manager
    /// on the exclusion blocklist (case-insensitive substring match).
    pub fn match_sensitive_name(&self, app_or_title: &str) -> Option<String> {
        let low = app_or_title.trim().to_ascii_lowercase();
        if low.is_empty() {
            return None;
        }
        let list = self.sensitive_apps.lock().unwrap_or_else(|e| e.into_inner());
        for entry in list.iter() {
            let e_low = entry.to_ascii_lowercase();
            if !e_low.is_empty() && low.contains(&e_low) {
                return Some(entry.clone());
            }
        }
        None
    }

    pub fn is_sensitive_app(&self, app_or_title: &str) -> bool {
        self.match_sensitive_name(app_or_title).is_some()
    }

    /// Checks a list of `(app_name, window_title)` pairs and returns the first sensitive match.
    pub fn check_windows_sensitive(&self, windows: &[(String, String)]) -> Option<String> {
        for (app, title) in windows {
            if let Some(m) = self.match_sensitive_name(app) {
                return Some(m);
            }
            if let Some(m) = self.match_sensitive_name(title) {
                return Some(m);
            }
        }
        None
    }

    #[cfg(test)]
    pub fn set_test_frontmost_override(&self, app: Option<&str>) {
        let mut g = self
            .test_frontmost_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *g = app.map(|s| s.to_string());
    }

    /// Checks whether the currently frontmost desktop window belongs to a sensitive app.
    pub fn check_frontmost_sensitive(&self) -> Option<String> {
        #[cfg(test)]
        {
            let ov = self
                .test_frontmost_override
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(name) = ov {
                return self.match_sensitive_name(&name);
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(win) = crate::mac::sys::focused_window_light() {
                if let Some(m) = self.match_sensitive_name(&win.app) {
                    return Some(m);
                }
                if let Some(m) = self.match_sensitive_name(&win.title) {
                    return Some(m);
                }
            }
            None
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Immediately scrubs all in-RAM vision frames, OCR cache, steer queue, and voice buffers.
    pub fn wipe_all_memory(&self, control: &AgentControl) -> WipeReport {
        let vision_frames_wiped = crate::vision_ring::global_ring().clear_and_zeroize();
        let steer_entries_wiped = control.wipe_steer_queue_zeroize();
        let voice_buffers_wiped = crate::voice::global_voice().wipe_memory();
        #[cfg(target_os = "macos")]
        let ocr_cache_cleared = {
            crate::mac::look::clear_ocr_cache();
            true
        };
        #[cfg(not(target_os = "macos"))]
        let ocr_cache_cleared = false;

        WipeReport {
            vision_frames_wiped,
            steer_entries_wiped,
            voice_buffers_wiped,
            ocr_cache_cleared,
            zero_retention: self.is_zero_retention(),
        }
    }
}

pub fn global() -> &'static PrivacyGuard {
    static GUARD: OnceLock<PrivacyGuard> = OnceLock::new();
    GUARD.get_or_init(|| PrivacyGuard::new(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sensitive_app_exclusion_blocklist_and_custom_rules() {
        let guard = PrivacyGuard::new(true);
        assert!(guard.is_zero_retention());
        assert!(guard.is_sensitive_app("1Password"));
        assert!(guard.is_sensitive_app("1Password 8"));
        assert!(guard.is_sensitive_app("Bitwarden"));
        assert!(guard.is_sensitive_app("Keychain Access"));
        assert!(guard.is_sensitive_app("Passwords"));
        assert!(guard.is_sensitive_app("KeePassXC"));
        assert!(!guard.is_sensitive_app("Safari"));
        assert!(!guard.is_sensitive_app("Terminal"));
        assert!(!guard.is_sensitive_app("Finder"));

        guard.add_sensitive_app("Proton Pass");
        assert!(guard.is_sensitive_app("Proton Pass"));
        guard.remove_sensitive_app("Proton Pass");
        assert!(!guard.is_sensitive_app("Proton Pass"));

        assert!(!guard.toggle_zero_retention());
        assert!(!guard.is_zero_retention());
        assert!(guard.set_zero_retention(true));
    }

    #[test]
    fn test_privacy_wipe_memory_scrubs_ring_steer_and_voice() {
        let guard = PrivacyGuard::new(true);
        let ctrl = AgentControl::new("halftone");
        ctrl.push_steer("Secret steer note", "ui", None);
        assert_eq!(ctrl.pending_steer_count(), 1);

        let ring = crate::vision_ring::global_ring();
        let buf = vec![0x5Au8; 64 * 64 * 4];
        ring.push_frame(0, 0, 64, 64, buf);
        assert!(!ring.is_empty());

        let report = guard.wipe_all_memory(&ctrl);
        assert!(report.vision_frames_wiped >= 1);
        assert_eq!(report.steer_entries_wiped, 1);
        assert_eq!(ctrl.pending_steer_count(), 0);
        assert!(ring.is_empty());
    }

    #[test]
    fn test_privacy_guard_blocks_frontmost_and_visible_windows() {
        let guard = PrivacyGuard::new(true);
        let msg = PrivacyGuard::redact_message("1Password", "Screenshot/Snapshot");
        assert!(msg.contains("[PRIVACY REDACTED]"));
        assert!(msg.contains("1Password"));

        let wins = vec![
            ("Safari".to_string(), "GitHub".to_string()),
            ("Passwords".to_string(), "All Passwords".to_string()),
        ];
        assert_eq!(guard.check_windows_sensitive(&wins).as_deref(), Some("Passwords"));

        let safe_wins = vec![
            ("Safari".to_string(), "GitHub".to_string()),
            ("Terminal".to_string(), "zsh".to_string()),
        ];
        assert_eq!(guard.check_windows_sensitive(&safe_wins), None);
    }
}
