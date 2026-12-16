//! Only text from a complete, unambiguous "write" field may reach the
//! editor. Decode JSON escapes before showing any prefix, including a
//! split surrogate pair. Reconcile the entire final response separately.
use crate::pilot::context_access::private_text;
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) const LIMIT: usize = 16_384;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    action: String,
    body: String,
}
pub(super) fn schema() -> Value {
    json!({"type":"object","properties":{
        "action":{"type":"string","enum":["write","decline"]},
        "body":{"type":"string"}
    },"required":["action","body"],"additionalProperties":false})
}
fn can_write(body: &str) -> bool {
    body.len() <= LIMIT
        && !body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
        && !private_text(body)
}
pub(super) fn declined(raw: &str) -> bool {
    serde_json::from_str::<Reply>(raw).is_ok_and(|r| r.action == "decline" && r.body.is_empty())
}
pub(super) fn complete(raw: &str) -> Result<String, &'static str> {
    let r: Reply =
        serde_json::from_str(raw).map_err(|_| "The draft was cut off. Check the open document.")?;
    if r.action != "write" || r.body.trim().is_empty() {
        return Err("The agent didn’t provide text for this document.");
    }
    if !can_write(&r.body) {
        return Err("I couldn’t safely put this response into the document.");
    }
    Ok(r.body)
}
fn start(mut s: &str) -> Option<&str> {
    for key in [
        "{",
        "\"action\"",
        ":",
        "\"write\"",
        ",",
        "\"body\"",
        ":",
        "\"",
    ] {
        s = s.trim_start().strip_prefix(key)?;
    }
    Some(s)
}
pub(super) fn prefix(raw: &str) -> Option<String> {
    let s = start(raw)?;
    if s.len() > LIMIT * 6 + 8 {
        return None;
    }
    let mut iter = s.char_indices();
    let mut out = String::with_capacity(s.len().min(LIMIT));
    while let Some((pos, ch)) = iter.next() {
        match ch {
            '"' => break,
            '\\' => {
                let Some((_, esc)) = iter.next() else { break };
                if esc == 'u' {
                    let Some(part) = s.get(pos + 2..pos + 6) else {
                        break;
                    };
                    let high = u16::from_str_radix(part, 16).ok()?;
                    let width = if (0xd800..=0xdbff).contains(&high) {
                        12
                    } else {
                        6
                    };
                    let Some(escape) = s.get(pos..pos + width) else {
                        break;
                    };
                    let scalar: String = serde_json::from_str(&format!("\"{escape}\"")).ok()?;
                    out.push_str(&scalar);
                    iter.nth(width - 3)?;
                } else {
                    out.push(match esc {
                        'n' => '\n',
                        't' => '\t',
                        '\\' | '/' | '"' => esc,
                        _ => return None,
                    });
                }
            }
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    (!out.is_empty() && can_write(&out)).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_legal_unicode_split_is_a_prefix_of_the_final_text() {
        let raw = r#" { "action" : "write", "body" : "One \u2014 fee\n€\tpath\\name: \"yes\"\n\uD83C\uDF07" }"#;
        let result = complete(raw).unwrap();
        let mut seen = String::new();
        for (n, _) in raw.char_indices() {
            if let Some(p) = prefix(&raw[..n]) {
                assert!(p.starts_with(&seen));
                assert!(result.starts_with(&p));
                seen = p;
            }
        }
        assert_eq!(seen, result);
    }
    #[test]
    fn no_tool_or_denial_text_enters_an_editor() {
        for s in [
            r#"{"action":"decline","body":"No"}"#,
            r#"{"body":"Wrong"}"#,
            r#"{"action":"write","body":"\u0000"}"#,
            r#"{"action":"rename","body":"Try it"}"#,
        ] {
            assert!(prefix(s).is_none());
            assert!(complete(s).is_err())
        }
    }
}
