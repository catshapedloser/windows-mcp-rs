//! Typed Effect Contracts & Dual-Witness `done` Gate (`AF-21`).
//!
//! Verifies mutating verbs (`Click`, `Type`, `Key`, `OpenUrl`, `FileWrite`,
//! `ClipboardCopy`) using independent semantic (AX/DOM/clipboard/file/URL) and
//! `VisionRing` ROI witnesses, and fail-closes `done` against silent failures
//! or semantic contradictions so Pilot never reports false completion.

#![forbid(unsafe_code)]

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ActionVerb {
    Click,
    Type { expected_text: String },
    Key { chord: String },
    OpenUrl { expected_domain: String },
    FileWrite,
    ClipboardCopy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SemanticWitness {
    AxValueObserved(String),
    AxFocusOrWindowChanged,
    DomTextMatched,
    DomUnchanged,
    UrlDomainObserved(String),
    FileStatChanged,
    ClipboardSeqChanged,
    /// Unexpected modal/dialog appeared and ate the click (cherry-picked from lie-detector invariant).
    UnexpectedModalAppeared { title: String },
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum VisualWitness {
    RoiPixelsChanged { changed_px: usize },
    SpinnerOnlyMasked,
    Unchanged,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContractVerdict {
    VerifiedDualWitness { summary: String },
    VerifiedSingleWitness { summary: String },
    Contradicted { reason: &'static str },
    Unconfirmed { reason: &'static str },
}

impl ContractVerdict {
    pub fn is_verified(&self) -> bool {
        matches!(
            self,
            Self::VerifiedDualWitness { .. } | Self::VerifiedSingleWitness { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DoneGateVerdict {
    DoneAccepted { receipt: String },
    DoneRejectedNeedsVerify { reason: &'static str, failed_step: usize },
}

const MIN_CLICK_CHANGED_PX: usize = 8;

fn visual_confirmed(v: VisualWitness) -> bool {
    matches!(v, VisualWitness::RoiPixelsChanged { changed_px } if changed_px >= MIN_CLICK_CHANGED_PX)
}

/// Evaluates a single verb's typed effect contract from independent semantic and
/// visual witnesses. Explicit semantic contradictions always override noisy local
/// pixel deltas (such as a blinking caret or hover ripple).
pub fn verify_effect(
    verb: &ActionVerb,
    semantic: &SemanticWitness,
    visual: VisualWitness,
) -> ContractVerdict {
    let vis_ok = visual_confirmed(visual);
    let spinner_only = visual == VisualWitness::SpinnerOnlyMasked;

    match verb {
        ActionVerb::Type { expected_text } => {
            let needle = expected_text.trim();
            match semantic {
                SemanticWitness::AxValueObserved(actual) => {
                    if !needle.is_empty() && actual.contains(needle) {
                        if vis_ok {
                            ContractVerdict::VerifiedDualWitness {
                                summary: "ax_value + roi_pixels".into(),
                            }
                        } else {
                            ContractVerdict::VerifiedSingleWitness {
                                summary: "ax_value".into(),
                            }
                        }
                    } else {
                        ContractVerdict::Contradicted {
                            reason: "ax_value_mismatch_after_type",
                        }
                    }
                }
                SemanticWitness::DomTextMatched => {
                    if vis_ok {
                        ContractVerdict::VerifiedDualWitness {
                            summary: "dom_text + roi_pixels".into(),
                        }
                    } else {
                        ContractVerdict::VerifiedSingleWitness {
                            summary: "dom_text".into(),
                        }
                    }
                }
                SemanticWitness::DomUnchanged => ContractVerdict::Contradicted {
                    reason: "dom_unchanged_after_type",
                },
                SemanticWitness::Unavailable => {
                    if vis_ok {
                        ContractVerdict::VerifiedSingleWitness {
                            summary: "roi_pixels_canvas_fallback".into(),
                        }
                    } else if spinner_only {
                        ContractVerdict::Unconfirmed {
                            reason: "spinner_only_motion_masked",
                        }
                    } else {
                        ContractVerdict::Unconfirmed {
                            reason: "no_semantic_or_visual_type_witness",
                        }
                    }
                }
                _ => ContractVerdict::Unconfirmed {
                    reason: "irrelevant_semantic_witness_for_type",
                },
            }
        }
        ActionVerb::Click => match semantic {
            SemanticWitness::AxFocusOrWindowChanged | SemanticWitness::DomTextMatched => {
                if vis_ok {
                    ContractVerdict::VerifiedDualWitness {
                        summary: "ax_or_dom + roi_pixels".into(),
                    }
                } else {
                    ContractVerdict::VerifiedSingleWitness {
                        summary: "ax_or_dom".into(),
                    }
                }
            }
            SemanticWitness::DomUnchanged => ContractVerdict::Contradicted {
                reason: "dom_unchanged_after_click",
            },
            SemanticWitness::UnexpectedModalAppeared { .. } => ContractVerdict::Contradicted {
                reason: "click_eaten_by_unexpected_modal",
            },
            SemanticWitness::Unavailable => {
                if vis_ok {
                    ContractVerdict::VerifiedSingleWitness {
                        summary: "roi_pixels_click".into(),
                    }
                } else if spinner_only {
                    ContractVerdict::Unconfirmed {
                        reason: "spinner_only_motion_masked",
                    }
                } else {
                    ContractVerdict::Unconfirmed {
                        reason: "no_click_effect_observed",
                    }
                }
            }
            _ => ContractVerdict::Unconfirmed {
                reason: "unmatched_click_witness",
            },
        },
        ActionVerb::ClipboardCopy => match semantic {
            SemanticWitness::ClipboardSeqChanged => ContractVerdict::VerifiedSingleWitness {
                summary: "clipboard_seq_incremented".into(),
            },
            _ => ContractVerdict::Unconfirmed {
                reason: "clipboard_seq_unchanged",
            },
        },
        ActionVerb::FileWrite => match semantic {
            SemanticWitness::FileStatChanged => ContractVerdict::VerifiedSingleWitness {
                summary: "file_stat_changed".into(),
            },
            _ => ContractVerdict::Unconfirmed {
                reason: "file_stat_unchanged",
            },
        },
        ActionVerb::OpenUrl { expected_domain } => match semantic {
            SemanticWitness::UrlDomainObserved(actual) => {
                let want = expected_domain.trim().to_ascii_lowercase();
                let got = actual.trim().to_ascii_lowercase();
                if !want.is_empty() && (got == want || got.ends_with(&format!(".{want}"))) {
                    if vis_ok {
                        ContractVerdict::VerifiedDualWitness {
                            summary: "url_domain + roi_pixels".into(),
                        }
                    } else {
                        ContractVerdict::VerifiedSingleWitness {
                            summary: "url_domain".into(),
                        }
                    }
                } else {
                    ContractVerdict::Contradicted {
                        reason: "url_domain_mismatch",
                    }
                }
            }
            _ => ContractVerdict::Unconfirmed {
                reason: "url_domain_unobserved",
            },
        },
        ActionVerb::Key { chord } => {
            let low = chord.to_ascii_lowercase();
            let silent_shortcut =
                low == "cmd+c" || low == "ctrl+c" || low == "cmd+s" || low == "ctrl+s";
            match semantic {
                SemanticWitness::ClipboardSeqChanged | SemanticWitness::FileStatChanged => {
                    ContractVerdict::VerifiedSingleWitness {
                        summary: "semantic_key_effect".into(),
                    }
                }
                SemanticWitness::AxFocusOrWindowChanged => {
                    if vis_ok {
                        ContractVerdict::VerifiedDualWitness {
                            summary: "ax_focus + roi_pixels".into(),
                        }
                    } else {
                        ContractVerdict::VerifiedSingleWitness {
                            summary: "ax_focus".into(),
                        }
                    }
                }
                _ if vis_ok => ContractVerdict::VerifiedSingleWitness {
                    summary: "roi_pixels_key".into(),
                },
                _ if silent_shortcut => ContractVerdict::Unconfirmed {
                    reason: "silent_shortcut_needs_clipboard_or_file_witness",
                },
                _ => ContractVerdict::Unconfirmed {
                    reason: "no_key_effect_observed",
                },
            }
        }
    }
}

/// Fail-closed `done` gate rejecting false completion whenever an explicit
/// `expect` failed, any step was contradicted, or any mutating step remained
/// unconfirmed without a passing explicit `expect` guard.
pub fn evaluate_done_gate(
    step_verdicts: &[ContractVerdict],
    explicit_expect_met: Option<bool>,
) -> DoneGateVerdict {
    if explicit_expect_met == Some(false) {
        return DoneGateVerdict::DoneRejectedNeedsVerify {
            reason: "explicit_expect_unmet",
            failed_step: step_verdicts.len().saturating_sub(1),
        };
    }
    for (idx, v) in step_verdicts.iter().enumerate() {
        if let ContractVerdict::Contradicted { reason } = v {
            return DoneGateVerdict::DoneRejectedNeedsVerify {
                reason,
                failed_step: idx,
            };
        }
    }
    if explicit_expect_met != Some(true) {
        for (idx, v) in step_verdicts.iter().enumerate() {
            if let ContractVerdict::Unconfirmed { reason } = v {
                return DoneGateVerdict::DoneRejectedNeedsVerify {
                    reason,
                    failed_step: idx,
                };
            }
        }
    }
    let verified = step_verdicts.iter().filter(|v| v.is_verified()).count();
    let dual = step_verdicts
        .iter()
        .filter(|v| matches!(v, ContractVerdict::VerifiedDualWitness { .. }))
        .count();
    DoneGateVerdict::DoneAccepted {
        receipt: format!(
            "[verified: {verified}/{} steps confirmed, {dual} dual-witness]",
            step_verdicts.len()
        ),
    }
}

/// Evaluates a spreadsheet/table edit through the deterministic `AF-35` cell &
/// formula verifier and projects the outcome into `ContractVerdict`.
pub fn verify_spreadsheet_contract(
    before: &[super::table_verifier::CellState],
    after: &[super::table_verifier::CellState],
    expected_edits: &[super::table_verifier::ExpectedCellEdit],
    expected_row_delta: isize,
    before_rows: usize,
    after_rows: usize,
) -> ContractVerdict {
    match super::table_verifier::verify_table_edit(
        before,
        after,
        expected_edits,
        expected_row_delta,
        before_rows,
        after_rows,
    ) {
        super::table_verifier::TableVerifyVerdict::Passed {
            verified_edits,
            preserved_formulas,
        } => ContractVerdict::VerifiedDualWitness {
            summary: format!(
                "table_verified ({verified_edits} edits, {preserved_formulas} formulas preserved)"
            ),
        },
        super::table_verifier::TableVerifyVerdict::Failed { defects } => {
            let reason = match defects.first().map(|d| d.kind) {
                Some(super::table_verifier::TableDefectKind::FormulaClobbered) => {
                    "table_formula_clobbered"
                }
                Some(super::table_verifier::TableDefectKind::FormulaErrorIntroduced) => {
                    "table_formula_error_introduced"
                }
                Some(super::table_verifier::TableDefectKind::UnintendedNeighborMutation) => {
                    "table_unintended_neighbor_mutation"
                }
                Some(super::table_verifier::TableDefectKind::RowCountDrift) => {
                    "table_row_count_drift"
                }
                _ => "table_expected_value_mismatch",
            };
            ContractVerdict::Contradicted { reason }
        }
    }
}

/// Evaluates a 2D Bezier canvas stroke through the deterministic `AF-37`
/// spine-coverage & off-corridor visual contract and projects it into `ContractVerdict`.
pub fn verify_canvas_stroke_contract(
    before: &[u8],
    after: &[u8],
    w: usize,
    h: usize,
    spec: &super::canvas_contract::StrokeContractSpec,
) -> ContractVerdict {
    match super::canvas_contract::verify_stroke_delta(before, after, w, h, spec) {
        Ok(v) => match v.kind {
            super::canvas_contract::StrokeVerdictKind::StrokeVerified => {
                ContractVerdict::VerifiedSingleWitness {
                    summary: format!(
                        "canvas_stroke_verified ({}/{} spine, {:.0}% cov)",
                        v.spine_hits,
                        v.spine_stations,
                        v.spine_coverage * 100.0
                    ),
                }
            }
            super::canvas_contract::StrokeVerdictKind::WrongToolOrNoInk => {
                ContractVerdict::Unconfirmed {
                    reason: "canvas_wrong_tool_or_no_ink",
                }
            }
            super::canvas_contract::StrokeVerdictKind::CanvasShiftedOrWrongTool => {
                ContractVerdict::Contradicted {
                    reason: "canvas_shifted_or_wrong_tool",
                }
            }
            super::canvas_contract::StrokeVerdictKind::OffPathSmearOrFlood => {
                ContractVerdict::Contradicted {
                    reason: "canvas_off_path_smear_or_flood",
                }
            }
            super::canvas_contract::StrokeVerdictKind::OutOfViewportStroke => {
                ContractVerdict::Unconfirmed {
                    reason: "canvas_out_of_viewport_stroke",
                }
            }
        },
        Err(_) => ContractVerdict::Unconfirmed {
            reason: "canvas_invalid_frame_or_curve",
        },
    }
}

/// Evaluates a 3D viewport camera orbit/pan sweep through the deterministic `AF-37`
/// 8x8 tile verifier (with `spinner_mask` suppression) into `ContractVerdict`.
pub fn verify_viewport_orbit_contract(
    before: &[u8],
    after: &[u8],
    w: usize,
    h: usize,
    roi: super::canvas_contract::ViewportRoi,
    spinner_mask: u64,
    min_channel_delta: u8,
) -> ContractVerdict {
    match super::canvas_contract::verify_viewport_orbit_delta(
        before,
        after,
        w,
        h,
        roi,
        spinner_mask,
        min_channel_delta,
    ) {
        Ok(v) => match v.kind {
            super::canvas_contract::OrbitVerdictKind::OrbitVerified => {
                ContractVerdict::VerifiedSingleWitness {
                    summary: format!(
                        "viewport_orbit_verified ({}/{} tiles)",
                        v.changed_tiles, v.eligible_tiles
                    ),
                }
            }
            super::canvas_contract::OrbitVerdictKind::SpinnerOnlyMasked => {
                ContractVerdict::Unconfirmed {
                    reason: "spinner_only_motion_masked",
                }
            }
            super::canvas_contract::OrbitVerdictKind::OrbitNoEffect => {
                ContractVerdict::Unconfirmed {
                    reason: "viewport_orbit_no_effect",
                }
            }
        },
        Err(_) => ContractVerdict::Unconfirmed {
            reason: "viewport_invalid_frame",
        },
    }
}

/// Classifies an executed action-block line outcome into a typed `ContractVerdict`
/// for `moves.rs` fail-closed `done` gating. Returns `None` for non-mutating lines
/// (`window`, `hold`, `expect`, `shown`, `watch`, `clear`).
#[allow(dead_code)]
pub fn verdict_for_move_outcome(
    line: &str,
    ok: bool,
    unconfirmed: bool,
    error_detail: Option<&str>,
) -> Option<ContractVerdict> {
    let verb = line.split_whitespace().next()?.trim_end_matches('?');
    if matches!(verb, "window" | "hold" | "expect" | "shown" | "watch" | "clear" | "done") {
        return None;
    }
    if ok {
        return Some(ContractVerdict::VerifiedSingleWitness {
            summary: format!("{verb}_confirmed"),
        });
    }
    if unconfirmed {
        return Some(ContractVerdict::Unconfirmed {
            reason: "no_effect_observed",
        });
    }
    let detail = error_detail.unwrap_or("").to_ascii_lowercase();
    if detail.contains("mismatch") || detail.contains("unchanged") || detail.contains("contradict") {
        Some(ContractVerdict::Contradicted {
            reason: "semantic_contradiction",
        })
    } else {
        Some(ContractVerdict::Unconfirmed {
            reason: "move_failed",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_contradiction_overrides_caret_pixels_and_blocks_url_spoof_and_spinner() {
        let contradicted = verify_effect(
            &ActionVerb::Type {
                expected_text: "50".into(),
            },
            &SemanticWitness::AxValueObserved("15".into()),
            VisualWitness::RoiPixelsChanged { changed_px: 64 },
        );
        assert_eq!(
            contradicted,
            ContractVerdict::Contradicted {
                reason: "ax_value_mismatch_after_type"
            }
        );

        let dual = verify_effect(
            &ActionVerb::Type {
                expected_text: "50".into(),
            },
            &SemanticWitness::AxValueObserved("Total: 50".into()),
            VisualWitness::RoiPixelsChanged { changed_px: 24 },
        );
        assert!(matches!(dual, ContractVerdict::VerifiedDualWitness { .. }));

        let spoof = verify_effect(
            &ActionVerb::OpenUrl {
                expected_domain: "github.com".into(),
            },
            &SemanticWitness::UrlDomainObserved("evil-github.com".into()),
            VisualWitness::RoiPixelsChanged { changed_px: 200 },
        );
        assert_eq!(
            spoof,
            ContractVerdict::Contradicted {
                reason: "url_domain_mismatch"
            }
        );

        let ok_sub = verify_effect(
            &ActionVerb::OpenUrl {
                expected_domain: "github.com".into(),
            },
            &SemanticWitness::UrlDomainObserved("docs.github.com".into()),
            VisualWitness::RoiPixelsChanged { changed_px: 40 },
        );
        assert!(matches!(ok_sub, ContractVerdict::VerifiedDualWitness { .. }));

        let spinner = verify_effect(
            &ActionVerb::Click,
            &SemanticWitness::Unavailable,
            VisualWitness::SpinnerOnlyMasked,
        );
        assert_eq!(
            spinner,
            ContractVerdict::Unconfirmed {
                reason: "spinner_only_motion_masked"
            }
        );

        let canvas_click = verify_effect(
            &ActionVerb::Click,
            &SemanticWitness::Unavailable,
            VisualWitness::RoiPixelsChanged { changed_px: 32 },
        );
        assert!(canvas_click.is_verified());

        let cmd_c = verify_effect(
            &ActionVerb::Key {
                chord: "cmd+c".into(),
            },
            &SemanticWitness::ClipboardSeqChanged,
            VisualWitness::Unchanged,
        );
        assert!(cmd_c.is_verified());
    }

    #[test]
    fn canvas_stroke_and_orbit_contracts_gate_done_cleanly() {
        let (w, h) = (160usize, 120usize);
        let before = vec![100u8; w * h * 4];
        let mut after_flood = before.clone();
        for px in after_flood.chunks_exact_mut(4) {
            px.copy_from_slice(&[230, 80, 150, 255]);
        }
        let roi = super::super::canvas_contract::ViewportRoi {
            x0: 10,
            y0: 10,
            x1: 150,
            y1: 110,
        };
        let spec = super::super::canvas_contract::StrokeContractSpec {
            curve: super::super::canvas_contract::CubicBezier {
                p0: super::super::canvas_contract::Pt { x: 20.0, y: 20.0 },
                p1: super::super::canvas_contract::Pt { x: 60.0, y: 20.0 },
                p2: super::super::canvas_contract::Pt { x: 100.0, y: 80.0 },
                p3: super::super::canvas_contract::Pt { x: 140.0, y: 80.0 },
            },
            brush_radius_px: 3,
            min_channel_delta: 12,
            min_spine_coverage: 0.65,
            max_off_corridor_ratio: 0.35,
            roi,
        };
        let v_no_ink = verify_canvas_stroke_contract(&before, &before, w, h, &spec);
        assert_eq!(
            v_no_ink,
            ContractVerdict::Unconfirmed {
                reason: "canvas_wrong_tool_or_no_ink"
            }
        );
        let v_flood = verify_canvas_stroke_contract(&before, &after_flood, w, h, &spec);
        assert_eq!(
            v_flood,
            ContractVerdict::Contradicted {
                reason: "canvas_off_path_smear_or_flood"
            }
        );
        assert!(matches!(
            evaluate_done_gate(&[v_flood], Some(true)),
            DoneGateVerdict::DoneRejectedNeedsVerify {
                reason: "canvas_off_path_smear_or_flood",
                ..
            }
        ));
        let v_orbit_ok = verify_viewport_orbit_contract(&before, &after_flood, w, h, roi, 0, 12);
        assert!(v_orbit_ok.is_verified());
        let v_orbit_none = verify_viewport_orbit_contract(&before, &before, w, h, roi, 0, 12);
        assert_eq!(
            v_orbit_none,
            ContractVerdict::Unconfirmed {
                reason: "viewport_orbit_no_effect"
            }
        );
    }

    #[test]
    fn done_gate_fail_closes_on_unconfirmed_and_contradicted_steps() {
        let verified = vec![
            ContractVerdict::VerifiedDualWitness {
                summary: "ax_value + roi_pixels".into(),
            },
            ContractVerdict::VerifiedSingleWitness {
                summary: "roi_pixels_click".into(),
            },
        ];
        assert!(matches!(
            evaluate_done_gate(&verified, None),
            DoneGateVerdict::DoneAccepted { .. }
        ));

        let with_unconfirmed = vec![
            verified[0].clone(),
            ContractVerdict::Unconfirmed {
                reason: "no_click_effect_observed",
            },
        ];
        assert_eq!(
            evaluate_done_gate(&with_unconfirmed, None),
            DoneGateVerdict::DoneRejectedNeedsVerify {
                reason: "no_click_effect_observed",
                failed_step: 1
            }
        );
        assert!(matches!(
            evaluate_done_gate(&with_unconfirmed, Some(true)),
            DoneGateVerdict::DoneAccepted { .. }
        ));

        let with_contradiction = vec![
            ContractVerdict::Contradicted {
                reason: "ax_value_mismatch_after_type",
            },
            verified[1].clone(),
        ];
        assert_eq!(
            evaluate_done_gate(&with_contradiction, Some(true)),
            DoneGateVerdict::DoneRejectedNeedsVerify {
                reason: "ax_value_mismatch_after_type",
                failed_step: 0
            }
        );
    }
}
