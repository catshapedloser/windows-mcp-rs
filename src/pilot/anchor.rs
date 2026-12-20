//! Self-healing semantic anchor engine (`AF-04`, wired live into `src/mac/tools.rs::labelled()`).
//!
//! Fuses canonical role + token overlap with `EdgePin` geometry and top-3
//! same-row directional `(dx, dy)` landmark triangulation so shifted/renumbered
//! labels heal safely while ambiguous symmetric controls fail closed.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

/// One candidate control observed inside a window.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlSnapshot {
    pub id: u64,
    pub role: String,
    pub name: String,
    pub neighbors: Vec<String>,
    /// Center X normalized to 0.0..=1.0 inside the target window.
    pub norm_x: f32,
    /// Center Y normalized to 0.0..=1.0 inside the target window.
    pub norm_y: f32,
}

impl ControlSnapshot {
    /// Builds a snapshot from screen-space `[x, y, w, h]` control and window rects.
    pub fn from_rect(
        id: u64,
        role: impl Into<String>,
        name: impl Into<String>,
        neighbors: Vec<String>,
        rect: [i32; 4],
        win_rect: [i32; 4],
    ) -> Self {
        let cx = rect[0] as f32 + rect[2] as f32 * 0.5;
        let cy = rect[1] as f32 + rect[3] as f32 * 0.5;
        let ww = (win_rect[2].max(1)) as f32;
        let wh = (win_rect[3].max(1)) as f32;
        let norm_x = ((cx - win_rect[0] as f32) / ww).clamp(0.0, 1.0);
        let norm_y = ((cy - win_rect[1] as f32) / wh).clamp(0.0, 1.0);
        Self {
            id,
            role: role.into(),
            name: name.into(),
            neighbors,
            norm_x,
            norm_y,
        }
    }
}

/// Compact fingerprint captured when a control is first resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlFingerprint {
    pub role: String,
    pub name_words: Vec<String>,
    pub neighbor_words: Vec<String>,
    pub norm_x: f32,
    pub norm_y: f32,
}

impl ControlFingerprint {
    pub fn capture(ctrl: &ControlSnapshot) -> Self {
        let mut neighbor_set = BTreeSet::new();
        for n in &ctrl.neighbors {
            for w in tokenize(n) {
                neighbor_set.insert(w);
            }
        }
        Self {
            role: canonical_role(&ctrl.role),
            name_words: tokenize(&ctrl.name),
            neighbor_words: neighbor_set.into_iter().collect(),
            norm_x: ctrl.norm_x.clamp(0.0, 1.0),
            norm_y: ctrl.norm_y.clamp(0.0, 1.0),
        }
    }
}

/// Thresholds governing when a match is accepted vs rejected as NoMatch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchConfig {
    /// Minimum overall score in 0.0..=1.0 required to accept a candidate.
    pub min_score: f32,
    /// Minimum separation between rank-1 and rank-2 scores to avoid guessing.
    pub min_margin: f32,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            min_score: 0.55,
            min_margin: 0.12,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoMatchReason {
    EmptyCandidates,
    RoleMismatch,
    BelowThreshold,
    AmbiguousTie,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnchorMatch {
    Found {
        id: u64,
        score: f32,
        margin: f32,
    },
    NoMatch {
        reason: NoMatchReason,
        best_id: Option<u64>,
        best_score: f32,
        margin: f32,
    },
}

/// Normalizes AX or web role names into canonical families.
pub fn canonical_role(raw: &str) -> String {
    let clean = raw
        .trim()
        .to_ascii_lowercase()
        .replace("ax", "")
        .replace('_', " ");
    let compact: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    match compact.as_str() {
        "button" | "push button" | "pop up button" | "popup button" => "button".into(),
        "text field" | "textfield" | "text area" | "textarea" | "search field" | "input" => {
            "text_field".into()
        }
        "link" | "hyperlink" => "link".into(),
        "check box" | "checkbox" => "checkbox".into(),
        "radio button" | "radio" => "radio".into(),
        "menu item" | "menuitem" => "menu_item".into(),
        "tab" | "tab item" => "tab".into(),
        "row" | "outline row" | "table row" | "list item" => "row".into(),
        "static text" | "text" | "heading" | "label" => "text".into(),
        other => other.to_owned(),
    }
}

fn tokenize(text: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for tok in text
        .to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        set.insert(tok.to_owned());
    }
    set.into_iter().collect()
}

fn overlap_similarity(a: &[String], b: &[String]) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let set_a: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    let inter = set_a.intersection(&set_b).count() as f32;
    let union = set_a.union(&set_b).count() as f32;
    let jaccard = inter / union;
    // Also credit containment when a label is slightly expanded (e.g. "Submit" -> "Submit Order").
    let min_len = (set_a.len().min(set_b.len())) as f32;
    let containment = inter / min_len;
    (0.65 * jaccard + 0.35 * containment).clamp(0.0, 1.0)
}

/// Scores one candidate against a captured fingerprint in 0.0..=1.0.
/// Returns 0.0 immediately if canonical roles do not match.
pub fn score_candidate(fp: &ControlFingerprint, cand: &ControlSnapshot) -> f32 {
    if canonical_role(&cand.role) != fp.role {
        return 0.0;
    }
    let cand_name_words = tokenize(&cand.name);
    let name_sim = overlap_similarity(&fp.name_words, &cand_name_words);

    let mut cand_neighbors = BTreeSet::new();
    for n in &cand.neighbors {
        for w in tokenize(n) {
            cand_neighbors.insert(w);
        }
    }
    let cand_neighbor_vec: Vec<String> = cand_neighbors.into_iter().collect();
    let neighbor_sim = if fp.neighbor_words.is_empty() && cand_neighbor_vec.is_empty() {
        0.5
    } else {
        overlap_similarity(&fp.neighbor_words, &cand_neighbor_vec)
    };

    let dx = (fp.norm_x - cand.norm_x.clamp(0.0, 1.0)).abs();
    let dy = (fp.norm_y - cand.norm_y.clamp(0.0, 1.0)).abs();
    let dist = (dx * dx + dy * dy).sqrt();
    let pos_sim = (1.0 - (dist / 1.4142135)).clamp(0.0, 1.0);

    // Weighted combination: name dominates, neighbors disambiguate duplicates, position breaks ties.
    (0.50 * name_sim + 0.30 * neighbor_sim + 0.20 * pos_sim).clamp(0.0, 1.0)
}

/// Finds the best matching control in `candidates`, or returns a clear `NoMatch`.
pub fn find_anchor(
    fp: &ControlFingerprint,
    candidates: &[ControlSnapshot],
    cfg: MatchConfig,
) -> AnchorMatch {
    if candidates.is_empty() {
        return AnchorMatch::NoMatch {
            reason: NoMatchReason::EmptyCandidates,
            best_id: None,
            best_score: 0.0,
            margin: 0.0,
        };
    }

    let mut scored: Vec<(f32, u64)> = candidates
        .iter()
        .map(|c| (score_candidate(fp, c), c.id))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let (best_score, best_id) = scored[0];
    let second_score = scored.get(1).map_or(0.0, |s| s.0);
    let margin = (best_score - second_score).max(0.0);

    if best_score == 0.0 {
        return AnchorMatch::NoMatch {
            reason: NoMatchReason::RoleMismatch,
            best_id: None,
            best_score: 0.0,
            margin: 0.0,
        };
    }
    if best_score < cfg.min_score {
        return AnchorMatch::NoMatch {
            reason: NoMatchReason::BelowThreshold,
            best_id: Some(best_id),
            best_score,
            margin,
        };
    }
    if scored.len() > 1 && margin < cfg.min_margin {
        return AnchorMatch::NoMatch {
            reason: NoMatchReason::AmbiguousTie,
            best_id: Some(best_id),
            best_score,
            margin,
        };
    }
    AnchorMatch::Found {
        id: best_id,
        score: best_score,
        margin,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl AnchorRect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn center(self) -> (f64, f64) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

#[derive(Clone, Debug)]
pub struct AnchorElement {
    pub id: u64,
    pub role: String,
    pub name: String,
    pub rect: AnchorRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgePin {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Proportional,
}

#[derive(Clone, Debug)]
pub struct DirectionalLandmark {
    pub role: String,
    pub name_tokens: Vec<String>,
    pub dx: f64,
    pub dy: f64,
    pub weight: f64,
}

#[derive(Clone, Debug)]
pub struct HybridAnchor {
    pub original_id: u64,
    pub role: String,
    pub name_tokens: Vec<String>,
    pub rel_x: f64,
    pub rel_y: f64,
    pub pin: EdgePin,
    pub pin_dx: f64,
    pub pin_dy: f64,
    pub landmarks: Vec<DirectionalLandmark>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HybridResolveResult {
    Healed { id: u64, score: f64, margin: f64 },
    Refused { reason: &'static str, best_score: f64, margin: f64 },
}

fn hybrid_token_sim(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.5;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let sa: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let sb: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    let inter = sa.intersection(&sb).count() as f64;
    let union = sa.union(&sb).count() as f64;
    let min_l = sa.len().min(sb.len()) as f64;
    (0.65 * (inter / union) + 0.35 * (inter / min_l)).clamp(0.0, 1.0)
}

/// Captures a hybrid `EdgePin` + top-3 same-row directional `(dx, dy)` landmark anchor.
pub fn capture_hybrid_anchor(
    win: AnchorRect,
    target_idx: usize,
    elements: &[AnchorElement],
) -> HybridAnchor {
    let tgt = &elements[target_idx];
    let (cx, cy) = tgt.rect.center();
    let rel_x = ((cx - win.x) / win.w.max(1.0)).clamp(0.0, 1.0);
    let rel_y = ((cy - win.y) / win.h.max(1.0)).clamp(0.0, 1.0);

    let left_d = (cx - win.x).max(0.0);
    let right_d = ((win.x + win.w) - cx).max(0.0);
    let top_d = (cy - win.y).max(0.0);
    let bottom_d = ((win.y + win.h) - cy).max(0.0);
    let edge_margin = 160.0;

    let (pin, pin_dx, pin_dy) = if left_d <= edge_margin && top_d <= edge_margin {
        (EdgePin::TopLeft, left_d, top_d)
    } else if right_d <= edge_margin && top_d <= edge_margin {
        (EdgePin::TopRight, right_d, top_d)
    } else if left_d <= edge_margin && bottom_d <= edge_margin {
        (EdgePin::BottomLeft, left_d, bottom_d)
    } else if right_d <= edge_margin && bottom_d <= edge_margin {
        (EdgePin::BottomRight, right_d, bottom_d)
    } else {
        (EdgePin::Proportional, rel_x, rel_y)
    };

    let tgt_role = canonical_role(&tgt.role);
    let tgt_tokens = tokenize(&tgt.name);

    let mut ranked: Vec<(f64, DirectionalLandmark)> = elements
        .iter()
        .enumerate()
        .filter(|(i, el)| {
            *i != target_idx
                && !el.name.trim().is_empty()
                && !(canonical_role(&el.role) == tgt_role && tokenize(&el.name) == tgt_tokens)
        })
        .map(|(_, el)| {
            let (nx, ny) = el.rect.center();
            let dx = nx - cx;
            let dy = ny - cy;
            let eff_dist = (dx * dx + (dy * 3.0) * (dy * 3.0)).sqrt();
            let weight = 1.0 / (1.0 + eff_dist / 80.0);
            (
                eff_dist,
                DirectionalLandmark {
                    role: canonical_role(&el.role),
                    name_tokens: tokenize(&el.name),
                    dx,
                    dy,
                    weight,
                },
            )
        })
        .collect();
    ranked.sort_by(|a, b| a.0.total_cmp(&b.0));

    HybridAnchor {
        original_id: tgt.id,
        role: tgt_role,
        name_tokens: tgt_tokens,
        rel_x,
        rel_y,
        pin,
        pin_dx,
        pin_dy,
        landmarks: ranked.into_iter().take(3).map(|(_, lm)| lm).collect(),
    }
}

fn expected_hybrid_pos(anchor: &HybridAnchor, win: AnchorRect) -> (f64, f64) {
    match anchor.pin {
        EdgePin::TopLeft => (win.x + anchor.pin_dx, win.y + anchor.pin_dy),
        EdgePin::TopRight => (win.x + win.w - anchor.pin_dx, win.y + anchor.pin_dy),
        EdgePin::BottomLeft => (win.x + anchor.pin_dx, win.y + win.h - anchor.pin_dy),
        EdgePin::BottomRight => (win.x + win.w - anchor.pin_dx, win.y + win.h - anchor.pin_dy),
        EdgePin::Proportional => (win.x + anchor.rel_x * win.w, win.y + anchor.rel_y * win.h),
    }
}

/// Resolves a drifted/renumbered element enforcing strict `canonical_role`
/// equality + `min_score` + `min_margin` (`>= 0.12`) ambiguity refusal (`AF-04`).
pub fn resolve_hybrid(
    anchor: &HybridAnchor,
    new_win: AnchorRect,
    candidates: &[AnchorElement],
    min_score: f64,
    min_margin: f64,
) -> HybridResolveResult {
    let diag = new_win.w.hypot(new_win.h).max(1.0);
    let (exp_x, exp_y) = expected_hybrid_pos(anchor, new_win);
    let unnamed = anchor.name_tokens.is_empty();

    let mut scored: Vec<(f64, u64)> = Vec::new();
    for cand in candidates {
        if canonical_role(&cand.role) != anchor.role {
            continue;
        }
        let (cx, cy) = cand.rect.center();
        let cand_tokens = tokenize(&cand.name);
        let name_s = hybrid_token_sim(&anchor.name_tokens, &cand_tokens);

        let pos_err = (cx - exp_x).hypot(cy - exp_y);
        let pos_s = (-pos_err / (diag * 0.25)).exp();

        let mut lm_num = 0.0;
        let mut lm_den = 0.0;
        for lm in &anchor.landmarks {
            lm_den += lm.weight;
            let mut best_lm = 0.0_f64;
            for other in candidates {
                if other.id == cand.id || canonical_role(&other.role) != lm.role {
                    continue;
                }
                let nsim = hybrid_token_sim(&lm.name_tokens, &tokenize(&other.name));
                if nsim < 0.6 {
                    continue;
                }
                let (ox, oy) = other.rect.center();
                let vec_err = ((ox - cx) - lm.dx).hypot((oy - cy) - lm.dy);
                let vec_s = (-vec_err / 60.0).exp();
                best_lm = best_lm.max(nsim * vec_s);
            }
            lm_num += lm.weight * best_lm;
        }
        let lm_s = if lm_den > 0.0 { lm_num / lm_den } else { 0.5 };

        let total = if unnamed {
            0.10 * name_s + 0.65 * lm_s + 0.25 * pos_s
        } else {
            0.45 * name_s + 0.30 * lm_s + 0.25 * pos_s
        };
        scored.push((total.clamp(0.0, 1.0), cand.id));
    }

    if scored.is_empty() {
        return HybridResolveResult::Refused {
            reason: "role_mismatch",
            best_score: 0.0,
            margin: 0.0,
        };
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let (best_score, best_id) = scored[0];
    let second_score = scored.get(1).map_or(0.0, |x| x.0);
    let margin = (best_score - second_score).max(0.0);

    if best_score < min_score {
        return HybridResolveResult::Refused {
            reason: "below_threshold",
            best_score,
            margin,
        };
    }
    if scored.len() > 1 && margin < min_margin {
        return HybridResolveResult::Refused {
            reason: "ambiguous_tie",
            best_score,
            margin,
        };
    }
    HybridResolveResult::Healed {
        id: best_id,
        score: best_score,
        margin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reacquires_renumbered_and_shifted_control() {
        let win = [100, 100, 1000, 800];
        let orig = ControlSnapshot::from_rect(
            14,
            "AXButton",
            "Place Order",
            vec!["Total $42.00".into(), "Cancel".into()],
            [700, 620, 140, 36],
            win,
        );
        let fp = ControlFingerprint::capture(&orig);

        // Screen reshuffles: banner pushes controls down 90 px and IDs renumber.
        let reshuffled = vec![
            ControlSnapshot::from_rect(
                81,
                "button",
                "Cancel",
                vec!["Total $42.00".into(), "Place Order".into()],
                [540, 710, 100, 36],
                win,
            ),
            ControlSnapshot::from_rect(
                98,
                "button",
                "Place Order",
                vec!["Total $42.00".into(), "Cancel".into()],
                [700, 710, 140, 36],
                win,
            ),
        ];

        match find_anchor(&fp, &reshuffled, MatchConfig::default()) {
            AnchorMatch::Found { id, score, margin } => {
                assert_eq!(id, 98);
                assert!(score > 0.90, "expected high score, got {score}");
                assert!(margin > 0.20, "expected clear margin, got {margin}");
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn reacquires_slightly_reworded_button() {
        let win = [0, 0, 1200, 800];
        let orig = ControlSnapshot::from_rect(
            5,
            "button",
            "Submit",
            vec!["Quantity".into(), "Reset".into()],
            [600, 500, 100, 32],
            win,
        );
        let fp = ControlFingerprint::capture(&orig);

        let next = vec![
            ControlSnapshot::from_rect(
                21,
                "button",
                "Reset",
                vec!["Quantity".into()],
                [480, 500, 90, 32],
                win,
            ),
            ControlSnapshot::from_rect(
                22,
                "button",
                "Submit Order",
                vec!["Quantity".into(), "Reset".into()],
                [600, 540, 130, 32],
                win,
            ),
        ];

        match find_anchor(&fp, &next, MatchConfig::default()) {
            AnchorMatch::Found { id, score, .. } => {
                assert_eq!(id, 22);
                assert!(score >= 0.75, "got {score}");
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    #[test]
    fn disambiguates_duplicate_labels_using_neighbors() {
        let fp = ControlFingerprint::capture(&ControlSnapshot {
            id: 10,
            role: "button".into(),
            name: "Edit".into(),
            neighbors: vec!["Shipping Address".into(), "Austin TX".into()],
            norm_x: 0.85,
            norm_y: 0.60,
        });

        let candidates = vec![
            ControlSnapshot {
                id: 31,
                role: "button".into(),
                name: "Edit".into(),
                neighbors: vec!["Billing Address".into(), "Visa 4242".into()],
                norm_x: 0.85,
                norm_y: 0.30,
            },
            ControlSnapshot {
                id: 32,
                role: "button".into(),
                name: "Edit".into(),
                neighbors: vec!["Shipping Address".into(), "Austin TX".into()],
                norm_x: 0.85,
                norm_y: 0.65,
            },
        ];

        match find_anchor(&fp, &candidates, MatchConfig::default()) {
            AnchorMatch::Found { id, margin, .. } => {
                assert_eq!(id, 32);
                assert!(margin >= 0.15, "expected neighbor separation, got {margin}");
            }
            other => panic!("expected Found(32), got {other:?}"),
        }
    }

    #[test]
    fn returns_no_match_when_control_disappeared() {
        let fp = ControlFingerprint::capture(&ControlSnapshot {
            id: 7,
            role: "button".into(),
            name: "Confirm Delete".into(),
            neighbors: vec!["Warning".into()],
            norm_x: 0.5,
            norm_y: 0.5,
        });

        let unrelated = vec![
            ControlSnapshot {
                id: 1,
                role: "text field".into(),
                name: "Confirm Delete".into(),
                neighbors: vec!["Warning".into()],
                norm_x: 0.5,
                norm_y: 0.5,
            },
            ControlSnapshot {
                id: 2,
                role: "button".into(),
                name: "Back to Inbox".into(),
                neighbors: vec!["Search".into()],
                norm_x: 0.1,
                norm_y: 0.1,
            },
        ];

        match find_anchor(&fp, &unrelated, MatchConfig::default()) {
            AnchorMatch::NoMatch { reason, .. } => {
                assert_eq!(reason, NoMatchReason::BelowThreshold);
            }
            other => panic!("expected NoMatch(BelowThreshold), got {other:?}"),
        }
    }

    #[test]
    fn returns_no_match_on_ambiguous_tie() {
        let fp = ControlFingerprint::capture(&ControlSnapshot {
            id: 3,
            role: "button".into(),
            name: "Open".into(),
            neighbors: vec!["Item".into()],
            norm_x: 0.5,
            norm_y: 0.5,
        });

        let ties = vec![
            ControlSnapshot {
                id: 40,
                role: "button".into(),
                name: "Open".into(),
                neighbors: vec!["Item".into()],
                norm_x: 0.5,
                norm_y: 0.48,
            },
            ControlSnapshot {
                id: 41,
                role: "button".into(),
                name: "Open".into(),
                neighbors: vec!["Item".into()],
                norm_x: 0.5,
                norm_y: 0.52,
            },
        ];

        match find_anchor(&fp, &ties, MatchConfig::default()) {
            AnchorMatch::NoMatch { reason, .. } => {
                assert_eq!(reason, NoMatchReason::AmbiguousTie);
            }
            other => panic!("expected NoMatch(AmbiguousTie), got {other:?}"),
        }
    }

    #[test]
    fn empty_and_wrong_role_return_clear_no_match() {
        let fp = ControlFingerprint::capture(&ControlSnapshot {
            id: 1,
            role: "button".into(),
            name: "Save".into(),
            neighbors: vec![],
            norm_x: 0.5,
            norm_y: 0.5,
        });
        assert!(matches!(
            find_anchor(&fp, &[], MatchConfig::default()),
            AnchorMatch::NoMatch { reason: NoMatchReason::EmptyCandidates, .. }
        ));
        let wrong_role = vec![ControlSnapshot {
            id: 2,
            role: "static text".into(),
            name: "Save".into(),
            neighbors: vec![],
            norm_x: 0.5,
            norm_y: 0.5,
        }];
        assert!(matches!(
            find_anchor(&fp, &wrong_role, MatchConfig::default()),
            AnchorMatch::NoMatch { reason: NoMatchReason::RoleMismatch, .. }
        ));
    }

    #[test]
    fn hybrid_anchor_heals_unnamed_banner_shift_topright_resize_and_refuses_twins() {
        let win0 = AnchorRect::new(0.0, 0.0, 1000.0, 700.0);
        let mk_form = |y_shift: f64, id_off: u64, banner: bool| -> Vec<AnchorElement> {
            let mut out = Vec::new();
            if banner {
                out.push(AnchorElement {
                    id: 1,
                    role: "AXStaticText".into(),
                    name: "Promo banner applied".into(),
                    rect: AnchorRect::new(40.0, 80.0, 500.0, 44.0),
                });
                out.push(AnchorElement {
                    id: 2,
                    role: "AXTextField".into(),
                    name: String::new(),
                    rect: AnchorRect::new(200.0, 130.0, 260.0, 32.0),
                });
            }
            for (i, (lbl, base_y)) in [("Email", 180.0), ("Phone", 230.0), ("Quantity", 280.0)]
                .iter()
                .enumerate()
            {
                let y = base_y + y_shift;
                out.push(AnchorElement {
                    id: 10 + id_off + (i as u64) * 2,
                    role: "AXStaticText".into(),
                    name: (*lbl).into(),
                    rect: AnchorRect::new(40.0, y, 120.0, 28.0),
                });
                out.push(AnchorElement {
                    id: 11 + id_off + (i as u64) * 2,
                    role: "AXTextField".into(),
                    name: String::new(),
                    rect: AnchorRect::new(180.0, y, 260.0, 28.0),
                });
            }
            out
        };

        let before = mk_form(0.0, 0, false);
        let anchor = capture_hybrid_anchor(win0, 3, &before); // Phone input id=13
        let after = mk_form(90.0, 5, true); // Phone input is now id=18
        match resolve_hybrid(&anchor, win0, &after, 0.60, 0.12) {
            HybridResolveResult::Healed { id, score, margin } => {
                assert_eq!(id, 18);
                assert!(score > 0.75 && margin >= 0.25);
            }
            other => panic!("expected healed Phone id=18, got {other:?}"),
        }

        // TopRight toolbar button survives 900 -> 1920 horizontal resize.
        let narrow = AnchorRect::new(0.0, 0.0, 900.0, 600.0);
        let wide = AnchorRect::new(0.0, 0.0, 1920.0, 600.0);
        let narrow_els = vec![
            AnchorElement { id: 1, role: "AXButton".into(), name: "Share".into(), rect: AnchorRect::new(810.0, 24.0, 64.0, 28.0) },
            AnchorElement { id: 2, role: "AXButton".into(), name: "Settings".into(), rect: AnchorRect::new(730.0, 24.0, 72.0, 28.0) },
        ];
        let wide_els = vec![
            AnchorElement { id: 41, role: "AXButton".into(), name: "Share".into(), rect: AnchorRect::new(1830.0, 24.0, 64.0, 28.0) },
            AnchorElement { id: 42, role: "AXButton".into(), name: "Settings".into(), rect: AnchorRect::new(1750.0, 24.0, 72.0, 28.0) },
        ];
        let share_anchor = capture_hybrid_anchor(narrow, 0, &narrow_els);
        assert_eq!(share_anchor.pin, EdgePin::TopRight);
        assert!(matches!(
            resolve_hybrid(&share_anchor, wide, &wide_els, 0.60, 0.12),
            HybridResolveResult::Healed { id: 41, .. }
        ));

        // Symmetric Delete twins must refuse (ambiguous_tie), never guess.
        let twins = vec![
            AnchorElement { id: 100, role: "AXButton".into(), name: "Delete".into(), rect: AnchorRect::new(400.0, 300.0, 80.0, 30.0) },
            AnchorElement { id: 101, role: "AXButton".into(), name: "Delete".into(), rect: AnchorRect::new(400.0, 336.0, 80.0, 30.0) },
        ];
        let del_anchor = capture_hybrid_anchor(win0, 0, &twins);
        let shifted_twins = vec![
            AnchorElement { id: 200, role: "AXButton".into(), name: "Delete".into(), rect: AnchorRect::new(400.0, 316.0, 80.0, 30.0) },
            AnchorElement { id: 201, role: "AXButton".into(), name: "Delete".into(), rect: AnchorRect::new(400.0, 320.0, 80.0, 30.0) },
        ];
        assert!(matches!(
            resolve_hybrid(&del_anchor, win0, &shifted_twins, 0.60, 0.12),
            HybridResolveResult::Refused { reason: "ambiguous_tie", .. }
        ));
    }
}
