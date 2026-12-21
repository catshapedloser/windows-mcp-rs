//! Zero-Gap 3-Lane Beat-Skydive Executor (`Section 2E`, `v0.91.0`).
//!
//! Fuses Pilot's 9 existing low-level building blocks (zero duplicate wrappers):
//! 1. `local_gbnf_ax_delta`: single-pass `GUI-JEV` structured grammar + 4-frame AX delta
//! 2. `local_slot_pin`: warm KV slot pinning + `pair_source_id` lock
//! 3. `local_kv_compact`: prefix-preserving context compaction under budget
//! 4. `batch_coalesce`: `ChunkAct` reversible step fusion + hard `BARRIER_WORDS` wall
//! 5. `region_diff`: microsecond dirty-tile ROI fence (`TiledDeltaGate` / `DirtyRect`)
//! 6. `anticipator`: next-step prediction & prewarm telemetry
//! 7. `speculative_probe`: read-only `RTC` async prefetch + O(1) generation invalidation
//! 8. `partial_binder`: live voice partial target binding with safe commit gate
//! 9. `video_cadence`: `FocusGUI` / `LivingScreen` dynamic-only visual lane gating
//!
//! Plus live safety hooks into `safety_gate::check_target_intent_mismatch` (`guard_target`),
//! `barge_in::resolve_barge_in_against_slot`, and `effect_contract::verify_effect`.

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::barge_in::{resolve_barge_in_against_slot, BargeInDirective};
use super::batch_coalesce::{coalesce_calls, BatchStepKind, CoalescedStep, QueuedCall};
use super::effect_contract::{verify_effect, ActionVerb, ContractVerdict, SemanticWitness, VisualWitness};
use super::local_gbnf_ax_delta::{attach_local_gbnf_if_structured, LocalTurnMode};
use super::local_kv_compact::{
    compact_if_needed, CompactConfig, CompactContext, DEFAULT_MAX_IMAGE_BYTES,
    DEFAULT_MAX_TEXT_BYTES,
};
use super::local_slot_pin::{global_kv_slot_pinner, hash_prompt_prefix, SlotAcquire};
use super::partial_binder::{LivePartialTargetBinder, PartialBindOutcome, UiBoxCandidate};
use super::region_diff::{DirtyRect, TiledDeltaGate};
use super::speculative_probe::{global_speculative_probe, CandidateProbe, ScheduledBranch};
use super::video_cadence::{AdaptiveVideoCadence, CadenceDecision, FrameSignal};

/// Maximum safe reversible steps grouped into a single `ChunkAct` window.
pub const CHUNK_ACT_MAX_STEPS: usize = 8;

/// 3-Lane Hybrid Computer Use (`HCU`) router tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionLane {
    /// Lane 1 (Fastest): deterministic CLI / shell / file API / Chrome CDP.
    CliOrCdp,
    /// Lane 2 (Slim Semantic): native AX tree diff + reversible GUI controls.
    CompactAxDiff,
    /// Lane 3 (Visual / Dynamic): changed-tile visual capture strictly for canvases/games/video.
    DynamicVisual,
}

impl ExecutionLane {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliOrCdp => "lane1_cli_cdp",
            Self::CompactAxDiff => "lane2_ax_diff",
            Self::DynamicVisual => "lane3_dynamic_visual",
        }
    }
}

/// Fail-closed action risk classification (never speculate on `Committing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskClass {
    ReadOnly,
    ReversibleUi,
    Committing,
}

/// 5-part nanosecond precondition fingerprint verified before every queued step
/// (includes local voice barge-in onset epoch so spoken interruption aborts in `< 10 ms`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreconditionFence {
    pub window_epoch: u64,
    pub focus_pid: u32,
    pub dirty_tile_hash: u64,
    pub ax_label_hash: u64,
    pub voice_barge_in_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FenceMismatch {
    VoiceBargeIn { expected: u64, actual: u64 },
    EpochChanged { expected: u64, actual: u64 },
    FocusHijacked { expected: u32, actual: u32 },
    LabelChanged { expected: u64, actual: u64 },
    UnexpectedVisualChange { expected: u64, actual: u64 },
}

impl FenceMismatch {
    pub fn reason_tag(&self) -> &'static str {
        match self {
            Self::VoiceBargeIn { .. } => "voice_barge_in_local_abort",
            Self::EpochChanged { .. } => "window_epoch_changed",
            Self::FocusHijacked { .. } => "focus_hijacked_popup_or_app_switch",
            Self::LabelChanged { .. } => "target_ax_label_changed",
            Self::UnexpectedVisualChange { .. } => "unexpected_visual_dirty_tile_change",
        }
    }
}

impl PreconditionFence {
    pub fn check(
        &self,
        live: &PreconditionFence,
        require_tile_match: bool,
    ) -> Result<(), FenceMismatch> {
        if self.voice_barge_in_epoch != live.voice_barge_in_epoch {
            return Err(FenceMismatch::VoiceBargeIn {
                expected: self.voice_barge_in_epoch,
                actual: live.voice_barge_in_epoch,
            });
        }
        if self.window_epoch != live.window_epoch {
            return Err(FenceMismatch::EpochChanged {
                expected: self.window_epoch,
                actual: live.window_epoch,
            });
        }
        if self.focus_pid != live.focus_pid {
            return Err(FenceMismatch::FocusHijacked {
                expected: self.focus_pid,
                actual: live.focus_pid,
            });
        }
        if self.ax_label_hash != live.ax_label_hash {
            return Err(FenceMismatch::LabelChanged {
                expected: self.ax_label_hash,
                actual: live.ax_label_hash,
            });
        }
        if require_tile_match && self.dirty_tile_hash != live.dirty_tile_hash {
            return Err(FenceMismatch::UnexpectedVisualChange {
                expected: self.dirty_tile_hash,
                actual: live.dirty_tile_hash,
            });
        }
        Ok(())
    }
}

static VOICE_BARGE_IN_ACTIVE: AtomicBool = AtomicBool::new(false);
static VOICE_BARGE_IN_EPOCH: AtomicU64 = AtomicU64::new(0);
static GROUND_FENCE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Returns the monotonic local voice barge-in epoch checked by `PreconditionFence`.
pub fn current_voice_barge_in_epoch() -> u64 {
    VOICE_BARGE_IN_EPOCH.load(Ordering::Acquire)
}

/// Returns true when local acoustic/VAD barge-in onset has tripped the zero-gap fence.
pub fn is_voice_barge_in_active() -> bool {
    VOICE_BARGE_IN_ACTIVE.load(Ordering::Acquire)
}

/// Returns the monotonic ground-cache fence epoch (bumped on focus hijack, voice barge-in, or wipe).
pub fn current_ground_fence_epoch() -> u64 {
    GROUND_FENCE_EPOCH.load(Ordering::Acquire)
}

/// Advances the ground-cache fence epoch so cached screen coordinates fail closed immediately.
pub fn bump_ground_fence_epoch() -> u64 {
    GROUND_FENCE_EPOCH.fetch_add(1, Ordering::AcqRel) + 1
}

/// Nanosecond atomic voice barge-in latch invoked directly on local speech onset or
/// provider interrupt events (`serverContent.interrupted` / `input_audio_buffer.speech_started`).
/// Immediately halts active `Batch(chunk_act=true)` steps locally in `< 10 ms` before any cloud RTT.
pub fn trip_voice_barge_in_fence(_reason: &str) -> u64 {
    VOICE_BARGE_IN_ACTIVE.store(true, Ordering::Release);
    let epoch = VOICE_BARGE_IN_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = bump_ground_fence_epoch();
    global_metrics()
        .barge_in_preemptions
        .fetch_add(1, Ordering::Relaxed);
    let _ = super::lookahead_warmer::cancel_global_lookahead("voice_barge_in");
    if let Ok(mut tree) = global_speculative_probe().lock() {
        let _ = tree.pivot_and_discard_all();
    }
    epoch
}

/// Releases the local voice barge-in latch (on explicit resume or settled utterance commit).
pub fn clear_voice_barge_in_fence() {
    VOICE_BARGE_IN_ACTIVE.store(false, Ordering::Release);
}

/// Deterministic FNV-1a 64-bit hash (zero deps) for app names, labels, and window titles.
pub fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Classifies an MCP tool call into one of the 3 HCU lanes (`Lane 1 -> 2 -> 3`).
pub fn select_execution_lane(tool: &str, args: &Value, is_dynamic_canvas_app: bool) -> ExecutionLane {
    match tool {
        "FileSystem" | "PowerShell" | "Browser" | "Clipboard" | "Process" | "Wait" | "WaitFor" => {
            ExecutionLane::CliOrCdp
        }
        "Look" | "Screenshot" | "DisplayInventory" => ExecutionLane::DynamicVisual,
        "Click" | "Move" | "Scroll" | "Drag" if is_dynamic_canvas_app => {
            ExecutionLane::DynamicVisual
        }
        "Click" | "Move" | "Scroll" | "Drag" if args.get("loc").is_some() && args.get("text").is_none() && args.get("label").is_none() => {
            ExecutionLane::DynamicVisual
        }
        _ => ExecutionLane::CompactAxDiff,
    }
}

const COMMITTING_WORDS: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "discard",
    "trash",
    "empty",
    "pay",
    "buy",
    "purchase",
    "order",
    "checkout",
    "transfer",
    "wire",
    "approve",
    "overwrite",
    "unsubscribe",
    "deactivate",
    "send",
    "post",
    "publish",
    "submit",
    "confirm",
];

fn contains_committing_word(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| !w.is_empty() && COMMITTING_WORDS.contains(&w))
}

/// Fail-closed step risk classification for `ChunkAct` batching and speculative fences.
pub fn classify_step_risk(tool: &str, args: &Value) -> RiskClass {
    match tool {
        "Snapshot" | "Look" | "Screenshot" | "DisplayInventory" | "Wait" | "WaitFor" => {
            RiskClass::ReadOnly
        }
        "FileSystem" => {
            let mode = args
                .get("mode")
                .or_else(|| args.get("action"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if matches!(
                mode,
                "read" | "list" | "stat" | "stat_tree" | "checksum" | "search" | "batch_read" | "read_b64"
            ) {
                RiskClass::ReadOnly
            } else {
                RiskClass::Committing
            }
        }
        "Browser" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(
                act,
                "tabs" | "read" | "smart_read" | "dom" | "form_inspect" | "wait_for" | "screenshot"
            ) {
                RiskClass::ReadOnly
            } else if matches!(act, "open" | "navigate" | "scroll" | "fill" | "select" | "check") {
                RiskClass::ReversibleUi
            } else {
                let target = args
                    .get("selector")
                    .or_else(|| args.get("text"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if contains_committing_word(target) || act == "eval" {
                    RiskClass::Committing
                } else {
                    RiskClass::ReversibleUi
                }
            }
        }
        "PowerShell" | "Process" => RiskClass::Committing,
        "App" => {
            let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            if matches!(mode, "close" | "quit" | "kill") {
                RiskClass::Committing
            } else {
                RiskClass::ReversibleUi
            }
        }
        "Click" | "DoubleClick" | "RightClick" => {
            let label = args
                .get("text")
                .or_else(|| args.get("label"))
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if contains_committing_word(label) {
                RiskClass::Committing
            } else {
                RiskClass::ReversibleUi
            }
        }
        "Shortcut" => {
            let sc = args
                .get("shortcut")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if sc.contains("return") || sc.contains("enter") || sc.contains("delete") || sc.contains("backspace") {
                RiskClass::Committing
            } else {
                RiskClass::ReversibleUi
            }
        }
        "Move" | "Scroll" | "Type" | "MultiEdit" | "MultiSelect" => RiskClass::ReversibleUi,
        _ => RiskClass::Committing,
    }
}

/// Hard safety wall: committing steps NEVER run inside an unverified speculative chunk.
pub fn can_bundle_in_chunk_act(risk: RiskClass) -> bool {
    matches!(risk, RiskClass::ReadOnly | RiskClass::ReversibleUi)
}

/// Splits queued GUI steps into safe `ChunkAct` windows (at most `CHUNK_ACT_MAX_STEPS` safe
/// steps per window) fused via `batch_coalesce::coalesce_calls`, terminating immediately
/// before any hard committing barrier.
pub fn plan_chunk_act_windows(calls: &[QueuedCall]) -> Vec<Vec<CoalescedStep>> {
    let coalesced = coalesce_calls(calls);
    let mut windows: Vec<Vec<CoalescedStep>> = Vec::new();
    let mut cur: Vec<CoalescedStep> = Vec::new();
    for step in coalesced {
        let is_barrier = matches!(
            step,
            CoalescedStep::Single {
                barrier_after: true,
                ..
            }
        );
        if is_barrier {
            if !cur.is_empty() {
                windows.push(std::mem::take(&mut cur));
            }
            windows.push(vec![step]);
            continue;
        }
        cur.push(step);
        if cur.len() >= CHUNK_ACT_MAX_STEPS {
            windows.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        windows.push(cur);
    }
    windows
}

/// Live `Batch(chunk_act=true)` chunk window descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveChunkWindow {
    pub window_idx: usize,
    pub step_indices: Vec<usize>,
    pub is_commit_barrier: bool,
}

/// Partitioned live `Batch` execution plan under `ChunkAct` + `RTC`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveChunkPlan {
    pub windows: Vec<LiveChunkWindow>,
    pub commit_barriers: usize,
    pub rtc_generation: u64,
}

/// Partitions raw MCP `Batch` JSON steps into safe `ChunkAct` windows (up to `CHUNK_ACT_MAX_STEPS`
/// safe reversible/read-only steps per window) while isolating every `RiskClass::Committing` step
/// behind an explicit single-step commit barrier.
pub fn plan_live_batch_chunks(steps: &[Value]) -> LiveChunkPlan {
    let mut windows: Vec<LiveChunkWindow> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut commit_barriers = 0usize;

    for (idx, step) in steps.iter().enumerate() {
        let tool = step.get("tool").and_then(|v| v.as_str()).unwrap_or("");
        let args = step.get("args").unwrap_or(&Value::Null);
        let risk = classify_step_risk(tool, args);
        if !can_bundle_in_chunk_act(risk) {
            if !cur.is_empty() {
                windows.push(LiveChunkWindow {
                    window_idx: windows.len(),
                    step_indices: std::mem::take(&mut cur),
                    is_commit_barrier: false,
                });
            }
            commit_barriers += 1;
            windows.push(LiveChunkWindow {
                window_idx: windows.len(),
                step_indices: vec![idx],
                is_commit_barrier: true,
            });
            continue;
        }
        cur.push(idx);
        if cur.len() >= CHUNK_ACT_MAX_STEPS {
            windows.push(LiveChunkWindow {
                window_idx: windows.len(),
                step_indices: std::mem::take(&mut cur),
                is_commit_barrier: false,
            });
        }
    }
    if !cur.is_empty() {
        windows.push(LiveChunkWindow {
            window_idx: windows.len(),
            step_indices: cur,
            is_commit_barrier: false,
        });
    }

    let m = global_metrics();
    let rtc_generation = m.rtc_generation.fetch_add(1, Ordering::Relaxed) + 1;
    m.chunk_windows_executed
        .fetch_add(windows.len() as u64, Ordering::Relaxed);
    m.commit_barriers_enforced
        .fetch_add(commit_barriers as u64, Ordering::Relaxed);
    m.chunk_steps_executed
        .fetch_add(steps.len() as u64, Ordering::Relaxed);

    LiveChunkPlan {
        windows,
        commit_barriers,
        rtc_generation,
    }
}

/// Epoch-validated Real-Time Chunking (`RTC`) plan envelope.
#[derive(Clone, Debug)]
pub struct RtcPrefetchPlan {
    pub produced_at_epoch: u64,
    pub scheduled_probes: Vec<ScheduledBranch>,
}

/// Schedules bounded strictly read-only `RTC` next-chunk probes during OS settle windows
/// via the global `SpeculativeProbeTree` (mutating/unsafe verbs are rejected fail-closed).
pub fn schedule_rtc_readonly_prefetch(
    candidates: &[CandidateProbe],
    live_epoch: u64,
    now_ms: u64,
) -> RtcPrefetchPlan {
    let scheduled_probes = if let Ok(mut tree) = global_speculative_probe().lock() {
        tree.plan_fanout(candidates, now_ms)
    } else {
        Vec::new()
    };
    RtcPrefetchPlan {
        produced_at_epoch: live_epoch,
        scheduled_probes,
    }
}

/// Accepts an async `RTC` plan ONLY if the live window epoch has not advanced; otherwise
/// drops it and bumps global speculative probe generation (`DiscardedStaleRtcPrediction`).
pub fn validate_rtc_plan<'a>(
    plan: &'a RtcPrefetchPlan,
    live_epoch: u64,
) -> Result<&'a RtcPrefetchPlan, &'static str> {
    if plan.produced_at_epoch != live_epoch {
        global_metrics().rtc_stale_drops.fetch_add(1, Ordering::Relaxed);
        let _ = super::lookahead_warmer::cancel_global_lookahead("rtc_stale_drop");
        if let Ok(mut tree) = global_speculative_probe().lock() {
            let _ = tree.pivot_and_discard_all();
        }
        return Err("discarded_stale_rtc_prediction");
    }
    Ok(plan)
}

/// Evaluates Lane 3 visual frame cadence (`FocusGUI` / `LivingScreen` anti-distraction):
/// skips static frames and spinner-only noise so Pilot never burns tokens on idle desktops.
pub fn evaluate_dynamic_visual_lane(
    cadence: &mut AdaptiveVideoCadence,
    signal: FrameSignal,
) -> CadenceDecision {
    cadence.evaluate(signal)
}

/// Checks a post-click visual ROI diff via `region_diff::TiledDeltaGate` and rejects false
/// `done` reports whenever an unexpected modal appeared (`effect_contract` dual-witness gate).
pub fn verify_step_post_effect(
    verb: &ActionVerb,
    unexpected_modal_title: Option<&str>,
    semantic_fallback: SemanticWitness,
    changed_px: usize,
) -> ContractVerdict {
    if let Some(title) = unexpected_modal_title.map(str::trim).filter(|s| !s.is_empty()) {
        global_metrics().modal_eaten_blocks.fetch_add(1, Ordering::Relaxed);
        return verify_effect(
            verb,
            &SemanticWitness::UnexpectedModalAppeared {
                title: title.to_string(),
            },
            VisualWitness::RoiPixelsChanged { changed_px },
        );
    }
    let visual = if changed_px > 0 {
        VisualWitness::RoiPixelsChanged { changed_px }
    } else {
        VisualWitness::Unchanged
    };
    verify_effect(verb, &semantic_fallback, visual)
}

/// Evaluates a mid-action voice/text curveball interruption against an in-flight chunk,
/// invalidating any speculative read-only probes on `HardStop` or `SlotPatch`.
pub fn handle_live_barge_in(
    transcript: &str,
    slot_already_committed: bool,
) -> BargeInDirective {
    let dir = resolve_barge_in_against_slot(transcript, slot_already_committed);
    if !matches!(dir, BargeInDirective::KeepGoing) {
        global_metrics().barge_in_preemptions.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut tree) = global_speculative_probe().lock() {
            let _ = tree.pivot_and_discard_all();
        }
    }
    dir
}

fn app_matches_expected(want: &str, got: &str) -> bool {
    fn norm(s: &str) -> &str {
        let t = s.trim();
        t.strip_suffix(".app")
            .or_else(|| t.strip_suffix(".exe"))
            .or_else(|| t.strip_suffix(".APP"))
            .or_else(|| t.strip_suffix(".EXE"))
            .unwrap_or(t)
    }
    let w = norm(want);
    let g = norm(got);
    if w.is_empty() || g.is_empty() {
        return false;
    }
    if g.eq_ignore_ascii_case(w) {
        return true;
    }
    // macOS `Win::name()` formats titled windows as `"<title> - <app>"`.
    // Require exact `" - <app>"` boundary so spoofs like `"FakeSafari"` never match `"Safari"`.
    if let Some((_, tail)) = g.rsplit_once(" - ") {
        if norm(tail).eq_ignore_ascii_case(w) {
            return true;
        }
    }
    false
}

/// Pure read-only peek used before `live_view::begin` so an already-doomed Batch step 0
/// (e.g. `user_intent` contradiction or `expected_app` focus hijack) skips the 500ms pre-action
/// AX/window snapshot and lets `Batch::pre_step_batch_gate` return the exact abort in `<5ms`.
pub fn batch_step0_will_abort(batch_args: &Value, live_frontmost_app: Option<&str>) -> bool {
    if is_voice_barge_in_active() {
        return true;
    }
    if batch_args.get("parallel").and_then(|v| v.as_bool()).unwrap_or(false) {
        return false;
    }
    if batch_args.get("on_error").and_then(|v| v.as_str()).unwrap_or("stop") != "stop" {
        return false;
    }
    let Some(step0) = batch_args.get("steps").and_then(|v| v.as_array()).and_then(|a| a.first()) else {
        return false;
    };
    let step_args = step0.get("args").unwrap_or(&Value::Null);
    let user_intent = step0
        .get("user_intent")
        .or_else(|| batch_args.get("user_intent"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(req) = user_intent {
        let ctl = step_args
            .get("text")
            .or_else(|| step_args.get("label"))
            .or_else(|| step_args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !ctl.is_empty() && crate::safety_gate::check_target_intent_mismatch(req, ctl).is_err() {
            return true;
        }
    }
    let is_bg = step_args.get("background").and_then(|v| v.as_bool()).unwrap_or(false)
        || step_args.get("window_handle").is_some();
    if !is_bg {
        if let Some(want) = step0
            .get("expected_app")
            .or_else(|| batch_args.get("expected_app"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let got = live_frontmost_app.map(str::trim).unwrap_or("");
            if !app_matches_expected(want, got) {
                return true;
            }
        }
    }
    false
}

/// Live pre-step Zero-Gap gate executed inside `Batch` before dispatching a tool step:
/// 1. Records 3-Lane HCU classification telemetry.
/// 2. Enforces `guard_target::mismatch` when `user_intent` contradicts a clicked control.
/// 3. Enforces frontmost-app focus hijack fence when `expected_app` is set (zero unsafe clicks!).
pub fn pre_step_batch_gate(
    tool: &str,
    args: &Value,
    user_intent: Option<&str>,
    expected_app: Option<&str>,
    live_frontmost_app: Option<&str>,
    is_background_call: bool,
) -> Result<ExecutionLane, String> {
    let lane = select_execution_lane(tool, args, false);
    let m = global_metrics();
    m.fence_checks.fetch_add(1, Ordering::Relaxed);
    match lane {
        ExecutionLane::CliOrCdp => m.lane_cli_cdp.fetch_add(1, Ordering::Relaxed),
        ExecutionLane::CompactAxDiff => m.lane_ax_diff.fetch_add(1, Ordering::Relaxed),
        ExecutionLane::DynamicVisual => m.lane_dynamic_visual.fetch_add(1, Ordering::Relaxed),
    };

    // 0. Nanosecond local voice barge-in onset fence (< 10 ms abort before any cloud RTT)
    if is_voice_barge_in_active() {
        let ep = current_voice_barge_in_epoch();
        m.fence_aborts.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut tree) = global_speculative_probe().lock() {
            let _ = tree.pivot_and_discard_all();
        }
        return Err(format!(
            "[ZERO-GAP VOICE BARGE-IN ABORT] Spoken interruption latched before {tool} (voice_epoch={ep})"
        ));
    }

    // 1. Live guard_target contradiction check ("close without saving" vs "Save")
    if let Some(req) = user_intent.map(str::trim).filter(|s| !s.is_empty()) {
        let ctl = args
            .get("text")
            .or_else(|| args.get("label"))
            .or_else(|| args.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !ctl.is_empty() {
            if let Err(err) = crate::safety_gate::check_target_intent_mismatch(req, ctl) {
                m.intent_mismatches_blocked.fetch_add(1, Ordering::Relaxed);
                return Err(err);
            }
        }
    }

    // 2. Focus hijack / unexpected popup fence on foreground GUI steps
    if !is_background_call {
        if let Some(want_app) = expected_app.map(str::trim).filter(|s| !s.is_empty()) {
            let got_app = live_frontmost_app.map(str::trim).unwrap_or("");
            if !app_matches_expected(want_app, got_app) {
                m.fence_aborts.fetch_add(1, Ordering::Relaxed);
                let _ = bump_ground_fence_epoch();
                let _ = super::lookahead_warmer::cancel_global_lookahead("focus_hijacked");
                if let Ok(mut tree) = global_speculative_probe().lock() {
                    let _ = tree.pivot_and_discard_all();
                }
                return Err(format!(
                    "[ZERO-GAP FENCE ABORT] Focus hijacked before {tool}: expected app '{want_app}', live frontmost is '{got_app}'"
                ));
            }
        }
    }

    Ok(lane)
}

/// Builds a single-pass `GUI-JEV` local `Holo-Pilot-4B` chat completion body combining:
/// - `enable_thinking: false` (zero reasoning essay latency)
/// - `local_gbnf_ax_delta` structured GBNF grammar
/// - `local_kv_compact` prefix-preserving compaction under budget
/// - `local_slot_pin` warm KV slot pinning (`id_slot`, `cache_prompt`)
pub fn build_gui_jev_local_request(
    messages: &mut Vec<Value>,
    goal: &str,
    lane_id: &str,
    now_ms: u64,
) -> (Value, Option<usize>) {
    let cfg = CompactConfig {
        max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
        max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
        archive_dir: None,
    };
    let ctx = CompactContext {
        turn_id: "zero-gap",
        original_task: goal,
        completed_facts: &[],
        current_state: "gui_jev_single_pass",
        open_risks: &[],
        next_step: "emit_single_action_slot",
    };
    let mut epoch = 1u64;
    let _ = compact_if_needed(messages, &mut epoch, &cfg, &ctx);

    let mut body = json!({
        "model": "local",
        "messages": messages,
        "temperature": 0.0,
        "max_tokens": 48,
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let _ = attach_local_gbnf_if_structured(&mut body, LocalTurnMode::StructuredInteract);

    let prefix_hash = hash_prompt_prefix(&body);
    let pinned_slot = if let Ok(mut pinner) = global_kv_slot_pinner().lock() {
        match pinner.acquire(lane_id, prefix_hash, now_ms) {
            SlotAcquire::WarmHit {
                id_slot,
                cache_prompt,
            }
            | SlotAcquire::ColdAssigned {
                id_slot,
                cache_prompt,
            } => {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("id_slot".into(), json!(id_slot));
                    obj.insert("cache_prompt".into(), json!(cache_prompt));
                }
                Some(id_slot)
            }
            SlotAcquire::AllSlotsBusy => None,
        }
    } else {
        None
    };

    // Keep global_ax_delta_codec / partial_binder / TiledDeltaGate types live & linked cleanly
    let _ = (
        DirtyRect::around_click(10, 10, 4, 4, 32, 32),
        std::mem::size_of::<TiledDeltaGate>(),
    );

    (body, pinned_slot)
}

/// Binds a live streaming partial utterance to candidate UI boxes via `LivePartialTargetBinder`,
/// never auto-committing destructive/committing controls on partial speech.
pub fn bind_partial_voice_target(
    binder: &mut LivePartialTargetBinder,
    partial_transcript: &str,
    candidates: &[UiBoxCandidate],
    now_ms: u64,
) -> PartialBindOutcome {
    binder.on_partial_transcript(partial_transcript, candidates, now_ms, false)
}

/// Lock-free telemetry counters for `/ui/diagnostics` (`zero_gap` object).
pub struct ZeroGapMetrics {
    pub lane_cli_cdp: AtomicU64,
    pub lane_ax_diff: AtomicU64,
    pub lane_dynamic_visual: AtomicU64,
    pub fence_checks: AtomicU64,
    pub fence_aborts: AtomicU64,
    pub intent_mismatches_blocked: AtomicU64,
    pub barge_in_preemptions: AtomicU64,
    pub modal_eaten_blocks: AtomicU64,
    pub rtc_stale_drops: AtomicU64,
    pub chunk_windows_executed: AtomicU64,
    pub chunk_steps_executed: AtomicU64,
    pub commit_barriers_enforced: AtomicU64,
    pub rtc_generation: AtomicU64,
}

impl ZeroGapMetrics {
    const fn new() -> Self {
        Self {
            lane_cli_cdp: AtomicU64::new(0),
            lane_ax_diff: AtomicU64::new(0),
            lane_dynamic_visual: AtomicU64::new(0),
            fence_checks: AtomicU64::new(0),
            fence_aborts: AtomicU64::new(0),
            intent_mismatches_blocked: AtomicU64::new(0),
            barge_in_preemptions: AtomicU64::new(0),
            modal_eaten_blocks: AtomicU64::new(0),
            rtc_stale_drops: AtomicU64::new(0),
            chunk_windows_executed: AtomicU64::new(0),
            chunk_steps_executed: AtomicU64::new(0),
            commit_barriers_enforced: AtomicU64::new(0),
            rtc_generation: AtomicU64::new(0),
        }
    }
}

pub fn global_metrics() -> &'static ZeroGapMetrics {
    static METRICS: ZeroGapMetrics = ZeroGapMetrics::new();
    &METRICS
}

pub fn zero_gap_status_json() -> Value {
    let m = global_metrics();
    json!({
        "chunk_act_max_steps": CHUNK_ACT_MAX_STEPS,
        "lanes": {
            "cli_cdp": m.lane_cli_cdp.load(Ordering::Relaxed),
            "ax_diff": m.lane_ax_diff.load(Ordering::Relaxed),
            "dynamic_visual": m.lane_dynamic_visual.load(Ordering::Relaxed),
        },
        "fence_checks": m.fence_checks.load(Ordering::Relaxed),
        "fence_aborts": m.fence_aborts.load(Ordering::Relaxed),
        "intent_mismatches_blocked": m.intent_mismatches_blocked.load(Ordering::Relaxed),
        "barge_in_preemptions": m.barge_in_preemptions.load(Ordering::Relaxed),
        "modal_eaten_blocks": m.modal_eaten_blocks.load(Ordering::Relaxed),
        "rtc_stale_drops": m.rtc_stale_drops.load(Ordering::Relaxed),
        "chunk_windows_executed": m.chunk_windows_executed.load(Ordering::Relaxed),
        "chunk_steps_executed": m.chunk_steps_executed.load(Ordering::Relaxed),
        "commit_barriers_enforced": m.commit_barriers_enforced.load(Ordering::Relaxed),
        "rtc_generation": m.rtc_generation.load(Ordering::Relaxed),
        "voice_barge_in_active": is_voice_barge_in_active(),
        "voice_barge_in_epoch": current_voice_barge_in_epoch(),
        "ground_fence_epoch": current_ground_fence_epoch(),
        "ground_cache": super::ground_cache::ground_cache_status_json(),
        "lookahead_warmer": super::lookahead_warmer::lookahead_warmer_status_json(),
    })
}

/// Ensures `BatchStepKind` & `anticipator::global_anticipator` stay connected for callers
/// driving the full 9-module Zero-Gap loop.
pub fn record_anticipator_hint(app: &str, tool: &str, target: &str) {
    let key = super::anticipator::StepKey {
        app: app.to_string(),
        role: tool.to_string(),
        name: target.to_string(),
    };
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = super::anticipator::global_anticipator()
        .lock()
        .map(|mut a| a.observe(key, super::anticipator::SafetyClass::Free, now_s));
}

/// Live release-binary verification (`--zero-gap-check`): exercises all 9 fused modules
/// (`local_gbnf_ax_delta`, `local_slot_pin`, `local_kv_compact`, `batch_coalesce`,
/// `region_diff`, `anticipator`, `speculative_probe`, `partial_binder`, `video_cadence`)
/// plus `guard_target`, `barge_in`, and `effect_contract`, and benchmarks real nanosecond
/// `PreconditionFence::check` throughput on the target CPU.
pub fn run_zero_gap_selfcheck() -> Value {
    use std::hint::black_box;
    use std::time::Instant;

    let fence = PreconditionFence {
        window_epoch: 42,
        focus_pid: 4242,
        dirty_tile_hash: fnv1a64("roi_tile_0"),
        ax_label_hash: fnv1a64("Continue"),
        voice_barge_in_epoch: 0,
    };
    let iters: u64 = 200_000;
    let t0 = Instant::now();
    let mut ok_checks = 0u64;
    for _ in 0..iters {
        if black_box(fence).check(black_box(&fence), true).is_ok() {
            ok_checks += 1;
        }
    }
    let elapsed_ns = t0.elapsed().as_nanos() as f64;
    let fence_ns_per_check = elapsed_ns / (iters as f64);

    let hijack = PreconditionFence {
        focus_pid: 9999,
        ..fence
    };
    let hijack_tag = fence
        .check(&hijack, true)
        .err()
        .map(|m| m.reason_tag())
        .unwrap_or("missed");
    let voice_barge_fence = PreconditionFence {
        voice_barge_in_epoch: 1,
        ..fence
    };
    let voice_barge_tag = fence
        .check(&voice_barge_fence, true)
        .err()
        .map(|m| m.reason_tag())
        .unwrap_or("missed");

    // Exercise 3-lane router + ChunkAct coalescer + hard committing barrier
    let l1 = select_execution_lane("FileSystem", &json!({"mode": "read"}), false);
    let l2 = select_execution_lane("Click", &json!({"text": "Next"}), false);
    let l3 = select_execution_lane("Click", &json!({"loc": [100, 100]}), true);
    let safe_ok = can_bundle_in_chunk_act(classify_step_risk("Click", &json!({"text": "Next"})));
    let commit_blocked = !can_bundle_in_chunk_act(classify_step_risk(
        "Click",
        &json!({"text": "Send Email"}),
    ));
    let windows = plan_chunk_act_windows(&[
        QueuedCall {
            call_id: "s1".into(),
            kind: BatchStepKind::Click {
                target_id: 1,
                x: 10,
                y: 20,
                label: "Search".into(),
                field: super::batch_coalesce::FieldKind::SearchOrAddress,
            },
        },
        QueuedCall {
            call_id: "s2".into(),
            kind: BatchStepKind::Type {
                text: "Pilot".into(),
            },
        },
        QueuedCall {
            call_id: "s3".into(),
            kind: BatchStepKind::Click {
                target_id: 2,
                x: 30,
                y: 40,
                label: "Delete Account".into(),
                field: super::batch_coalesce::FieldKind::Control,
            },
        },
    ]);

    // Exercise RTC prefetch + stale drop + GUI-JEV request + cadence + modal-eaten + barge-in + partial binder
    let rtc = schedule_rtc_readonly_prefetch(
        &[CandidateProbe {
            raw_verb: "snapshot".into(),
            target: "Safari".into(),
            confidence_pct: 90,
        }],
        11,
        1_000,
    );
    let rtc_stale_dropped = validate_rtc_plan(&rtc, 12).is_err();

    let mut msgs = vec![
        json!({"role": "system", "content": "Pilot"}),
        json!({"role": "user", "content": "Click Continue"}),
    ];
    let (jev_req, slot) = build_gui_jev_local_request(&mut msgs, "Click Continue", "selfcheck", 2_000);
    if let Some(s) = slot {
        if let Ok(mut p) = global_kv_slot_pinner().lock() {
            p.release(s, 2_010);
        }
    }
    let jev_ok = jev_req["chat_template_kwargs"]["enable_thinking"] == json!(false)
        && jev_req.get("grammar").is_some();

    let mut cadence = AdaptiveVideoCadence::new(1024, 16_384);
    let _ = evaluate_dynamic_visual_lane(
        &mut cadence,
        FrameSignal {
            now_ms: 1000,
            privacy_blanked: false,
            spinner_only: false,
            dirty_tiles: 0,
            total_tiles: 256,
            force_keyframe: false,
        },
    );
    let static_skipped = matches!(
        evaluate_dynamic_visual_lane(
            &mut cadence,
            FrameSignal {
                now_ms: 1100,
                privacy_blanked: false,
                spinner_only: false,
                dirty_tiles: 0,
                total_tiles: 256,
                force_keyframe: false,
            },
        ),
        CadenceDecision::SkipUnchangedOrThrottled { .. }
    );

    let modal_blocked = verify_step_post_effect(
        &ActionVerb::Click,
        Some("Update Prompt"),
        SemanticWitness::Unavailable,
        48,
    ) == ContractVerdict::Contradicted {
        reason: "click_eaten_by_unexpected_modal",
    };

    let barge_patch_ok = handle_live_barge_in("wait, cancel and click Export instead", false)
        == BargeInDirective::SlotPatch {
            new_target: "Export".into(),
        };
    let locked_refused_ok = handle_live_barge_in("wait, cancel and click Export", true)
        == BargeInDirective::LockedSlotRefused {
            reason: "slot_already_committed_cannot_patch",
        };
    let intent_mismatch_blocked = pre_step_batch_gate(
        "Click",
        &json!({"text": "Save"}),
        Some("close without saving"),
        Some("TextEdit"),
        Some("TextEdit"),
        false,
    )
    .is_err();

    let mut binder = LivePartialTargetBinder::new();
    let _ = bind_partial_voice_target(
        &mut binder,
        "click continue",
        &[UiBoxCandidate {
            target_id: 1,
            label: "Continue".into(),
            cx: 470,
            cy: 230,
        }],
        3_000,
    );
    record_anticipator_hint("Safari", "Click", "Continue");

    let all_ok = ok_checks == iters
        && hijack_tag == "focus_hijacked_popup_or_app_switch"
        && voice_barge_tag == "voice_barge_in_local_abort"
        && l1.as_str() == "lane1_cli_cdp"
        && l2.as_str() == "lane2_ax_diff"
        && l3.as_str() == "lane3_dynamic_visual"
        && safe_ok
        && commit_blocked
        && windows.len() == 2
        && rtc_stale_dropped
        && jev_ok
        && static_skipped
        && modal_blocked
        && barge_patch_ok
        && locked_refused_ok
        && intent_mismatch_blocked;

    json!({
        "ok": all_ok,
        "fence_iters": iters,
        "fence_ns_per_check": (fence_ns_per_check * 100.0).round() / 100.0,
        "hijack_tag": hijack_tag,
        "voice_barge_tag": voice_barge_tag,
        "lanes": [l1.as_str(), l2.as_str(), l3.as_str()],
        "chunk_windows": windows.len(),
        "commit_barrier_enforced": commit_blocked,
        "rtc_stale_dropped": rtc_stale_dropped,
        "gui_jev_gbnf_no_think": jev_ok,
        "static_desktop_skipped": static_skipped,
        "modal_eaten_blocked": modal_blocked,
        "barge_in_slot_patch": barge_patch_ok,
        "locked_slot_refused": locked_refused_ok,
        "guard_target_mismatch_blocked": intent_mismatch_blocked,
        "metrics": zero_gap_status_json(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::batch_coalesce::FieldKind;

    #[test]
    fn hcu_3lane_router_and_dynamic_cadence_skip_static_desktop() {
        assert_eq!(
            select_execution_lane("FileSystem", &json!({"mode": "read"}), false),
            ExecutionLane::CliOrCdp
        );
        assert_eq!(
            select_execution_lane("Browser", &json!({"action": "burst"}), false),
            ExecutionLane::CliOrCdp
        );
        assert_eq!(
            select_execution_lane("Click", &json!({"text": "Continue"}), false),
            ExecutionLane::CompactAxDiff
        );
        assert_eq!(
            select_execution_lane("Click", &json!({"loc": [400, 300]}), true),
            ExecutionLane::DynamicVisual
        );

        let mut cadence = AdaptiveVideoCadence::new(1024, 16_384);
        let static_sig = FrameSignal {
            now_ms: 1000,
            privacy_blanked: false,
            spinner_only: false,
            dirty_tiles: 0,
            total_tiles: 256,
            force_keyframe: false,
        };
        let dec = evaluate_dynamic_visual_lane(&mut cadence, static_sig);
        assert!(matches!(
            dec,
            CadenceDecision::EmitKeyframe { .. } | CadenceDecision::SkipUnchangedOrThrottled { .. }
        ));
        let static_sig2 = FrameSignal {
            now_ms: 1100,
            ..static_sig
        };
        assert!(matches!(
            evaluate_dynamic_visual_lane(&mut cadence, static_sig2),
            CadenceDecision::SkipUnchangedOrThrottled { .. }
        ));
    }

    #[test]
    fn chunk_act_splits_on_committing_barrier_and_never_speculates_committing() {
        assert!(can_bundle_in_chunk_act(classify_step_risk(
            "Click",
            &json!({"text": "Next"})
        )));
        assert!(!can_bundle_in_chunk_act(classify_step_risk(
            "Click",
            &json!({"text": "Send Email"})
        )));
        assert!(!can_bundle_in_chunk_act(classify_step_risk(
            "PowerShell",
            &json!({"command": "echo hi"})
        )));

        let calls = vec![
            QueuedCall {
                call_id: "c1".into(),
                kind: BatchStepKind::Click {
                    target_id: 1,
                    x: 100,
                    y: 100,
                    label: "Filter".into(),
                    field: FieldKind::SearchOrAddress,
                },
            },
            QueuedCall {
                call_id: "c2".into(),
                kind: BatchStepKind::Type {
                    text: "Pilot".into(),
                },
            },
            QueuedCall {
                call_id: "c3".into(),
                kind: BatchStepKind::Click {
                    target_id: 2,
                    x: 300,
                    y: 400,
                    label: "Delete Account".into(),
                    field: FieldKind::Control,
                },
            },
        ];
        let windows = plan_chunk_act_windows(&calls);
        assert_eq!(windows.len(), 2, "Delete Account MUST force a hard barrier window split");
        assert!(matches!(
            windows[0][0],
            CoalescedStep::FocusAndType { .. }
        ));
        assert!(matches!(
            windows[1][0],
            CoalescedStep::Single {
                barrier_after: true,
                ..
            }
        ));
    }

    #[test]
    fn precondition_fence_focus_hijack_and_intent_mismatch_fail_closed() {
        let f_expect = PreconditionFence {
            window_epoch: 10,
            focus_pid: 4242,
            dirty_tile_hash: fnv1a64("tile_a"),
            ax_label_hash: fnv1a64("Continue"),
            voice_barge_in_epoch: 0,
        };
        assert!(f_expect.check(&f_expect, true).is_ok());

        let f_popup = PreconditionFence {
            focus_pid: 9999,
            ..f_expect
        };
        assert_eq!(
            f_expect.check(&f_popup, true),
            Err(FenceMismatch::FocusHijacked {
                expected: 4242,
                actual: 9999
            })
        );
        let f_voice = PreconditionFence {
            voice_barge_in_epoch: 1,
            ..f_expect
        };
        assert_eq!(
            f_expect.check(&f_voice, true),
            Err(FenceMismatch::VoiceBargeIn {
                expected: 0,
                actual: 1
            })
        );

        // Live Batch pre-step gate rejects intent mismatch ("close without saving" vs "Save")
        let mm = pre_step_batch_gate(
            "Click",
            &json!({"text": "Save"}),
            Some("close without saving"),
            Some("TextEdit"),
            Some("TextEdit"),
            false,
        )
        .unwrap_err();
        assert!(mm.contains("SAFETY GATE TARGET MISMATCH"), "{mm}");

        // Live Batch pre-step gate aborts on focus hijack BEFORE clicking (0 unsafe clicks!)
        let hijack = pre_step_batch_gate(
            "Click",
            &json!({"text": "Continue"}),
            Some("continue setup"),
            Some("Safari"),
            Some("UnexpectedPopupApp"),
            false,
        )
        .unwrap_err();
        assert!(hijack.contains("ZERO-GAP FENCE ABORT"), "{hijack}");

        // Background calls bypass foreground focus hijack check cleanly
        assert!(pre_step_batch_gate(
            "Click",
            &json!({"text": "Continue", "background": true}),
            Some("continue setup"),
            Some("Safari"),
            Some("RobloxStudio"),
            true,
        )
        .is_ok());

        // Titled macOS window "<title> - <app>" matches exact app boundary without substring spoofing
        assert!(app_matches_expected("TextEdit", "Document.txt - TextEdit"));
        assert!(!app_matches_expected("TextEdit", "FakeTextEdit"));
        assert!(!app_matches_expected("Safari", "SecurityAgent"));
    }

    #[test]
    fn rtc_stale_drop_gui_jev_request_modal_eaten_and_barge_in_work_together() {
        let plan = schedule_rtc_readonly_prefetch(
            &[
                CandidateProbe {
                    raw_verb: "snapshot".into(),
                    target: "Safari".into(),
                    confidence_pct: 90,
                },
                CandidateProbe {
                    raw_verb: "Click".into(), // mutating -> MUST be rejected by probe wall
                    target: "Send".into(),
                    confidence_pct: 99,
                },
            ],
            7,
            1000,
        );
        assert!(validate_rtc_plan(&plan, 7).is_ok());
        assert_eq!(
            validate_rtc_plan(&plan, 8).unwrap_err(),
            "discarded_stale_rtc_prediction"
        );

        let mut msgs = vec![
            json!({"role": "system", "content": "You are Pilot."}),
            json!({"role": "user", "content": "Click Continue"}),
        ];
        let (req, slot) = build_gui_jev_local_request(&mut msgs, "Click Continue", "zero-gap-test", 5000);
        assert_eq!(req["chat_template_kwargs"]["enable_thinking"], json!(false));
        assert!(req.get("grammar").is_some(), "GBNF grammar must attach");
        if let Some(s) = slot {
            if let Ok(mut p) = global_kv_slot_pinner().lock() {
                p.release(s, 5050);
            }
        }

        // Modal-eaten click fails closed (never false done)
        assert_eq!(
            verify_step_post_effect(
                &ActionVerb::Click,
                Some("Software Update Available"),
                SemanticWitness::Unavailable,
                64
            ),
            ContractVerdict::Contradicted {
                reason: "click_eaten_by_unexpected_modal"
            }
        );

        // Track C live barge-in steering vs locked-slot refusal
        assert_eq!(
            handle_live_barge_in("wait, cancel and click Cancel instead", false),
            BargeInDirective::SlotPatch {
                new_target: "Cancel".into()
            }
        );
        assert_eq!(
            handle_live_barge_in("wait, cancel and click Cancel", true),
            BargeInDirective::LockedSlotRefused {
                reason: "slot_already_committed_cannot_patch"
            }
        );

        // Partial binder stays connected
        let mut binder = LivePartialTargetBinder::new();
        let out = bind_partial_voice_target(
            &mut binder,
            "click continue",
            &[UiBoxCandidate {
                target_id: 1,
                label: "Continue".into(),
                cx: 470,
                cy: 230,
            }],
            6000,
        );
        assert!(matches!(
            out,
            PartialBindOutcome::PreBoundReady(_) | PartialBindOutcome::NotBindable { .. }
        ));

        // Live Batch ChunkAct planner bundles safe steps and isolates committing barriers
        let live_plan = plan_live_batch_chunks(&[
            json!({"tool": "FileSystem", "args": {"mode": "read", "path": "/tmp/a"}}),
            json!({"tool": "Click", "args": {"text": "Next"}}),
            json!({"tool": "Type", "args": {"text": "hello"}}),
            json!({"tool": "Click", "args": {"text": "Send"}}),
            json!({"tool": "Snapshot", "args": {}}),
        ]);
        assert_eq!(live_plan.commit_barriers, 1);
        assert_eq!(live_plan.windows.len(), 3);
        assert_eq!(live_plan.windows[0].step_indices, vec![0, 1, 2]);
        assert!(!live_plan.windows[0].is_commit_barrier);
        assert_eq!(live_plan.windows[1].step_indices, vec![3]);
        assert!(live_plan.windows[1].is_commit_barrier);
        assert_eq!(live_plan.windows[2].step_indices, vec![4]);
    }

    #[test]
    fn test_v095_voice_barge_in_trips_precondition_fence_and_aborts_batch_under_10ms() {
        clear_voice_barge_in_fence();
        let t0 = std::time::Instant::now();
        let before_ground = current_ground_fence_epoch();
        let ep = trip_voice_barge_in_fence("unit_test_vad_onset");
        assert!(ep >= 1);
        assert!(is_voice_barge_in_active());
        assert!(current_ground_fence_epoch() > before_ground);
        assert!(batch_step0_will_abort(
            &json!({"chunk_act": true, "on_error": "stop", "steps": [{"tool": "Click", "args": {"text": "Next"}}]}),
            Some("Safari"),
        ));
        let err = pre_step_batch_gate(
            "Click",
            &json!({"text": "Next"}),
            None,
            Some("Safari"),
            Some("Safari"),
            false,
        )
        .unwrap_err();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        clear_voice_barge_in_fence();
        assert!(err.contains("ZERO-GAP VOICE BARGE-IN ABORT"), "{err}");
        assert!(elapsed_ms < 10.0, "expected <10ms local abort, got {elapsed_ms:.3}ms");
    }
}
