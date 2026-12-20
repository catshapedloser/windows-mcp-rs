//! Compacts Accessibility (AX) tree outlines before local-model prefill while
//! preserving 100% of clickable `[id:N]` handles, headers, URLs, and values.
//!
//! Adapted from the verified harvested `ax_view_compact.rs` module and wired
//! directly into `translate.rs::user()` and `translate.rs::answered()` so local
//! Holo4 prefills skip empty container wrappers, redundant defaults, deep
//! indentation, duplicate consecutive static text lines, and `(x,y) ` coords.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxCompactConfig {
    pub alias_roles: bool,
    pub drop_empty_wrappers: bool,
    pub strip_coords: bool,
    pub strip_default_attrs: bool,
    pub max_indent_depth: usize,
    pub dedup_static_lines: bool,
}

impl Default for AxCompactConfig {
    fn default() -> Self {
        Self {
            alias_roles: true,
            drop_empty_wrappers: true,
            strip_coords: true,
            strip_default_attrs: true,
            max_indent_depth: 1,
            dedup_static_lines: true,
        }
    }
}

/// Compacts `raw` with default settings for local-model prompt prefill.
/// Only compacts text that looks like an Accessibility outline (`[id:N]`
/// handles, `AX*` roles, or snapshot headers) so plain prose/notes pass
/// through unchanged (coordinate-stripped only). Preserves every `[id:N]`
/// handle; if an unexpected edge case ever loses a handle, falls back safely
/// to coordinate-stripped `raw`.
pub fn compact_for_model(raw: &str) -> String {
    if !looks_like_ax_view(raw) {
        return strip_coords(raw);
    }
    let compacted = compact_ax_view(raw, AxCompactConfig::default());
    if audit_handles_preserved(raw, &compacted) {
        compacted
    } else {
        strip_coords(raw)
    }
}

fn looks_like_ax_view(raw: &str) -> bool {
    if raw.contains("[id:") {
        return true;
    }
    raw.lines().any(|raw_line| {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let line = strip_coords(trimmed);
        if is_header_line(&line) {
            return true;
        }
        let first = line.split_whitespace().next().unwrap_or("");
        first.len() >= 4
            && first.starts_with("AX")
            && first.as_bytes()[2].is_ascii_uppercase()
            && first.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

pub fn compact_ax_view(raw: &str, cfg: AxCompactConfig) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut prev_static: Option<String> = None;

    for raw_line in raw.lines() {
        let leading_spaces = raw_line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let has_handle = trimmed.contains("[id:");
        let mut line = if cfg.strip_coords {
            strip_coords(trimmed)
        } else {
            trimmed.to_owned()
        };

        if cfg.strip_default_attrs {
            line = strip_default_attributes(&line);
        }

        if is_header_line(&line) {
            prev_static = None;
            out_lines.push(line);
            continue;
        }

        if cfg.drop_empty_wrappers && !has_handle && is_empty_wrapper_or_decorative(&line) {
            continue;
        }

        if cfg.alias_roles {
            line = alias_leading_role(&line);
        }

        let clean = collapse_spaces(&line);
        if clean.is_empty() {
            continue;
        }

        if cfg.dedup_static_lines && !has_handle {
            if prev_static.as_deref() == Some(clean.as_str()) {
                continue;
            }
            prev_static = Some(clean.clone());
        } else {
            prev_static = None;
        }

        let depth = (leading_spaces / 2).min(cfg.max_indent_depth);
        if depth > 0 {
            let mut indented = String::with_capacity(depth + clean.len());
            for _ in 0..depth {
                indented.push(' ');
            }
            indented.push_str(&clean);
            out_lines.push(indented);
        } else {
            out_lines.push(clean);
        }
    }

    out_lines.join("\n")
}

pub fn extract_handles(text: &str) -> BTreeSet<u64> {
    let mut set = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find("[id:") {
        let after = &rest[pos + 4..];
        if let Some(end) = after.find(']') {
            if let Ok(n) = after[..end].parse::<u64>() {
                set.insert(n);
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    set
}

pub fn audit_handles_preserved(raw: &str, compacted: &str) -> bool {
    extract_handles(raw) == extract_handles(compacted)
}

fn is_header_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.starts_with("active app:")
        || lower.starts_with("app:")
        || lower.starts_with("window:")
        || lower.starts_with("url:")
        || lower.starts_with("title:")
        || lower.starts_with("live view")
        || lower.starts_with("front window")
        || lower.starts_with("screenshot ")
}

fn is_empty_wrapper_or_decorative(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let first_raw = parts.next().unwrap_or("");
    let first_tok = first_raw.to_ascii_lowercase();
    let is_container_role = matches!(
        first_tok.as_str(),
        "axgroup"
            | "group"
            | "axsplitgroup"
            | "splitgroup"
            | "axscrollarea"
            | "scrollarea"
            | "axlayoutarea"
            | "axseparator"
            | "separator"
            | "divider"
            | "spacer"
            | "axunknown"
            | "unknown"
            | "axtoolbar"
            | "toolbar"
            | "aximage"
            | "image"
            | "axwebarea"
            | "webarea"
    );
    if !is_container_role {
        return false;
    }
    if let Some((_, after_q)) = line.split_once('"') {
        if let Some((quoted, _)) = after_q.split_once('"') {
            if !quoted.trim().is_empty() {
                return false;
            }
        }
    }
    // Preserve prose lines that merely begin with "Group ...", "Image ...", "Unknown ...", etc.
    // A true empty container wrapper has only empty quotes or key=value attributes after the role.
    parts.all(|tok| tok == "\"\"" || tok.contains('='))
}

fn alias_leading_role(line: &str) -> String {
    let mut parts = line.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("");
    // Keep Pilot's already-short lowercase role names ("button", "textfield", etc.)
    // readable for existing prompts/tests, and shorten verbose AX* prefixes.
    let alias = match first.to_ascii_lowercase().as_str() {
        "axbutton" => "button",
        "axstatictext" => "text",
        "axtextfield" => "textfield",
        "axtextarea" => "textarea",
        "axcheckbox" => "checkbox",
        "axradiobutton" => "radio",
        "axmenuitem" => "menuitem",
        "axpopupbutton" => "popup",
        "axlink" => "link",
        "axrow" => "row",
        "axtab" => "tab",
        "axgroup" => "group",
        "axheading" => "heading",
        "aximage" => "image",
        _ => first,
    };
    if rest.is_empty() {
        alias.to_owned()
    } else {
        format!("{alias} {rest}")
    }
}

fn strip_default_attributes(line: &str) -> String {
    let mut out = line.to_owned();
    for noise in [
        " enabled=true",
        " focused=false",
        " selected=false",
        " disabled=false",
        " value=\"\"",
        " title=\"\"",
        " desc=\"\"",
    ] {
        out = out.replace(noise, "");
    }
    out
}

fn collapse_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn strip_coords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('(') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        match after.split_once(") ").filter(|(inside, _)| {
            inside
                .split_once(',')
                .is_some_and(|(x, y)| x.trim().parse::<i64>().is_ok() && y.trim().parse::<i64>().is_ok())
        }) {
            Some((_, tail)) => rest = tail,
            None => {
                out.push('(');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_ax_wrappers_and_preserves_all_handles_and_headers() {
        let mut raw = String::from("Window: Safari | Billing\nURL: https://example.com\n");
        for i in 0..20 {
            raw.push_str("  AXGroup enabled=true focused=false value=\"\"\n");
            raw.push_str("    AXScrollArea enabled=true\n");
            raw.push_str(&format!(
                "      ({},{}) AXButton \"Row {i}\" enabled=true focused=false [id:{i}]\n",
                100 + i,
                200 + i * 24
            ));
            raw.push_str("      AXStaticText \"Ready\" enabled=true\n");
            raw.push_str("      AXStaticText \"Ready\" enabled=true\n");
            raw.push_str("      AXSeparator enabled=true\n");
        }
        let out = compact_for_model(&raw);
        assert!(audit_handles_preserved(&raw, &out));
        assert!(out.contains("Window: Safari | Billing"));
        assert!(out.contains("URL: https://example.com"));
        assert!(!out.contains("AXGroup"));
        assert!(!out.contains("enabled=true"));
        assert!(out.contains("button \"Row 19\" [id:19]"));
        assert!(out.len() * 2 < raw.len(), "expected >50% shrink: {} vs {}", out.len(), raw.len());
    }

    #[test]
    fn keeps_named_group_and_non_coord_parens() {
        let raw = "  AXGroup \"Billing Summary\"\n  (640,420) button \"Send (beta)\" [id:10]";
        let out = compact_for_model(raw);
        assert!(out.contains("group \"Billing Summary\""));
        assert!(out.contains("button \"Send (beta)\" [id:10]"));
        assert!(!out.contains("640,420"));
    }

    #[test]
    fn preserves_plain_prose_and_container_word_sentences() {
        let prose = "Image failed to load.\nGroup the tabs by project\nUnknown error on step 3\nClick \"Submit\" enabled=true\nClick \"Submit\" enabled=true";
        assert_eq!(compact_for_model(prose), prose);

        let mixed = "Window: Notes\n  AXGroup enabled=true\n  Image failed to load.\n  Group the tabs by project\n  (10,20) button \"Save\" [id:1]";
        let out = compact_for_model(mixed);
        assert!(!out.contains("AXGroup"));
        assert!(out.contains("Image failed to load."));
        assert!(out.contains("Group the tabs by project"));
        assert!(out.contains("button \"Save\" [id:1]"));
    }
}
