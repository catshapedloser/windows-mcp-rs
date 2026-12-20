//! Zero-Noise AX View Compactor (`AF-25`).
//!
//! Strips empty structural AX wrappers (`AXGroup`, `AXScrollArea`,
//! `AXSplitGroup`, `AXSeparator`, `AXUnknown`, `AXGenericElement`) and default
//! boilerplate attributes (`enabled=true`, `focused=false`, `value=""`) while:
//! 1. Guaranteeing 100% preservation of BOTH `[id:N]` and Pilot's native `#N`
//!    handles.
//! 2. Applying strictly whitespace-bounded role aliasing so compound roles such
//!    as `"AXButtonGroup"` are never mangled.

#![forbid(unsafe_code)]

const EMPTY_WRAPPERS: &[&str] = &[
    "AXGroup",
    "AXSplitGroup",
    "AXScrollArea",
    "AXSeparator",
    "AXUnknown",
    "AXGenericElement",
];

pub fn has_pilot_handle(line: &str) -> bool {
    if line.contains("[id:") {
        return true;
    }
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(')
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
        {
            return true;
        }
    }
    false
}

fn is_empty_wrapper_line(trimmed: &str) -> bool {
    let stripped = trimmed
        .replace("enabled=true", "")
        .replace("focused=false", "")
        .replace("value=\"\"", "");
    let words: Vec<&str> = stripped.split_whitespace().collect();
    words.len() == 1 && EMPTY_WRAPPERS.contains(&words[0])
}

fn alias_role(trimmed: &str) -> String {
    let mut s = trimmed
        .replace(" enabled=true", "")
        .replace(" focused=false", "")
        .replace(" value=\"\"", "");
    for (full, short) in [
        ("AXButton", "btn"),
        ("AXTextField", "field"),
        ("AXStaticText", "txt"),
        ("AXCheckBox", "chk"),
        ("AXMenuItem", "item"),
        ("AXLink", "lnk"),
    ] {
        if let Some(rest) = s.strip_prefix(full) {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                s = format!("{short}{rest}");
                break;
            }
        }
    }
    s
}

/// Compacts AX outline text while guaranteeing 100% preservation of BOTH `[id:N]`
/// and `#N` handles. Returns `(compacted_text, handles_in, handles_out)`.
pub fn compact_ax_outline(raw: &str) -> (String, usize, usize) {
    let mut kept = Vec::new();
    let mut handles_in = 0usize;
    let mut handles_out = 0usize;
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let has_h = has_pilot_handle(t);
        if has_h {
            handles_in += 1;
        }
        if !has_h && is_empty_wrapper_line(t) {
            continue;
        }
        let compact = alias_role(t);
        if has_pilot_handle(&compact) {
            handles_out += 1;
        }
        kept.push(compact);
    }
    (kept.join("\n"), handles_in, handles_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_all_id_and_hash_handles_keeps_button_group_verbatim_and_cuts_over_half() {
        let raw_ax = "\
Active App: Mail
    AXGroup enabled=true focused=false
        AXScrollArea enabled=true
            AXSplitGroup
                AXGroup value=\"\"
                    AXButton [id:1] \"Compose\" enabled=true focused=false
                    AXButtonGroup \"Toolbar\"
                    AXTextField #2 \"Search\" enabled=true value=\"\"
                AXUnknown
                    AXStaticText #3 \"Inbox\" enabled=true
                    AXSeparator
";
        let (compact, h_in, h_out) = compact_ax_outline(raw_ax);
        assert_eq!(h_in, 3);
        assert_eq!(h_out, 3);
        assert!(compact.contains("[id:1]") && compact.contains("#2") && compact.contains("#3"));
        assert!(
            compact.contains("AXButtonGroup \"Toolbar\""),
            "word-boundary aliasing must not mangle AXButtonGroup"
        );
        let saved_pct = 100.0 * (raw_ax.len() - compact.len()) as f64 / raw_ax.len() as f64;
        assert!(
            saved_pct >= 50.0,
            "expected >= 50% byte cut, got {saved_pct:.1}%"
        );
    }
}
