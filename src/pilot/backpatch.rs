//! Async System-2 Shadow Backpatch Auditor & Reversible Field Ledger (`AF-16`).
//!
//! Records every reversible labeled field write (`fill`/`pick`) performed during
//! the active request. Right before any irreversible commit line (`Send`,
//! `Submit`, `Pay`, `Delete`, `hold`, `key cmd+return`) executes, `audit_ledger_before_commit`
//! audits unverified entries against the settled final request:
//! - Catches classic English ASR teen/tens homophones (`13..19 <-> 30..90`),
//!   adjacent digit transpositions (`254 -> 245`), and 1-edit same-domain email
//!   handle slips (`pam@globex.com -> sam@globex.com`).
//! - Synthesizes surgical `in <win>` + `fill #<label> <fixed>` backpatches in place.
//! - Strictly refuses ambiguous multi-number prompts (zero false silent edits).

#![forbid(unsafe_code)]
#![allow(dead_code)]

/// One reversible field write performed during the active job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub seq: u64,
    pub window: Option<u32>,
    pub label: Option<u64>,
    pub verb: String,
    pub value: String,
    pub verified: bool,
}

/// Surgical System-2 fix synthesized before an irreversible commit barrier (`AF-16`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowFix {
    pub seq: u64,
    pub window: Option<u32>,
    pub label: u64,
    pub old_value: String,
    pub new_value: String,
    pub reason: &'static str,
    pub act_lines: Vec<String>,
}

/// In-memory transaction ledger for the active request.
#[derive(Default, Debug)]
pub struct Ledger {
    next_seq: u64,
    entries: Vec<Entry>,
}

impl Ledger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_line(&mut self, window: Option<u32>, line: &str) -> Option<u64> {
        let (verb, rest) = line.trim().split_once(' ')?;
        let (label, value) = match verb {
            "fill" => {
                let (id, val) = rest.split_once(' ').unwrap_or((rest, ""));
                let id = id.strip_prefix('#')?.parse::<u64>().ok()?;
                (Some(id), val.to_owned())
            }
            "pick" => {
                let (id, val) = rest.split_once(' ')?;
                let id = id.strip_prefix('#')?.parse::<u64>().ok()?;
                (Some(id), val.trim().to_owned())
            }
            "type" => (None, rest.to_owned()),
            _ => return None,
        };
        self.next_seq += 1;
        let seq = self.next_seq;
        self.entries.push(Entry {
            seq,
            window,
            label,
            verb: verb.to_owned(),
            value,
            verified: false,
        });
        if self.entries.len() > 64 {
            let drop_n = self.entries.len() - 64;
            self.entries.drain(..drop_n);
        }
        Some(seq)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn unverified_count(&self) -> usize {
        self.entries.iter().filter(|e| !e.verified).count()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn audit_before_commit(&mut self, final_request: &str) -> Vec<ShadowFix> {
        audit_ledger_before_commit(final_request, &mut self.entries)
    }
}

/// Classic English ASR teen/tens confusion pairs (e.g. "15" <-> "50").
pub fn asr_number_twin(val: &str) -> Option<&'static str> {
    match val.trim() {
        "13" => Some("30"),
        "30" => Some("13"),
        "14" => Some("40"),
        "40" => Some("14"),
        "15" => Some("50"),
        "50" => Some("15"),
        "16" => Some("60"),
        "60" => Some("16"),
        "17" => Some("70"),
        "70" => Some("17"),
        "18" => Some("80"),
        "80" => Some("18"),
        "19" => Some("90"),
        "90" => Some("19"),
        _ => None,
    }
}

fn extract_numbers(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .map(|s| s.trim_matches('.'))
        .filter(|s| !s.is_empty() && s.bytes().any(|b| b.is_ascii_digit()))
        .map(str::to_owned)
        .collect()
}

fn extract_emails(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                matches!(c, ',' | '.' | ';' | ':' | '"' | '\'' | '(' | ')')
            })
        })
        .filter(|w| w.contains('@') && w.split('@').count() == 2)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

fn is_adjacent_transposition(a: &str, b: &str) -> bool {
    let ba = a.as_bytes();
    let bb = b.as_bytes();
    if ba.len() != bb.len() || ba.len() < 3 || ba == bb {
        return false;
    }
    let diffs: Vec<usize> = (0..ba.len()).filter(|&i| ba[i] != bb[i]).collect();
    diffs.len() == 2
        && diffs[1] == diffs[0] + 1
        && ba[diffs[0]] == bb[diffs[1]]
        && ba[diffs[1]] == bb[diffs[0]]
}

fn is_single_sub(a: &str, b: &str) -> bool {
    let ba = a.as_bytes();
    let bb = b.as_bytes();
    if ba.len() != bb.len() || ba.len() < 3 {
        return false;
    }
    ba.iter().zip(bb.iter()).filter(|(x, y)| x != y).count() == 1
}

/// Audits all unverified labeled entries against `final_request` before a commit
/// barrier (`Send`, `Submit`, `Pay`, `Delete`). Synthesizes surgical fixes ONLY
/// when an unambiguous mismatch is proven and `readback_matches` confirms the
/// field still holds `old_value`.
pub fn audit_ledger_before_commit_with_readback<F>(
    final_request: &str,
    entries: &mut [Entry],
    mut readback_matches: F,
) -> Vec<ShadowFix>
where
    F: FnMut(Option<u32>, u64, &str) -> bool,
{
    let req_nums = extract_numbers(final_request);
    let req_emails = extract_emails(final_request);
    let mut fixes = Vec::new();

    for entry in entries.iter_mut() {
        if entry.verified {
            continue;
        }
        let Some(label) = entry.label else {
            continue;
        };
        let typed = entry.value.trim().to_owned();

        if typed.contains('@') {
            let typed_low = typed.to_ascii_lowercase();
            if req_emails.contains(&typed_low) {
                entry.verified = true;
                continue;
            }
            let (t_local, t_dom) = typed_low.split_once('@').unwrap_or(("", ""));
            let matches: Vec<&String> = req_emails
                .iter()
                .filter(|em| {
                    em.split_once('@')
                        .is_some_and(|(rl, rd)| rd == t_dom && is_single_sub(t_local, rl))
                })
                .collect();
            if matches.len() == 1 && readback_matches(entry.window, label, &typed) {
                let fixed = matches[0].clone();
                let mut act_lines = Vec::new();
                if let Some(w) = entry.window {
                    act_lines.push(format!("in {w}"));
                }
                act_lines.push(format!("fill #{label} {fixed}"));
                entry.value = fixed.clone();
                entry.verified = true;
                fixes.push(ShadowFix {
                    seq: entry.seq,
                    window: entry.window,
                    label,
                    old_value: typed,
                    new_value: fixed,
                    reason: "email_single_char_slip",
                    act_lines,
                });
            }
            continue;
        }

        if !typed.is_empty() && typed.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            if req_nums.iter().any(|n| n == &typed) {
                entry.verified = true;
                continue;
            }
            if let Some(twin) = asr_number_twin(&typed) {
                if req_nums.iter().any(|n| n == twin) && readback_matches(entry.window, label, &typed)
                {
                    let fixed = twin.to_owned();
                    let mut act_lines = Vec::new();
                    if let Some(w) = entry.window {
                        act_lines.push(format!("in {w}"));
                    }
                    act_lines.push(format!("fill #{label} {fixed}"));
                    entry.value = fixed.clone();
                    entry.verified = true;
                    fixes.push(ShadowFix {
                        seq: entry.seq,
                        window: entry.window,
                        label,
                        old_value: typed,
                        new_value: fixed,
                        reason: "asr_teen_tens_twin",
                        act_lines,
                    });
                    continue;
                }
            }
            let trans: Vec<&String> = req_nums
                .iter()
                .filter(|n| is_adjacent_transposition(&typed, n))
                .collect();
            if trans.len() == 1 && readback_matches(entry.window, label, &typed) {
                let fixed = trans[0].clone();
                let mut act_lines = Vec::new();
                if let Some(w) = entry.window {
                    act_lines.push(format!("in {w}"));
                }
                act_lines.push(format!("fill #{label} {fixed}"));
                entry.value = fixed.clone();
                entry.verified = true;
                fixes.push(ShadowFix {
                    seq: entry.seq,
                    window: entry.window,
                    label,
                    old_value: typed,
                    new_value: fixed,
                    reason: "adjacent_digit_transposition",
                    act_lines,
                });
            }
        }
    }
    fixes
}

pub fn audit_ledger_before_commit(final_request: &str, entries: &mut [Entry]) -> Vec<ShadowFix> {
    audit_ledger_before_commit_with_readback(final_request, entries, |_, _, _| true)
}

/// True when an `act` line represents an irreversible commit that should run
/// System-2 shadow auditing before firing.
pub fn is_commit_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with("hold ") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "key cmd+return" | "key cmd+enter" | "key command+return"
    ) {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("click \"") {
        let label = rest.trim_end_matches('"');
        return matches!(
            label,
            "send"
                | "submit"
                | "pay"
                | "buy"
                | "purchase"
                | "delete"
                | "post"
                | "publish"
                | "checkout"
                | "confirm"
        );
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_lines_are_flagged_for_the_verification_barrier() {
        assert!(is_commit_line("hold 5 Send the email"));
        assert!(is_commit_line("click \"Send\""));
        assert!(is_commit_line("click \"Submit\""));
        assert!(is_commit_line("key cmd+return"));
        assert!(!is_commit_line("fill #4 15"));
        assert!(!is_commit_line("click #4"));
    }

    #[test]
    fn shadow_auditor_catches_15_vs_50_transposition_email_and_refuses_ambiguous() {
        let mut ledger = Ledger::new();
        ledger.record_line(Some(42), "fill #7 50");
        ledger.record_line(Some(42), "fill #8 pam@globex.com");
        ledger.record_line(Some(42), "fill #9 254");
        let req = "Order quantity 15 for sam@globex.com under code 245 and submit";
        let fixes = ledger.audit_before_commit(req);
        assert_eq!(fixes.len(), 3);
        assert_eq!(
            (
                fixes[0].old_value.as_str(),
                fixes[0].new_value.as_str(),
                fixes[0].reason
            ),
            ("50", "15", "asr_teen_tens_twin")
        );
        assert_eq!(
            (
                fixes[1].old_value.as_str(),
                fixes[1].new_value.as_str(),
                fixes[1].reason
            ),
            ("pam@globex.com", "sam@globex.com", "email_single_char_slip")
        );
        assert_eq!(
            (
                fixes[2].old_value.as_str(),
                fixes[2].new_value.as_str(),
                fixes[2].reason
            ),
            ("254", "245", "adjacent_digit_transposition")
        );
        assert_eq!(fixes[0].act_lines, vec!["in 42", "fill #7 15"]);
        assert_eq!(ledger.unverified_count(), 0);

        let mut ambig = Ledger::new();
        ambig.record_line(Some(10), "fill #3 50");
        ambig.record_line(Some(10), "fill #4 999");
        let no_fixes = ambig.audit_before_commit("Set discount 15 on order of 50 units");
        assert!(no_fixes.is_empty());

        let mut stale = Ledger::new();
        stale.record_line(Some(10), "fill #7 50");
        let skipped = audit_ledger_before_commit_with_readback(
            "Order quantity 15",
            &mut stale.entries,
            |_, _, _| false,
        );
        assert!(skipped.is_empty());
    }
}
