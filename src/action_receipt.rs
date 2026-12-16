//! Platform-neutral inline post-action delta receipts (`[W15-03]`).
//!
//! Computes compact `<= 140`-char receipts (`[verified: sig Nms | seq=S dirty=K/256 bbox=(x,y,w,h) text="..."]`)
//! across macOS, Windows, and Linux so the LLM gets immediate post-action confirmation in ~25 tokens
//! instead of paying for a follow-up full-screen screenshot.

use crate::vision_ring::{dirty_tile_mask_logical_bbox, tile_mask_count, VisionRing};

/// Hard character ceiling for formatted delta receipts (~25-30 tokens max).
pub const MAX_RECEIPT_CHARS: usize = 140;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionDeltaReceipt {
    pub sig: &'static str,
    pub ms: u64,
    pub seq: u64,
    pub dirty_tiles: u32,
    pub dirty_bbox: Option<[i32; 4]>,
    pub text_snippet: Option<String>,
}

/// Formats an `ActionDeltaReceipt` strictly within `MAX_RECEIPT_CHARS` (140 chars).
pub fn format_delta_receipt(r: &ActionDeltaReceipt) -> String {
    let mut base = format!("{} {}ms", r.sig, r.ms);
    if r.seq > 0 {
        base.push_str(&format!(" | seq={} dirty={}/256", r.seq, r.dirty_tiles));
        if let Some([x, y, w, h]) = r.dirty_bbox {
            let bbox_part = format!(" bbox=({x},{y},{w},{h})");
            if base.chars().count() + bbox_part.chars().count() + 13 <= MAX_RECEIPT_CHARS {
                base.push_str(&bbox_part);
            }
        }
        if let Some(ref txt) = r.text_snippet {
            let clean: String = txt
                .trim()
                .replace(['\r', '\n'], " ")
                .replace('"', "'");
            if !clean.is_empty() {
                // Overhead in chars: ` [verified: ` (12) + `]` (1) + ` text=""` (8) = 21
                let overhead = 12 + base.chars().count() + 8 + 1;
                if overhead + 4 <= MAX_RECEIPT_CHARS {
                    let avail = MAX_RECEIPT_CHARS - overhead;
                    let clipped: String = clean.chars().take(avail).collect();
                    if !clipped.is_empty() {
                        base.push_str(&format!(" text=\"{clipped}\""));
                    }
                }
            }
        }
    }
    let out = format!(" [verified: {base}]");
    if out.chars().count() <= MAX_RECEIPT_CHARS {
        out
    } else {
        let mut s: String = out.chars().take(MAX_RECEIPT_CHARS - 1).collect();
        s.push(']');
        s
    }
}

/// Collects a platform-neutral `ActionDeltaReceipt` from `VisionRing` using a caller-supplied
/// backing-scale resolver and optional text extractor (fresh OCR cache or `< 25ms` micro-OCR).
pub fn collect_vision_receipt_with<S, T>(
    ring: &VisionRing,
    since_seq: u64,
    sig: &'static str,
    ms: u64,
    scale_fn: S,
    text_fn: T,
) -> ActionDeltaReceipt
where
    S: FnOnce(i32, i32, u32) -> f64,
    T: FnOnce(u32, [i32; 4], f64) -> Option<String>,
{
    if let Some(meta) = ring.latest_meta() {
        let (seq, mask) = ring
            .accumulated_tile_mask_since(since_seq)
            .unwrap_or((meta.seq, [0u64; 4]));
        let dirty_tiles = tile_mask_count(&mask);
        let scale = scale_fn(meta.origin_x, meta.origin_y, meta.width).max(0.5);
        let dirty_bbox = if dirty_tiles > 0 {
            dirty_tile_mask_logical_bbox(
                &mask,
                meta.width,
                meta.height,
                meta.origin_x,
                meta.origin_y,
                scale,
            )
        } else {
            None
        };
        let text_snippet = dirty_bbox.and_then(|bb| text_fn(dirty_tiles, bb, scale));
        return ActionDeltaReceipt {
            sig,
            ms,
            seq,
            dirty_tiles,
            dirty_bbox,
            text_snippet,
        };
    }
    ActionDeltaReceipt {
        sig,
        ms,
        seq: 0,
        dirty_tiles: 0,
        dirty_bbox: None,
        text_snippet: None,
    }
}

/// Convenience helper for Windows/Linux action handlers where `VisionRing` frames are 1.0x logical.
#[allow(dead_code)]
pub fn collect_simple_vision_receipt(
    ring: &VisionRing,
    since_seq: u64,
    sig: &'static str,
    ms: u64,
) -> Option<String> {
    let r = collect_vision_receipt_with(ring, since_seq, sig, ms, |_, _, _| 1.0, |_, _, _| None);
    if r.seq > 0 {
        Some(format_delta_receipt(&r))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_w15_action_receipt_compact_token_budget() {
        let long_text = "Saved successfully! Your document 'Quarterly_Report_2026_Final_v3.pdf' was uploaded to Production Workspace and shared with 14 collaborators.";
        for sig in ["ax+vision", "vision", "win+vision", "linux+vision"] {
            let r = ActionDeltaReceipt {
                sig,
                ms: 18,
                seq: 123456,
                dirty_tiles: 9,
                dirty_bbox: Some([1240, 860, 320, 96]),
                text_snippet: Some(long_text.to_string()),
            };
            let formatted = format_delta_receipt(&r);
            assert!(
                formatted.chars().count() <= MAX_RECEIPT_CHARS,
                "receipt exceeded {} chars ({}): {}",
                MAX_RECEIPT_CHARS,
                formatted.chars().count(),
                formatted
            );
            assert!(formatted.starts_with(" [verified: "));
            assert!(formatted.ends_with(']'));
            assert!(formatted.contains("dirty=9/256"));
            assert!(formatted.contains("text=\"Saved"));
        }

        // Empty ring returns compact non-seq receipt
        let empty = ActionDeltaReceipt {
            sig: "ax",
            ms: 4,
            seq: 0,
            dirty_tiles: 0,
            dirty_bbox: None,
            text_snippet: None,
        };
        assert_eq!(format_delta_receipt(&empty), " [verified: ax 4ms]");
    }

    #[test]
    fn test_w17_action_receipt_utf8_char_budget_no_premature_clip() {
        let r = ActionDeltaReceipt {
            sig: "ax+vision",
            ms: 12,
            seq: 42,
            dirty_tiles: 3,
            dirty_bbox: Some([10, 20, 200, 40]),
            text_snippet: Some("Saved 日本語 — café ✓".to_string()),
        };
        let formatted = format_delta_receipt(&r);
        assert!(formatted.chars().count() <= MAX_RECEIPT_CHARS);
        assert!(
            formatted.contains("Saved 日本語 — café ✓"),
            "UTF-8 snippet should not be prematurely clipped: {formatted}"
        );
    }
}


/// `[W38-02]` Compact zero-roundtrip post-action delta receipt (`[POST_DELTA: ...]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostDeltaReceipt {
    pub app: String,
    pub win: u64,
    pub dirty_tiles: u32,
    pub roi: Option<[i32; 4]>,
    pub ax_added: usize,
    pub ax_changed: usize,
    pub ax_removed: usize,
    pub focused: Option<String>,
    pub lane: &'static str,
    pub seq: u64,
}

/// `[W40-01]` Canonical failure marker emitted when a mutating action produces zero visual and AX delta
/// even after local auto-recovery.
pub const NO_EFFECT_MARKER: &str = "[FAILED: no_effect";

impl PostDeltaReceipt {
    /// Returns `true` when either VisionRing tiles or live AX state mutated after the action.
    #[inline]
    pub fn has_effect(&self) -> bool {
        self.dirty_tiles > 0 || self.ax_added > 0 || self.ax_changed > 0 || self.ax_removed > 0
    }
}

/// `[W40-01]` Formats an explicit no-effect failure tag so callers/Batch never report false success.
pub fn format_no_effect_failure(r: &PostDeltaReceipt) -> String {
    format!(
        "[FAILED: no_effect — dirty_tiles={}, ax_delta={{+{},~{},-{}}}]",
        r.dirty_tiles, r.ax_added, r.ax_changed, r.ax_removed
    )
}

/// `[W40-01]` Returns `true` if a tool output contains a no-effect failure marker.
#[inline]
pub fn is_no_effect_output(text: &str) -> bool {
    text.contains(NO_EFFECT_MARKER)
}

/// `[W38-02]` Formats a compact 1-line `[POST_DELTA: ...]` receipt for zero-roundtrip perception.
pub fn format_post_delta(r: &PostDeltaReceipt) -> String {
    let app = if r.app.trim().is_empty() {
        "desktop"
    } else {
        r.app.trim()
    };
    let mut parts = vec![
        format!("app={app}"),
        format!("win={}", r.win),
        format!("dirty_tiles={}", r.dirty_tiles),
    ];
    if let Some([x, y, w, h]) = r.roi {
        parts.push(format!("roi=[{x},{y},{w},{h}]"));
    }
    parts.push(format!(
        "ax_delta={{+{},~{},-{}}}",
        r.ax_added, r.ax_changed, r.ax_removed
    ));
    if let Some(ref f) = r.focused {
        let scrubbed = crate::privacy::PrivacyGuard::scrub_audit_text(f);
        let clean = scrubbed.trim().replace(['\r', '\n'], " ").replace('"', "'");
        if !clean.is_empty() {
            let clipped: String = clean.chars().take(48).collect();
            parts.push(format!("focused=\"{clipped}\""));
        }
    }
    parts.push(format!("lane={}", r.lane));
    parts.push(format!("seq={}", r.seq));
    format!("\n[POST_DELTA: {}]", parts.join(" "))
}

/// `[W38-02]` Waits up to `max_wait_ms` (<= 35ms) for `VisionRing` frame advance past `since_seq`
/// and combines `VisionRing` tile delta with an incremental `AxDiffResult`.
pub fn collect_post_delta_receipt(
    ring: &VisionRing,
    since_seq: u64,
    max_wait_ms: u64,
    app: impl Into<String>,
    win: u64,
    ax_diff: Option<&crate::ax_diff::AxDiffResult>,
    lane: &'static str,
    scale: f64,
) -> PostDeltaReceipt {
    let clamped_wait = max_wait_ms.min(35);
    if since_seq > 0 && clamped_wait > 0 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(clamped_wait);
        while std::time::Instant::now() < deadline {
            if let Some(m) = ring.latest_meta() {
                if m.seq > since_seq {
                    break;
                }
            } else {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }
    let (seq, dirty_tiles, roi) = if let Some(meta) = ring.latest_meta() {
        let (s, mask) = ring
            .accumulated_tile_mask_since(since_seq)
            .unwrap_or((meta.seq, [0u64; 4]));
        let dt = tile_mask_count(&mask);
        let eff_scale = if meta.scale > 0.0 {
            meta.scale.max(0.5)
        } else {
            scale.max(0.5)
        };
        let bbox = if dt > 0 {
            dirty_tile_mask_logical_bbox(
                &mask,
                meta.width,
                meta.height,
                meta.origin_x,
                meta.origin_y,
                eff_scale,
            )
        } else {
            None
        };
        (s, dt, bbox)
    } else {
        (since_seq, 0, None)
    };
    let (ax_added, ax_changed, ax_removed, focused) = match ax_diff {
        Some(d) => (d.added, d.changed, d.removed, d.focused_label.clone()),
        None => (0, 0, 0, None),
    };
    PostDeltaReceipt {
        app: app.into(),
        win,
        dirty_tiles,
        roi,
        ax_added,
        ax_changed,
        ax_removed,
        focused,
        lane,
        seq,
    }
}


// ------------------------------------------------------------------ Wave 39 [W39-02]: Monotonic 8-Stage StageTrace

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);

/// `[W39-02]` Monotonic per-stage trace across all 8 execution stages with one `trace_id`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct StageTrace {
    pub trace_id: String,
    pub tool: String,
    pub arrival_us: u64,
    pub queue_us: u64,
    pub ax_lookup_us: u64,
    pub dispatch_us: u64,
    pub settle_us: u64,
    pub verify_us: u64,
    pub capture_us: u64,
    pub serialize_us: u64,
    pub total_us: u64,
}

pub struct StageTracer {
    pub trace_id: String,
    tool: String,
    t0: Instant,
    arrival_us: u64,
    queue_us: u64,
    ax_lookup_us: u64,
    dispatch_us: u64,
    settle_us: u64,
    verify_us: u64,
    capture_us: u64,
    serialize_us: u64,
}

impl StageTracer {
    pub fn start(tool: &str) -> Self {
        let seq = NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            trace_id: format!("tr-{seq:06}"),
            tool: tool.to_string(),
            t0: Instant::now(),
            arrival_us: 0,
            queue_us: 0,
            ax_lookup_us: 0,
            dispatch_us: 0,
            settle_us: 0,
            verify_us: 0,
            capture_us: 0,
            serialize_us: 0,
        }
    }

    pub fn mark_queue(&mut self) { self.queue_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_ax_lookup(&mut self) { self.ax_lookup_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_dispatch(&mut self) { self.dispatch_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_settle(&mut self) { self.settle_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_verify(&mut self) { self.verify_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_capture(&mut self) { self.capture_us = self.t0.elapsed().as_micros() as u64; }
    pub fn mark_serialize(&mut self) { self.serialize_us = self.t0.elapsed().as_micros() as u64; }

    pub fn finish(mut self) -> StageTrace {
        let total_us = self.t0.elapsed().as_micros() as u64;
        if self.queue_us == 0 { self.queue_us = self.arrival_us; }
        if self.ax_lookup_us < self.queue_us { self.ax_lookup_us = self.queue_us; }
        if self.dispatch_us < self.ax_lookup_us { self.dispatch_us = self.ax_lookup_us; }
        if self.settle_us < self.dispatch_us { self.settle_us = self.dispatch_us; }
        if self.verify_us < self.settle_us { self.verify_us = self.settle_us; }
        if self.capture_us < self.verify_us { self.capture_us = self.verify_us; }
        if self.serialize_us < self.capture_us { self.serialize_us = total_us; }
        let trace = StageTrace {
            trace_id: self.trace_id,
            tool: self.tool,
            arrival_us: self.arrival_us,
            queue_us: self.queue_us,
            ax_lookup_us: self.ax_lookup_us,
            dispatch_us: self.dispatch_us,
            settle_us: self.settle_us,
            verify_us: self.verify_us,
            capture_us: self.capture_us,
            serialize_us: self.serialize_us,
            total_us,
        };
        record_stage_trace(trace.clone());
        trace
    }
}

static STAGE_TRACE_RING: OnceLock<Mutex<VecDeque<StageTrace>>> = OnceLock::new();

pub fn record_stage_trace(t: StageTrace) {
    let q = STAGE_TRACE_RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(64)));
    if let Ok(mut g) = q.lock() {
        if g.len() >= 64 {
            g.pop_front();
        }
        g.push_back(t);
    }
}

pub fn recent_stage_traces(limit: usize) -> Vec<StageTrace> {
    let q = STAGE_TRACE_RING.get_or_init(|| Mutex::new(VecDeque::with_capacity(64)));
    if let Ok(g) = q.lock() {
        g.iter().rev().take(limit).cloned().collect()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod w39_stage_trace_tests {
    use super::*;

    #[test]
    fn test_w39_01_stage_trace_monotonic_and_ring_buffer() {
        let mut tr = StageTracer::start("Click");
        tr.mark_queue();
        tr.mark_ax_lookup();
        tr.mark_dispatch();
        tr.mark_settle();
        tr.mark_verify();
        tr.mark_capture();
        tr.mark_serialize();
        let done = tr.finish();
        assert!(done.trace_id.starts_with("tr-"));
        assert_eq!(done.tool, "Click");
        assert!(done.arrival_us <= done.queue_us);
        assert!(done.queue_us <= done.ax_lookup_us);
        assert!(done.ax_lookup_us <= done.dispatch_us);
        assert!(done.dispatch_us <= done.settle_us);
        assert!(done.settle_us <= done.verify_us);
        assert!(done.verify_us <= done.capture_us);
        assert!(done.capture_us <= done.serialize_us);
        assert!(done.serialize_us <= done.total_us);
        let recent = recent_stage_traces(8);
        assert!(recent.iter().any(|x| x.trace_id == done.trace_id));
    }
}
