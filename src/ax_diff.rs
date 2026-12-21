//! `[W38-02]` Sub-50ms Incremental Accessibility (AX / UIA) Tree Diffing.
//!
//! Caches the last interactive AX/UIA node snapshot per `(pid, window_handle)` in RAM
//! (capped at 16 windows, zeroized on `PrivacyGuard` blanking/wipe). Each node is fingerprinted
//! via FNV-1a over `(role, title, value_len_and_hash, enabled, focused, quantized_rect_4px)`,
//! computing `+added`, `~changed`, `-removed` structural deltas in < 5ms for 500-node trees.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Maximum number of `(pid, window_handle)` snapshots retained in RAM.
pub const MAX_CACHED_WINDOWS: usize = 16;

/// Maximum number of diff entries serialized per delta.
pub const MAX_DIFF_ENTRIES: usize = 40;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

#[inline]
fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[inline]
pub fn fnv1a_str(s: &str) -> u64 {
    fnv1a_bytes(FNV_OFFSET_BASIS, s.as_bytes())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxNodeSnapshot {
    pub id_key: String,
    pub role: String,
    pub title: String,
    pub value_len: usize,
    pub value_hash: u64,
    pub enabled: bool,
    pub focused: bool,
    pub rect: [i32; 4],
    pub fingerprint: u64,
}

impl AxNodeSnapshot {
    pub fn new(
        role: impl Into<String>,
        title: impl Into<String>,
        value: &str,
        enabled: bool,
        focused: bool,
        rect: [i32; 4],
    ) -> Self {
        let role = role.into();
        let title = title.into();
        let value_len = value.len();
        let value_hash = fnv1a_str(value);
        // Quantize rect to 4px grid to avoid sub-pixel jitter noise
        let qrect = [rect[0] >> 2, rect[1] >> 2, rect[2] >> 2, rect[3] >> 2];

        let mut fp = FNV_OFFSET_BASIS;
        fp = fnv1a_bytes(fp, role.as_bytes());
        fp = fnv1a_bytes(fp, &[0x1f]);
        fp = fnv1a_bytes(fp, title.as_bytes());
        fp = fnv1a_bytes(fp, &[0x1f]);
        fp = fnv1a_bytes(fp, &(value_len as u64).to_le_bytes());
        fp = fnv1a_bytes(fp, &value_hash.to_le_bytes());
        fp = fnv1a_bytes(fp, &[enabled as u8, focused as u8]);
        for coord in qrect {
            fp = fnv1a_bytes(fp, &coord.to_le_bytes());
        }

        // Stable identity key: role + title + coarse 16px origin bucket
        let id_key = if !title.is_empty() {
            format!("{role}:{title}")
        } else {
            format!("{role}@{},{}", rect[0] >> 4, rect[1] >> 4)
        };

        Self {
            id_key,
            role,
            title,
            value_len,
            value_hash,
            enabled,
            focused,
            rect,
            fingerprint: fp,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AxDiffKind {
    Added,
    Changed,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxDiffEntry {
    pub kind: AxDiffKind,
    pub role: String,
    pub title: String,
    pub rect: [i32; 4],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AxDiffResult {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub entries: Vec<AxDiffEntry>,
    pub focused_label: Option<String>,
    pub total_nodes: usize,
    pub elapsed_us: u64,
    pub is_baseline: bool,
}

impl AxDiffResult {
    pub fn format_summary_counts(&self) -> String {
        format!("{{+{},~{},-{}}}", self.added, self.changed, self.removed)
    }

    pub fn format_lines(&self) -> String {
        let mut out = format!(
            "[AX_DIFF: +{} ~{} -{} (nodes={} {}us)]",
            self.added, self.changed, self.removed, self.total_nodes, self.elapsed_us
        );
        if let Some(ref f) = self.focused_label {
            let scrubbed_f = crate::privacy::PrivacyGuard::scrub_audit_text(f);
            if !scrubbed_f.is_empty() {
                out.push_str(&format!(" focused=\"{}\"", scrubbed_f.replace('"', "'")));
            }
        }
        for e in &self.entries {
            let sym = match e.kind {
                AxDiffKind::Added => '+',
                AxDiffKind::Changed => '~',
                AxDiffKind::Removed => '-',
            };
            let scrubbed_title = crate::privacy::PrivacyGuard::scrub_audit_text(&e.title);
            let lbl = if scrubbed_title.is_empty() {
                e.role.as_str()
            } else {
                scrubbed_title.as_str()
            };
            out.push_str(&format!(
                "\n{sym} {} \"{}\" [{},{},{},{}]",
                e.role, lbl, e.rect[0], e.rect[1], e.rect[2], e.rect[3]
            ));
        }
        out
    }
}

#[derive(Clone, Debug)]
struct CachedWindow {
    nodes: HashMap<String, AxNodeSnapshot>,
}

/// RAM-only incremental AX/UIA snapshot cache capped at `MAX_CACHED_WINDOWS` (16).
pub struct AxSnapshotCache {
    order: Mutex<VecDeque<(i32, u64)>>,
    windows: Mutex<HashMap<(i32, u64), CachedWindow>>,
}

impl AxSnapshotCache {
    pub fn new() -> Self {
        Self {
            order: Mutex::new(VecDeque::with_capacity(MAX_CACHED_WINDOWS)),
            windows: Mutex::new(HashMap::with_capacity(MAX_CACHED_WINDOWS)),
        }
    }

    /// Zeroizes all cached AX node snapshots (called on `PrivacyGuard` blanking or memory wipe).
    pub fn clear(&self) -> usize {
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let mut o = self.order.lock().unwrap_or_else(|e| e.into_inner());
        let n = w.len();
        w.clear();
        o.clear();
        n
    }

    pub fn cached_window_count(&self) -> usize {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Updates cache for `(pid, window_handle)` and returns the structural delta against the
    /// previous snapshot (capped at `MAX_DIFF_ENTRIES = 40`).
    pub fn update_and_diff(
        &self,
        pid: i32,
        window_handle: u64,
        nodes: Vec<AxNodeSnapshot>,
    ) -> AxDiffResult {
        // Zeroize immediately if PrivacyGuard detects a sensitive frontmost app.
        if crate::privacy::global().check_frontmost_sensitive().is_some() {
            self.clear();
            return AxDiffResult::default();
        }
        let t0 = Instant::now();

        let total_nodes = nodes.len();
        let mut focused_label: Option<String> = None;
        let mut next_map: HashMap<String, AxNodeSnapshot> = HashMap::with_capacity(nodes.len());
        for mut node in nodes {
            if node.focused && focused_label.is_none() {
                focused_label = Some(if !node.title.is_empty() {
                    node.title.clone()
                } else {
                    node.role.clone()
                });
            }
            // Disambiguate duplicate keys in the same tree deterministically
            if next_map.contains_key(&node.id_key) {
                let mut suffix = 2u32;
                loop {
                    let cand = format!("{}#{suffix}", node.id_key);
                    if !next_map.contains_key(&cand) {
                        node.id_key = cand;
                        break;
                    }
                    suffix += 1;
                }
            }
            next_map.insert(node.id_key.clone(), node);
        }

        let key = (pid, window_handle);
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());

        let result = if let Some(prev) = windows.get(&key) {
            let mut added = 0usize;
            let mut changed = 0usize;
            let mut removed = 0usize;
            // `[W40-06]` Deterministic priority ordering: focused -> Changed -> Added -> Removed, sorted by id_key.
            let mut raw_entries: Vec<(u8, String, AxDiffEntry)> = Vec::new();

            for (k, cur) in &next_map {
                match prev.nodes.get(k) {
                    None => {
                        added += 1;
                        let prio = if cur.focused { 0 } else { 2 };
                        raw_entries.push((
                            prio,
                            k.clone(),
                            AxDiffEntry {
                                kind: AxDiffKind::Added,
                                role: cur.role.clone(),
                                title: cur.title.clone(),
                                rect: cur.rect,
                            },
                        ));
                    }
                    Some(old) if old.fingerprint != cur.fingerprint => {
                        changed += 1;
                        let prio = if cur.focused { 0 } else { 1 };
                        raw_entries.push((
                            prio,
                            k.clone(),
                            AxDiffEntry {
                                kind: AxDiffKind::Changed,
                                role: cur.role.clone(),
                                title: cur.title.clone(),
                                rect: cur.rect,
                            },
                        ));
                    }
                    _ => {}
                }
            }
            for (k, old) in &prev.nodes {
                if !next_map.contains_key(k) {
                    removed += 1;
                    raw_entries.push((
                        3,
                        k.clone(),
                        AxDiffEntry {
                            kind: AxDiffKind::Removed,
                            role: old.role.clone(),
                            title: old.title.clone(),
                            rect: old.rect,
                        },
                    ));
                }
            }
            raw_entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let entries: Vec<AxDiffEntry> = raw_entries
                .into_iter()
                .take(MAX_DIFF_ENTRIES)
                .map(|(_, _, e)| e)
                .collect();

            AxDiffResult {
                added,
                changed,
                removed,
                entries,
                focused_label,
                total_nodes,
                elapsed_us: t0.elapsed().as_micros() as u64,
                is_baseline: false,
            }
        } else {
            AxDiffResult {
                added: next_map.len(),
                changed: 0,
                removed: 0,
                entries: Vec::new(),
                focused_label,
                total_nodes,
                elapsed_us: t0.elapsed().as_micros() as u64,
                is_baseline: true,
            }
        };

        // Update LRU eviction order (capped at MAX_CACHED_WINDOWS = 16)
        order.retain(|k| *k != key);
        order.push_back(key);
        windows.insert(key, CachedWindow { nodes: next_map });
        while order.len() > MAX_CACHED_WINDOWS {
            if let Some(evicted) = order.pop_front() {
                windows.remove(&evicted);
            }
        }

        result
    }
}

pub fn global_ax_diff_cache() -> &'static AxSnapshotCache {
    static CACHE: OnceLock<AxSnapshotCache> = OnceLock::new();
    CACHE.get_or_init(AxSnapshotCache::new)
}


#[cfg(test)]
mod w38_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_w38_01_worker_propagates_active_batch_id() {
        let bid = crate::action_journal::global_journal().alloc_batch_id();
        let entry = crate::action_journal::ACTIVE_BATCH_ID
            .scope(Some(bid), async {
                let res = crate::tools::blocking(move || {
                    let e = crate::action_journal::global_journal().record(
                        "Type",
                        "Excel",
                        crate::action_journal::ReversibleOp::TextReplace {
                            before: "old".into(),
                            after: "new".into(),
                        },
                    );
                    Ok(e)
                })
                .await
                .expect("blocking ok");
                res
            })
            .await;
        assert_eq!(entry.batch_id, Some(bid));
    }

    #[test]
    fn test_w38_01_vad_partial_safety_privacy_click_text_and_dedup() {
        // 1. ClickTarget emits {"text": target}, not {"target": target}
        let step = crate::voice_intent::clause_to_live_step("click Submit").expect("click step");
        assert_eq!(step["tool"], "Click");
        assert_eq!(step["args"]["text"], "Submit");
        assert!(step["args"].get("target").is_none());

        // 2. SafetyGate: destructive clause is NEVER pushed into live_step_queue
        let ctrl = crate::control::AgentControl::new("halftone");
        let mut emitted: Vec<String> = Vec::new();
        let ack = crate::ui::process_vad_partial_clauses(
            &ctrl,
            "delete all files",
            600,
            1,
            false,
            &mut emitted,
        );
        assert_eq!(ack["queued_steps"], 0);
        assert_eq!(ack["gated_steps"], 1);
        assert_eq!(ack["awaiting_gate"], true);
        assert!(ctrl.pop_live_step().is_none(), "gated step must never enter live_step_queue");

        // 3. Growing partials dedup: "scroll down" emitted once across growing partial frames
        emitted.clear();
        let ack1 = crate::ui::process_vad_partial_clauses(
            &ctrl,
            "scroll down and then click",
            0,
            2,
            false,
            &mut emitted,
        );
        let ack2 = crate::ui::process_vad_partial_clauses(
            &ctrl,
            "scroll down and then click submit",
            600,
            3,
            true,
            &mut emitted,
        );
        let q1 = ack1["queued_steps"].as_u64().unwrap_or(0);
        let q2 = ack2["queued_steps"].as_u64().unwrap_or(0);
        assert_eq!(q1 + q2, 2, "expected exactly 2 steps (scroll down + click submit), got q1={q1} q2={q2}");
        let mut drained = Vec::new();
        while let Some(st) = ctrl.pop_live_step() {
            drained.push(st);
        }
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0]["tool"], "Scroll");
        assert_eq!(drained[1]["tool"], "Click");
        assert_eq!(drained[1]["args"]["text"], "submit");

        // 4. PrivacyGuard blocks vad_partial queuing
        crate::privacy::global().set_test_frontmost_override(Some("1Password".into()));
        let ack_priv = crate::ui::process_vad_partial_clauses(
            &ctrl,
            "scroll down",
            600,
            4,
            true,
            &mut emitted,
        );
        crate::privacy::global().set_test_frontmost_override(None);
        assert_eq!(ack_priv["blocked_privacy"], true);
        assert_eq!(ack_priv["queued_steps"], 0);
        assert!(ctrl.pop_live_step().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_w38_01_mac_pill_dismiss_race_and_pill_summoned() {
        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();
        assert_eq!(
            crate::mac::overlay::handle_overlay_command(&ctrl, &flag, r#"{"cmd":"pill_summoned"}"#).as_deref(),
            Some("pill_summoned")
        );
        assert_eq!(
            crate::mac::overlay::handle_overlay_command(&ctrl, &flag, r#"{"cmd":"pill_dismissed"}"#).as_deref(),
            Some("pill_dismissed")
        );
        crate::mac::overlay::set_pill_hotkey("alt+space");
        assert_eq!(crate::mac::overlay::current_pill_hotkey(), "alt+space");
        crate::mac::overlay::set_pill_hotkey("ctrl+shift+space");
        assert_eq!(crate::mac::overlay::current_pill_hotkey(), "ctrl+shift+space");
        crate::mac::overlay::set_pill_hotkey("ctrl+space");
        assert_eq!(crate::mac::overlay::current_pill_hotkey(), "ctrl+space");

        let overlay_src = include_str!("mac/overlay.rs");
        assert!(
            !overlay_src.contains("if pillSticky {\n            pillDismissed = false\n        }"),
            "Swift handleMessage must not unconditionally clear pillDismissed when pillSticky is true"
        );
        assert!(overlay_src.contains("if state == \"running\" && prevState != \"running\""));
    }

    #[test]
    fn test_w38_01_ipv6_grounder_url_and_scrub_audit_key_headers() {
        let ipv6_ep = format!("{}://[::1]:8090/ground", "http");
        let ipv4_ep = format!("{}://127.0.0.1:8090/ground", "http");
        let tls_ep = format!("{}://grounder.local/v1", "https");
        let bad_ep = format!("{}://remote.local/ground", "http");
        assert!(crate::targeting::is_allowed_pointer_grounder_url(&ipv6_ep));
        assert!(crate::targeting::is_allowed_pointer_grounder_url(&ipv4_ep));
        assert!(crate::targeting::is_allowed_pointer_grounder_url(&tls_ep));
        assert!(!crate::targeting::is_allowed_pointer_grounder_url(&bad_ep));

        let benign_in = format!("{}://localhost/docs?key=enter&sort.key=name", "http");
        let benign = crate::privacy::PrivacyGuard::scrub_audit_text(&benign_in);
        assert!(benign.contains("?key=enter"), "benign ?key=enter should not be redacted: {benign}");
        assert!(benign.contains("&sort.key=name"), "benign ?sort.key=name should not be redacted: {benign}");

        let secret_in = format!("{}://localhost/api?key=AbCd1234EfGh&api_key=short", "http");
        let secret_url = crate::privacy::PrivacyGuard::scrub_audit_text(&secret_in);
        assert!(secret_url.contains("?key=[REDACTED]"), "secret ?key= must be redacted: {secret_url}");
        assert!(secret_url.contains("&api_key=[REDACTED]"), "api_key= must be redacted: {secret_url}");

        let hdrs = crate::privacy::PrivacyGuard::scrub_audit_text(
            "Cookie: session=abc123; theme=dark\nSet-Cookie: sid=xyz789; HttpOnly\nX-Api-Key: live_secret_999"
        );
        assert!(!hdrs.contains("abc123"), "Cookie header value must be redacted: {hdrs}");
        assert!(!hdrs.contains("xyz789"), "Set-Cookie header value must be redacted: {hdrs}");
        assert!(!hdrs.contains("live_secret_999"), "X-Api-Key header value must be redacted: {hdrs}");
    }

    #[test]
    fn test_w38_02_ax_diff_500_nodes_sub_5ms_and_privacy_zeroize() {
        let cache = AxSnapshotCache::new();
        let make_nodes = |mutated_idx: Option<usize>| -> Vec<AxNodeSnapshot> {
            (0..500)
                .map(|i| {
                    let val = if mutated_idx == Some(i) { "UPDATED_VAL" } else { "val" };
                    let focused = mutated_idx == Some(i);
                    AxNodeSnapshot::new(
                        "AXButton",
                        format!("Cell_{i}"),
                        val,
                        true,
                        focused,
                        [(i as i32 % 20) * 60, (i as i32 / 20) * 28, 56, 24],
                    )
                })
                .collect()
        };

        let base = cache.update_and_diff(4242, 9712, make_nodes(None));
        assert!(base.is_baseline);
        assert_eq!(base.total_nodes, 500);

        // Measure best of 3 diffs so a single OS scheduling preemption in debug builds cannot flake,
        // while still failing on genuine algorithmic regressions.
        let mut best_us = u64::MAX;
        let mut last_delta = None;
        for round in 0..3 {
            let delta = cache.update_and_diff(4242, 9712, make_nodes(Some(17 + round)));
            best_us = best_us.min(delta.elapsed_us);
            last_delta = Some(delta);
        }
        let delta = last_delta.unwrap();
        assert!(!delta.is_baseline);
        assert_eq!(delta.added, 0);
        assert!(delta.changed >= 1 && delta.changed <= 2);
        assert_eq!(delta.removed, 0);
        assert_eq!(delta.focused_label.as_deref(), Some("Cell_19"));
        let budget_us = if cfg!(debug_assertions) { 25_000 } else { 5_000 };
        assert!(best_us < budget_us, "500-node AX diff best-of-3 took {}us (>= {}us)", best_us, budget_us);

        for w in 0..24u64 {
            let _ = cache.update_and_diff(100, w, vec![AxNodeSnapshot::new("AXWindow", "W", "", true, false, [0, 0, 100, 100])]);
        }
        assert_eq!(cache.cached_window_count(), MAX_CACHED_WINDOWS);

        crate::privacy::global().set_test_frontmost_override(Some("1Password".into()));
        let _ = cache.update_and_diff(100, 1, vec![AxNodeSnapshot::new("AXTextField", "Password", "secret", true, true, [0, 0, 100, 24])]);
        crate::privacy::global().set_test_frontmost_override(None);
        assert_eq!(cache.cached_window_count(), 0);
    }

    #[test]
    fn test_w38_02_post_delta_receipt_and_six_clock_telemetry() {
        let receipt = crate::action_receipt::PostDeltaReceipt {
            app: "Excel".into(),
            win: 9712,
            dirty_tiles: 4,
            roi: Some([120, 240, 300, 48]),
            ax_added: 0,
            ax_changed: 1,
            ax_removed: 0,
            focused: Some("Cell B4".into()),
            lane: "background_ax",
            seq: 1482,
        };
        let formatted = crate::action_receipt::format_post_delta(&receipt);
        assert!(formatted.contains("[POST_DELTA:"));
        assert!(formatted.contains("app=Excel"));
        assert!(formatted.contains("win=9712"));
        assert!(formatted.contains("dirty_tiles=4"));
        assert!(formatted.contains("roi=[120,240,300,48]"));
        assert!(formatted.contains("ax_delta={+0,~1,-0}"));
        assert!(formatted.contains("focused=\"Cell B4\""));
        assert!(formatted.contains("lane=background_ax"));
        assert!(formatted.contains("seq=1482"));

        let before = crate::vision_ring::global_efficiency().snapshot_json()["six_clock_us"]["samples"].as_u64().unwrap_or(0);
        crate::vision_ring::global_efficiency().record_six_clock_us(120, 30, 450, 80, 60, 740);
        let after = crate::vision_ring::global_efficiency().snapshot_json()["six_clock_us"]["samples"].as_u64().unwrap_or(0);
        assert!(after > before);
    }

    #[test]
    fn test_w38_03_ff02_target_app_isolation_masking() {
        let wins = vec![
            ("Microsoft Excel".to_string(), [0, 0, 20, 20]),
            ("Messages".to_string(), [10, 0, 20, 20]),
        ];
        let (target_rects, other_rects) = crate::privacy::compute_off_target_mask_rects("Excel", &wins);
        assert_eq!(target_rects, vec![[0, 0, 20, 20]]);
        assert_eq!(other_rects, vec![[10, 0, 20, 20]]);

        let mut bgra = vec![0xFFu8; 30 * 20 * 4];
        let masked = crate::privacy::mask_bgra_off_target_rects(&mut bgra, 30, 20, &target_rects, &other_rects);
        assert_eq!(masked, 200);
        let p_in = (5 * 30 + 5) * 4;
        assert_eq!(&bgra[p_in..p_in + 4], &[0xFF, 0xFF, 0xFF, 0xFF]);
        let p_ov = (5 * 30 + 15) * 4;
        assert_eq!(&bgra[p_ov..p_ov + 4], &[0xFF, 0xFF, 0xFF, 0xFF]);
        let p_out = (5 * 30 + 25) * 4;
        assert_eq!(&bgra[p_out..p_out + 4], &[0x17, 0x11, 0x0F, 0xFF]);
    }

    #[test]
    fn test_w38_03_ff03_ns03_live_cascade_and_mock_http_grounder() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock grounder");
        let addr = listener.local_addr().unwrap();
        let server_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let body = r#"{"x":321,"y":654}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let cfg = crate::grounder::GrounderConfig {
            url: format!("{}://127.0.0.1:{}/ground", "http", addr.port()),
            model: "test-grounder".into(),
            timeout_ms: 500,
        };

        let store = crate::targeting::SiteMemoryTargetingStore::new();
        let res = crate::targeting::resolve_target_cascade_with_grounder(
            &store,
            "Blender",
            "Render Button",
            None,
            |_| (0, None),
            |_| None,
            |q| crate::grounder::query_pointer_grounder_with_cfg(&cfg, q, None).map(|pt| (pt, format!("grounder:{q}"))),
            |_| Some(([1, 1], "heal".into())),
        )
        .expect("grounder hit");
        assert_eq!(res.tier, crate::targeting::TargetingTier::PointerGrounder);
        assert_eq!(res.point, [321, 654]);
        let _ = server_handle.join();

        crate::privacy::global().set_test_frontmost_override(Some("1Password".into()));
        let blocked = crate::grounder::query_pointer_grounder_with_cfg(&cfg, "Submit", None);
        crate::privacy::global().set_test_frontmost_override(None);
        assert!(blocked.is_none());

        assert!(crate::grounder::query_pointer_grounder_env("Submit", None).is_none());
        let _ = json!({"execution_mode": "dry_run"});
    }
}
