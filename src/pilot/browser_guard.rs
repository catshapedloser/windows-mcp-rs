//! Multi-Tab Browser Identity & Form-Integrity Guard (`AF-32`).
//!
//! Prevents silent CDP background-automation failure modes in `src/browser.rs`:
//! 1) Wrong-tab or cross-origin redirect input: enforces exact `(tab_id, strict OriginKey)`
//!    before mutating actions, supporting case-insensitive `http`/`https` and IPv6 `[::1]`
//!    while rejecting `javascript:`, `data:`, `file:`, `@` userinfo spoofs, and subdomain spoofs.
//! 2) Silent maxlength truncation, React controlled-input resets, value mismatches, and
//!    missing required fields during `form_fill`, masking BOTH `is_password` and sensitive-
//!    named fields (`password`, `passwd`, `secret`, `token`, `api_key`, `apikey`, `cvv`,
//!    `ssn`, `pin` -> `<masked>`).

#![forbid(unsafe_code)]

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginKey {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl OriginKey {
    /// Parses a strict `http://` or `https://` origin (case-insensitive scheme, IPv6-safe).
    /// Rejects non-web schemes and embedded `@` userinfo spoofs fail-closed.
    pub fn parse_strict(url: &str) -> Result<Self, &'static str> {
        let t = url.trim();
        let (scheme, rest) = if t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://") {
            ("https", &t[8..])
        } else if t.len() >= 7 && t[..7].eq_ignore_ascii_case("http://") {
            ("http", &t[7..])
        } else {
            return Err("disallowed_or_invalid_url_scheme");
        };
        let authority_end = rest
            .find(|c: char| matches!(c, '/' | '?' | '#'))
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty()
            || authority.contains('@')
            || authority.chars().any(char::is_whitespace)
        {
            return Err("invalid_or_spoofed_authority");
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        let (host_raw, port) = if authority.starts_with('[') {
            let close = authority.find(']').ok_or("unclosed_ipv6_bracket")?;
            let host_part = &authority[..=close];
            let tail = &authority[close + 1..];
            if tail.is_empty() {
                (host_part, default_port)
            } else if let Some(p_str) = tail.strip_prefix(':') {
                (
                    host_part,
                    p_str.parse::<u16>().map_err(|_| "invalid_port")?,
                )
            } else {
                return Err("invalid_ipv6_authority");
            }
        } else if let Some(colon) = authority.rfind(':') {
            let p_str = &authority[colon + 1..];
            let p = p_str.parse::<u16>().map_err(|_| "invalid_port")?;
            (&authority[..colon], p)
        } else {
            (authority, default_port)
        };
        let host = host_raw.to_ascii_lowercase();
        if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
            return Err("invalid_origin_host");
        }
        Ok(Self {
            scheme: scheme.to_owned(),
            host,
            port,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabIdentityVerdict {
    Verified,
    Blocked { reason: &'static str },
}

pub fn verify_tab_identity(
    expected_tab_id: &str,
    expected_url: &str,
    live_tab_id: &str,
    live_url: &str,
) -> TabIdentityVerdict {
    if expected_tab_id.trim().is_empty() || expected_tab_id != live_tab_id {
        return TabIdentityVerdict::Blocked {
            reason: "tab_id_mismatch",
        };
    }
    let Ok(exp_origin) = OriginKey::parse_strict(expected_url) else {
        return TabIdentityVerdict::Blocked {
            reason: "invalid_expected_origin",
        };
    };
    let Ok(live_origin) = OriginKey::parse_strict(live_url) else {
        return TabIdentityVerdict::Blocked {
            reason: "disallowed_live_origin",
        };
    };
    if exp_origin != live_origin {
        return TabIdentityVerdict::Blocked {
            reason: "cross_origin_redirect_blocked",
        };
    }
    TabIdentityVerdict::Verified
}

#[derive(Clone, Debug)]
pub struct FormFieldCheck {
    pub field_name: String,
    pub expected_value: String,
    pub observed_value: String,
    pub is_required: bool,
    pub is_password: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormDefect {
    pub field_name: String,
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormIntegrityVerdict {
    Verified { fields_checked: usize },
    Failed { defects: Vec<FormDefect> },
}

fn split_identifier_words(name: &str) -> Vec<String> {
    let bytes = name.as_bytes();
    let mut words = Vec::new();
    let mut cur = String::new();
    for (i, &b) in bytes.iter().enumerate() {
        if !b.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let prev = bytes[i - 1];
            let next = bytes.get(i + 1).copied();
            let camel_rise = prev.is_ascii_lowercase() && b.is_ascii_uppercase();
            let acronym_end = prev.is_ascii_uppercase()
                && b.is_ascii_uppercase()
                && next.is_some_and(|n| n.is_ascii_lowercase());
            let digit_boundary = prev.is_ascii_digit() != b.is_ascii_digit();
            if camel_rise || acronym_end || digit_boundary {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push((b as char).to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

pub fn is_sensitive_field_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if ["password", "passwd", "secret", "token", "api_key", "apikey"]
        .iter()
        .any(|k| low.contains(k))
    {
        return true;
    }
    split_identifier_words(name)
        .iter()
        .any(|w| matches!(w.as_str(), "pin" | "ssn" | "cvv"))
}

/// Verifies every filled form field against post-fill DOM readback. Detects silent
/// maxlength truncation, React controlled-input resets, value mismatches, and missing
/// required values while masking password and sensitive-named fields (`<masked>`).
pub fn verify_form_fill_integrity(checks: &[FormFieldCheck]) -> FormIntegrityVerdict {
    let mut defects = Vec::new();
    for c in checks {
        let exp = c.expected_value.trim();
        let obs = c.observed_value.trim();
        if c.is_required && obs.is_empty() {
            defects.push(FormDefect {
                field_name: c.field_name.clone(),
                kind: "missing_required_value",
                detail: "required field empty after fill".into(),
            });
            continue;
        }
        if exp != obs {
            let kind = if !exp.is_empty() && obs.is_empty() {
                "value_cleared_by_page"
            } else if exp.starts_with(obs) && obs.len() < exp.len() {
                "value_truncated"
            } else {
                "value_mismatch"
            };
            let detail = if c.is_password || is_sensitive_field_name(&c.field_name) {
                format!(
                    "expected len {} != observed len {} (<masked>)",
                    exp.len(),
                    obs.len()
                )
            } else {
                format!("expected '{exp}' != observed '{obs}'")
            };
            defects.push(FormDefect {
                field_name: c.field_name.clone(),
                kind,
                detail,
            });
        }
    }
    if defects.is_empty() {
        FormIntegrityVerdict::Verified {
            fields_checked: checks.len(),
        }
    } else {
        FormIntegrityVerdict::Failed { defects }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_tab_origin_blocks_spoofs_detects_truncation_and_masks_sensitive_fields() {
        assert_eq!(
            verify_tab_identity(
                "tab-1",
                "HTTPS://github.com/org/repo",
                "tab-1",
                "https://github.com:443/org/repo/issues"
            ),
            TabIdentityVerdict::Verified
        );
        assert_eq!(
            verify_tab_identity(
                "tab-2",
                "http://[::1]:8000/a",
                "tab-2",
                "http://[::1]:8000/b"
            ),
            TabIdentityVerdict::Verified
        );

        assert_eq!(
            verify_tab_identity(
                "tab-1",
                "https://github.com/login",
                "tab-1",
                "https://evil-github.com/login"
            ),
            TabIdentityVerdict::Blocked {
                reason: "cross_origin_redirect_blocked"
            }
        );
        assert_eq!(
            verify_tab_identity(
                "tab-1",
                "https://github.com/login",
                "tab-1",
                "https://github.com@evil.com/login"
            ),
            TabIdentityVerdict::Blocked {
                reason: "disallowed_live_origin"
            }
        );
        assert_eq!(
            verify_tab_identity(
                "tab-1",
                "https://github.com/login",
                "tab-1",
                "javascript:alert(1)"
            ),
            TabIdentityVerdict::Blocked {
                reason: "disallowed_live_origin"
            }
        );
        assert_eq!(
            verify_tab_identity(
                "tab-1",
                "https://github.com/a",
                "tab-2",
                "https://github.com/a"
            ),
            TabIdentityVerdict::Blocked {
                reason: "tab_id_mismatch"
            }
        );

        let checks = vec![
            FormFieldCheck {
                field_name: "title".into(),
                expected_value: "Quarterly Budget 2026".into(),
                observed_value: "Quarterly Budge".into(),
                is_required: true,
                is_password: false,
            },
            FormFieldCheck {
                field_name: "api_key".into(),
                expected_value: "SuperSecret!99".into(),
                observed_value: "SuperSecret".into(),
                is_required: true,
                is_password: false,
            },
            FormFieldCheck {
                field_name: "notes".into(),
                expected_value: "OK".into(),
                observed_value: "".into(),
                is_required: false,
                is_password: false,
            },
        ];
        match verify_form_fill_integrity(&checks) {
            FormIntegrityVerdict::Failed { defects } => {
                assert_eq!(defects.len(), 3);
                assert_eq!(defects[0].kind, "value_truncated");
                assert_eq!(defects[1].kind, "value_truncated");
                assert!(!defects[1].detail.contains("SuperSecret"));
                assert!(defects[1].detail.contains("<masked>"));
                assert_eq!(defects[2].kind, "value_cleared_by_page");
            }
            other => panic!("expected Failed defects, got {other:?}"),
        }
    }

    #[test]
    fn short_sensitive_tokens_use_word_boundaries_avoiding_opinion_overmask() {
        for safe in ["opinion", "spinning", "happiness", "shipping_lane"] {
            assert!(!is_sensitive_field_name(safe), "must not over-mask '{safe}'");
        }
        for sensitive in [
            "pin",
            "user_pin",
            "atm-pin",
            "pinCode",
            "userPin",
            "PINCode",
            "card_cvv",
            "cvv2",
            "userSsn",
            "api_key",
        ] {
            assert!(is_sensitive_field_name(sensitive), "must mask '{sensitive}'");
        }
    }
}
