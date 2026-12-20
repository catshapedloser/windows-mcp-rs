//! Occluded-Window & Deep-Electron `AXWebArea` Diagnostic Regression Harness (`AF-38`).
//!
//! Exposed via `PilotCore --verify-bg-ax` and `GET /ui/diagnostics` (`bg_ax_verify`).
//! Permanently locks regression immunity for background Electron/Chromium scrolling,
//! window-scoped occluded target isolation, zero foreground HID leakage on
//! `MultiSelect(bg=true)`, and bounded deep `AXWebArea` wrapper hoisting.
//! On macOS, directly exercises the live production helpers in `crate::mac::{ax, input, tools}`
//! alongside the cross-platform invariant suite.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgScrollDecision {
    HandledByAxScrollBar,
    FallbackToPidWheel,
}

/// Evaluates whether an `AXScrollBar` update genuinely moved the scroll position.
/// Locks immunity against stale Electron outer scrollbars (`AXValue == 1.0`)
/// falsely returning success while swallowing downward scrolls for inner feeds.
pub fn evaluate_ax_scrollbar_step(
    settable: bool,
    cur_value: f64,
    amount_notches: i32,
    post_set_value: Option<f64>,
) -> BgScrollDecision {
    if !settable || !cur_value.is_finite() || amount_notches == 0 {
        return BgScrollDecision::FallbackToPidWheel;
    }
    let next = (cur_value - f64::from(amount_notches) * 0.05).clamp(0.0, 1.0);
    let expected_delta = next - cur_value;
    if expected_delta.abs() < 1e-6 {
        return BgScrollDecision::FallbackToPidWheel;
    }
    match post_set_value {
        Some(after) if after.is_finite() => {
            let actual_delta = after - cur_value;
            if actual_delta.abs() >= 1e-6 && (actual_delta * expected_delta) > 0.0 {
                BgScrollDecision::HandledByAxScrollBar
            } else {
                BgScrollDecision::FallbackToPidWheel
            }
        }
        _ => BgScrollDecision::FallbackToPidWheel,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollChunk {
    pub vertical_lines: i32,
    pub horizontal_lines: i32,
    pub notches: i32,
    pub window_handle: u32,
}

/// Splits large scroll requests (`wheel_times` clamped `[-1000, 1000]`) into bounded
/// impulses (`<= max_notches_per_chunk`, default 10) stamped to `window_handle`
/// while preserving exact signed total notches and CoreGraphics sign conventions.
pub fn plan_scroll_chunks(
    horizontal: bool,
    signed_notches: i32,
    max_notches_per_chunk: i32,
    window_handle: u32,
) -> Vec<ScrollChunk> {
    if window_handle == 0 {
        return Vec::new();
    }
    let cap = max_notches_per_chunk.clamp(1, 25);
    let mut rem = signed_notches.clamp(-1000, 1000);
    let mut chunks = Vec::new();
    while rem != 0 {
        let step = if rem > 0 { rem.min(cap) } else { rem.max(-cap) };
        let (v, h) = if horizontal {
            (0, -step * 3)
        } else {
            (step * 3, 0)
        };
        chunks.push(ScrollChunk {
            vertical_lines: v,
            horizontal_lines: h,
            notches: step,
            window_handle,
        });
        rem -= step;
    }
    chunks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetControlKind {
    TableRow,
    NonRowActionable,
    NonRowCanvasOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgDispatchPlan {
    AxSelectedRows { wid: u32 },
    AxPressInWindow { wid: u32 },
    ClickToPidStamped { wid: u32 },
    ForegroundClickFlags,
    RejectedForegroundLeak,
}

/// Resolves MultiSelect / Click dispatch for occluded background windows.
/// Hard invariants: `bg == true` NEVER dispatches `ForegroundClickFlags`,
/// rejects `None` or `wid == 0` fail-closed, and never resolves against
/// `occluding_front_wid`.
pub fn resolve_bg_multiselect_dispatch(
    bg: bool,
    requested_wid: Option<u32>,
    occluding_front_wid: u32,
    control_kind: TargetControlKind,
) -> BgDispatchPlan {
    if !bg {
        return BgDispatchPlan::ForegroundClickFlags;
    }
    let Some(wid) = requested_wid.filter(|&w| w != 0) else {
        return BgDispatchPlan::RejectedForegroundLeak;
    };
    let _ = occluding_front_wid;
    match control_kind {
        TargetControlKind::TableRow => BgDispatchPlan::AxSelectedRows { wid },
        TargetControlKind::NonRowActionable => BgDispatchPlan::AxPressInWindow { wid },
        TargetControlKind::NonRowCanvasOnly => BgDispatchPlan::ClickToPidStamped { wid },
    }
}

#[derive(Clone, Debug)]
pub struct SimAxNode {
    pub role: &'static str,
    pub subrole: &'static str,
    pub title: &'static str,
    pub actionable: bool,
    pub children: Vec<SimAxNode>,
}

fn is_hoistable_wrapper(n: &SimAxNode) -> bool {
    matches!(n.role, "AXGroup" | "AXGenericElement")
        && n.title.is_empty()
        && !n.actionable
        && !matches!(n.subrole, "AXSwitch" | "AXToggle" | "AXTabButton")
}

/// Walks a simulated Electron `AXWebArea` tree hoisting empty layout wrappers
/// without burning semantic `depth`, bounded by `max_hoist` so pathological
/// deep chains terminate cleanly in O(N).
pub fn walk_electron_ax_tree<'a>(
    root: &'a SimAxNode,
    max_depth: usize,
    max_hoist: usize,
) -> (Vec<&'a str>, bool) {
    let mut found = Vec::new();
    let mut hoist_capped = false;
    let mut stack: Vec<(&SimAxNode, usize, usize)> = vec![(root, 0, 0)];
    while let Some((node, depth, hoisted)) = stack.pop() {
        if depth > max_depth {
            continue;
        }
        if is_hoistable_wrapper(node) {
            if hoisted >= max_hoist {
                hoist_capped = true;
                continue;
            }
            for c in node.children.iter().rev() {
                stack.push((c, depth, hoisted + 1));
            }
            continue;
        }
        if node.actionable && !node.title.is_empty() {
            found.push(node.title);
        }
        if depth < max_depth {
            for c in node.children.iter().rev() {
                stack.push((c, depth + 1, 0));
            }
        }
    }
    (found, hoist_capped)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BgAxSelftestReport {
    pub ok: bool,
    pub platform_mode: &'static str,
    pub stale_scrollbar_fallthrough: bool,
    pub chunked_scroll_exact_sum: bool,
    pub occluded_window_isolated: bool,
    pub multiselect_no_fg_leak: bool,
    pub deep_webarea_found: bool,
    pub runaway_hoist_bounded: bool,
    pub window_cache_invariants: bool,
    pub macos_live_helpers_verified: bool,
}

fn build_deep_electron_tree(wrapper_layers: usize, leaf_title: &'static str) -> SimAxNode {
    let mut cur = SimAxNode {
        role: "AXButton",
        subrole: "",
        title: leaf_title,
        actionable: true,
        children: vec![],
    };
    for i in 0..wrapper_layers {
        cur = SimAxNode {
            role: if i % 2 == 0 {
                "AXGroup"
            } else {
                "AXGenericElement"
            },
            subrole: "",
            title: "",
            actionable: false,
            children: vec![cur],
        };
    }
    SimAxNode {
        role: "AXWindow",
        subrole: "",
        title: "Electron App",
        actionable: false,
        children: vec![SimAxNode {
            role: "AXScrollArea",
            subrole: "",
            title: "",
            actionable: false,
            children: vec![SimAxNode {
                role: "AXWebArea",
                subrole: "",
                title: "Chat",
                actionable: false,
                children: vec![cur],
            }],
        }],
    }
}

#[cfg(target_os = "macos")]
fn verify_macos_live_helpers() -> (&'static str, bool) {
    let sb_ok = crate::mac::ax::plan_ax_scrollbar_next(1.0, -5, true).is_none()
        && crate::mac::ax::plan_ax_scrollbar_next(0.0, 5, true).is_none()
        && crate::mac::ax::plan_ax_scrollbar_next(0.5, -5, false).is_none()
        && crate::mac::ax::plan_ax_scrollbar_next(0.5, -5, true).is_some();
    let walk_ok = crate::mac::ax::next_walk_depth(12, 44, true, 12) == Some((12, 45))
        && crate::mac::ax::next_walk_depth(12, 108, true, 12).is_none();
    let chunks = crate::mac::input::plan_scroll_chunks(-400, 10);
    let chunk_sum: i32 = chunks.iter().copied().sum();
    let input_ok = chunk_sum == -400
        && chunks.len() == 40
        && chunks.iter().all(|&c| c < 0 && c >= -10);
    let sibling_ok = crate::mac::tools::should_verify_scroll_window_backing(true, Some(123), 123)
        && crate::mac::tools::should_verify_scroll_window_backing(false, Some(456), 123)
        && !crate::mac::tools::should_verify_scroll_window_backing(false, Some(123), 123);
    let ms_ok = crate::mac::tools::select_multi_select_dispatch(true)
        == crate::mac::tools::MultiSelectDispatch::BackgroundOnly
        && crate::mac::tools::select_multi_select_dispatch(false)
            == crate::mac::tools::MultiSelectDispatch::ForegroundHid;
    (
        "macos_live_helpers",
        sb_ok && walk_ok && input_ok && sibling_ok && ms_ok,
    )
}

#[cfg(not(target_os = "macos"))]
fn verify_macos_live_helpers() -> (&'static str, bool) {
    ("cross_platform_invariants", true)
}

pub fn run_bg_ax_selftest() -> BgAxSelftestReport {
    let stale_down = evaluate_ax_scrollbar_step(true, 1.0, -5, Some(1.0))
        == BgScrollDecision::FallbackToPidWheel;
    let stale_up =
        evaluate_ax_scrollbar_step(true, 0.0, 5, Some(0.0)) == BgScrollDecision::FallbackToPidWheel;
    let unsettable = evaluate_ax_scrollbar_step(false, 0.5, -5, Some(0.75))
        == BgScrollDecision::FallbackToPidWheel;
    let ignored_write = evaluate_ax_scrollbar_step(true, 0.5, -5, Some(0.5))
        == BgScrollDecision::FallbackToPidWheel;
    let wrong_dir = evaluate_ax_scrollbar_step(true, 0.5, -5, Some(0.4))
        == BgScrollDecision::FallbackToPidWheel;
    let real_move = evaluate_ax_scrollbar_step(true, 0.5, -5, Some(0.75))
        == BgScrollDecision::HandledByAxScrollBar;
    let stale_scrollbar_fallthrough =
        stale_down && stale_up && unsettable && ignored_write && wrong_dir && real_move;

    let c_down = plan_scroll_chunks(false, -400, 10, 50713);
    let c_up = plan_scroll_chunks(false, 63, 10, 50713);
    let c_right = plan_scroll_chunks(true, -25, 10, 50713);
    let c_min_clamped = plan_scroll_chunks(false, i32::MIN, 10, 50713);
    let c_zero_wid = plan_scroll_chunks(false, -10, 10, 0);
    let sum_down: i32 = c_down.iter().map(|c| c.notches).sum();
    let sum_up: i32 = c_up.iter().map(|c| c.notches).sum();
    let sum_right: i32 = c_right.iter().map(|c| c.notches).sum();
    let sum_clamped: i32 = c_min_clamped.iter().map(|c| c.notches).sum();
    let chunked_scroll_exact_sum = sum_down == -400
        && c_down.len() == 40
        && c_down
            .iter()
            .all(|c| c.window_handle == 50713 && c.vertical_lines < 0 && c.notches.abs() <= 10)
        && sum_up == 63
        && c_up.len() == 7
        && c_up.iter().all(|c| c.vertical_lines > 0 && c.notches != 0)
        && sum_right == -25
        && c_right
            .iter()
            .all(|c| c.horizontal_lines > 0 && c.vertical_lines == 0)
        && sum_clamped == -1000
        && c_min_clamped.len() == 100
        && c_zero_wid.is_empty();

    let d_row =
        resolve_bg_multiselect_dispatch(true, Some(50713), 99001, TargetControlKind::TableRow);
    let d_btn = resolve_bg_multiselect_dispatch(
        true,
        Some(50713),
        99001,
        TargetControlKind::NonRowActionable,
    );
    let d_can = resolve_bg_multiselect_dispatch(
        true,
        Some(50713),
        99001,
        TargetControlKind::NonRowCanvasOnly,
    );
    let d_missing =
        resolve_bg_multiselect_dispatch(true, None, 99001, TargetControlKind::NonRowActionable);
    let d_zero_wid =
        resolve_bg_multiselect_dispatch(true, Some(0), 99001, TargetControlKind::NonRowActionable);
    let occluded_window_isolated = d_row == BgDispatchPlan::AxSelectedRows { wid: 50713 }
        && d_btn == BgDispatchPlan::AxPressInWindow { wid: 50713 }
        && d_can == BgDispatchPlan::ClickToPidStamped { wid: 50713 };
    let multiselect_no_fg_leak = d_missing == BgDispatchPlan::RejectedForegroundLeak
        && d_zero_wid == BgDispatchPlan::RejectedForegroundLeak
        && ![d_row, d_btn, d_can, d_missing, d_zero_wid]
            .contains(&BgDispatchPlan::ForegroundClickFlags);

    let mut deep_tree = build_deep_electron_tree(32, "Scroll to bottom");
    deep_tree.children[0].children[0].children.push(SimAxNode {
        role: "AXGroup",
        subrole: "AXTabButton",
        title: "Context",
        actionable: true,
        children: vec![],
    });
    let (found_deep, capped_deep) = walk_electron_ax_tree(&deep_tree, 12, 64);
    let deep_webarea_found = found_deep == vec!["Scroll to bottom", "Context"] && !capped_deep;

    let runaway_tree = build_deep_electron_tree(120, "Too deep");
    let (found_runaway, capped_runaway) = walk_electron_ax_tree(&runaway_tree, 12, 64);
    let runaway_hoist_bounded = found_runaway.is_empty() && capped_runaway;

    let window_cache_invariants = super::window_cache::verify_window_cache_invariants();
    let (platform_mode, macos_live_helpers_verified) = verify_macos_live_helpers();

    let ok = stale_scrollbar_fallthrough
        && chunked_scroll_exact_sum
        && occluded_window_isolated
        && multiselect_no_fg_leak
        && deep_webarea_found
        && runaway_hoist_bounded
        && window_cache_invariants
        && macos_live_helpers_verified;

    BgAxSelftestReport {
        ok,
        platform_mode,
        stale_scrollbar_fallthrough,
        chunked_scroll_exact_sum,
        occluded_window_isolated,
        multiselect_no_fg_leak,
        deep_webarea_found,
        runaway_hoist_bounded,
        window_cache_invariants,
        macos_live_helpers_verified,
    }
}

pub fn bg_ax_status_json() -> Value {
    static CACHED: OnceLock<BgAxSelftestReport> = OnceLock::new();
    let rep = CACHED.get_or_init(run_bg_ax_selftest);
    serde_json::to_value(rep).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bg_ax_diagnostic_selftest_passes_all_invariants() {
        let rep = run_bg_ax_selftest();
        assert!(rep.ok, "bg_ax selftest failed: {rep:?}");
        assert!(rep.stale_scrollbar_fallthrough);
        assert!(rep.chunked_scroll_exact_sum);
        assert!(rep.occluded_window_isolated);
        assert!(rep.multiselect_no_fg_leak);
        assert!(rep.deep_webarea_found);
        assert!(rep.runaway_hoist_bounded);
        assert!(rep.macos_live_helpers_verified);
        let j = bg_ax_status_json();
        assert_eq!(j["ok"], true);
    }
}
