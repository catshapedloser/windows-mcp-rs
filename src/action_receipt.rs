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
