# CircuitPaw Pilot / `windows-mcp-rs` v0.69.0 Release Status

Date: 2026-12-20
Release: `v0.69.0` (Build `6668`), merged to public `main` after independent review PASS (pre-bump SHAs private `e913cb3e`, public `18e6374b`)
Base: `0b2ed695` (`v0.68.0` on public `windows-mcp-rs` `main`) / `b0d7c3a7` (private `release/v0.68.0`, Build `6667`)

## Summary of Changes

1. **`AF-04` Self-Healing Semantic Anchor Engine (`src/pilot/anchor.rs`, `src/mac/tools.rs`)**:
   - Unified and hardened `src/pilot/anchor.rs` (`#![forbid(unsafe_code)]`, removed `#![allow(dead_code)]`, ported cleanly to public `windows-mcp-rs`) by fusing `ControlFingerprint` with `AnchorRect`, `AnchorElement`, `EdgePin` (`TopLeft`, `TopRight`, `BottomLeft`, `BottomRight`, `Proportional`), top-3 same-row directional `(dx, dy)` `DirectionalLandmark` triangulation, `HybridAnchor`, `capture_hybrid_anchor`, and `resolve_hybrid`.
   - Wired live into `src/mac/tools.rs::labelled()` via `try_heal_label()` whenever a cached accessibility `#N` label is stale or shifted, enforcing strict `canonical_role` equality + `min_score >= 0.60` + `min_margin >= 0.12` refusal returning `"stale_label_ref: ..."` (pairing directly into `AF-01` `FailureClass::StaleLabelRef`).
   - Added focused regression tests proving unnamed control recovery after banner insertion/renumbering (`13 -> 18`), `900x640 -> 1920x1080` TopRight toolbar resize healing, and fail-closed `ambiguous_tie` refusal on symmetric `Delete` twins (`0` wrong writes).
2. **`UF-03` Co-Pilot Yield-to-Reanchor Handoff (`src/pilot/yield_handoff.rs`, `src/pilot/moves.rs`, `src/pilot/codex.rs`, `src/pilot/mod.rs`, `companion/GoalTimeline.swift`, `companion/Presence.swift`)**:
   - Implemented pure-std `#![forbid(unsafe_code)]` `src/pilot/yield_handoff.rs` bridging `crate::interrupt::SYNTHETIC_EVENT_TAG (0x574D_4350)` passive HID filtering with a `12 px` micro-bump guard, instant physical-human yield, `UiDigest`/`FieldState` diffing, natural resume phrase detection (`is_resume_phrase`), and a compact `<= 180`-char `[User changed while paused: ...]` summary (`summarize_user_delta`) injected on resume (`0` extra screenshots).
   - Wired live into `src/pilot/moves.rs` (holds synthetic moves while yielded and emits `"Paused for you - say 'resume'"`), `src/pilot/codex.rs::Link::enqueue` (prepends pending user-delta summary cleanly to the next turn), `src/pilot/mod.rs` (clears takeover cleanly via `interrupt::global().resume()` on `"resume"` or natural resume phrases), and `companion/{GoalTimeline,Presence}.swift` (renders the yielded banner cleanly in Pip's Liquid Glass `pilotRose` palette with zero yellow/amber and zero blocking approval popups).
3. **`AF-10` Independent Real-Artifact Assessor & 2-Pass Chamfer Reference-Overlay Diff (`src/pilot/artifact_assessor.rs`, `src/pilot/task_state.rs`, `src/main.rs`, `src/tools.rs`, `src/mac/tools.rs`)**:
   - Implemented cross-platform `#![forbid(unsafe_code)]` `src/pilot/artifact_assessor.rs`:
     - `audit_report_text` & `audit_report_file`: audits `.md`, `.txt`, `.html`, `.csv`, plus real `.docx` and `.xlsx` ZIP XML documents (via existing `zip` crate) for unresolved placeholders (`TODO`, `TBD`, `Lorem ipsum`, `[insert ...]`, `???`), spreadsheet formula errors (`#REF!`, `#NAME?`, `#DIV/0!`, `#VALUE!`), missing required sections, and empty output.
     - `audit_obj_mesh`: verifies Wavefront `.obj` 3D meshes for non-finite vertices, out-of-range face indices, degenerate faces, and collapsed geometry.
     - `sobel_chamfer_alignment`, `decode_png_grayscale`, and `compare_bgra_against_png_ref`: O(W*H) Sobel edge extraction + 2-pass 3-4 Chamfer Distance Transform scoring live BGRA frames against a PNG reference silhouette.
   - Wired live into `src/pilot/task_state.rs::assess_with_artifact` (blocks completion with structured `AssessorVerdict::Blocked` on defective artifacts), `src/main.rs` (`--assess-artifact <path> [required_section...]`, exit `0` approved / exit `2` blocked), `src/tools.rs::patch_tool_list` (optional `overlay_ref` parameter on existing `Screenshot`, zero new MCP tool names), and `src/mac/tools.rs` (`Screenshot` compares live BGRA against `overlay_ref` PNG and appends `[overlay_ref_chamfer: score=... mean_edge_dist_px=...]`).

## Verification Results

- Private `pilot-takeover-wt` (`release/v0.69.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`1,266 passed; 0 failed; 8 ignored`**, `13.33s`, `+8` new Cycle 5 tests).
  - Swift Companion (`swiftc -swift-version 5 -target arm64-apple-macos26.0 -O -whole-module-optimization -parse-as-library`): PASS (`0` errors, `0` new warnings).
- Public `windows-mcp-rs` (`release/v0.69.0`):
  - `RUSTFLAGS="-D warnings" cargo check` (bin + `--tests`): PASS (`0` warnings).
  - FULL `RUST_TEST_THREADS=1 cargo test`: PASS (**`938 passed; 0 failed; 5 ignored`**, `12.21s`, `+14` new public tests).
  - Swift Companion compile check: PASS (`0` errors, `0` new warnings).
- Live Mac mini CLI & Isolated HTTP MCP Checks:
  - Compiled binary `--assess-artifact` live tests (`6/6` exact exit codes & JSON verdicts):
    - `dirty.md` (TODO + missing `Summary`) -> exit `2` (`approved=false`, `unresolved_placeholder` + `missing_required_section`).
    - `clean.md` -> exit `0` (`approved=true`).
    - `dirty.docx` (real ZIP `word/document.xml` with `Lorem ipsum`) -> exit `2` (`approved=false`, `unresolved_placeholder`).
    - `clean.docx` -> exit `0` (`approved=true`).
    - `broken.obj` (`NaN` vertex + OOB face index `99`) -> exit `2` (`approved=false`).
    - `valid.obj` -> exit `0` (`approved=true`, `4 verts, 2 faces, bbox 1.00x1.00x1.00`).
  - Isolated HTTP port `8198` (`PILOT_STATE_DIR`): PASS (`HEALTH=ok`, `TOOL_COUNT=25` exact spoke tool parity, `Screenshot` exposes `overlay_ref`, `Move` retains `curve`/`pressure`/`strokes`/`see_roi`, `0` stray debug processes remaining).
- Live Mac mini Hardware Benchmarks (`rustc --edition 2021 -O` directly compiling production `anchor.rs` and `yield_handoff.rs` + identical Chamfer kernel):
  - `AF-04` `resolve_hybrid` (`62` elements, `900x640 -> 1920x1080` TopRight unnamed control, `20,000` runs): `20,000/20,000` healed, **`62.84 us/resolve`**; symmetric `Delete` twins refused (`ambiguous_tie`, `margin=0.0`).
  - `UF-03` `on_hid` synthetic `0x574D_4350` tag filter (`1,000,000` events): **`0` false yields**, **`2.11 ns/event`**.
  - `AF-10` `sobel_chamfer_alignment` (`256x256` grayscale pair, `100` runs): exact=`1.0000 (0.00 px)`, shift-4=`0.9658 (1.85 px)`, shift-28=`0.7318 (14.57 px)` (strictly monotonic), **`0.881 ms/pair`**.
- Untested in this local pass:
  - Windows and Linux native compile/test for Cycle 5 modules (verified by Tri-OS GitHub Actions on tag push).
  - End-to-end physical HID human mouse/keyboard takeover interleaved with live `CGEventTap` + `Screenshot(overlay_ref=...)` against a live Blender/3D viewport (unit-tested and `-O`-benchmarked; live human-input takeover check deferred to interactive playtest).
