use base64::Engine;
use serde_json::Value;

pub fn rand_token(nbytes: usize) -> String {
    let mut b = vec![0u8; nbytes];
    getrandom::getrandom(&mut b).expect("rng");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub fn sha256_b64url(s: &[u8]) -> String {
    use sha2::Digest;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(s))
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64()
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

/// Accepts JSON bools and "true"/"false"/"1"/"0" strings (the Python schemas allow both).
pub fn arg_bool(args: &Value, k: &str, default: bool) -> bool {
    match args.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => default,
    }
}

pub fn arg_str(args: &Value, k: &str) -> Option<String> {
    match args.get(k) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(v) => Some(v.to_string()),
    }
}

pub fn arg_i64(args: &Value, k: &str) -> Option<i64> {
    match args.get(k) {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn arg_f64(args: &Value, k: &str) -> Option<f64> {
    match args.get(k) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Parses a [x, y] array or a "x,y" / "[x, y]" / "(x, y)" string.
pub fn parse_point(v: Option<&Value>) -> Option<(i32, i32)> {
    match v? {
        Value::Array(a) if a.len() >= 2 => Some((a[0].as_f64()? as i32, a[1].as_f64()? as i32)),
        Value::String(s) => {
            let t: String = s.chars().filter(|c| !matches!(c, '[' | ']' | '(' | ')' | ' ')).collect();
            if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(s) {
                return parse_point(Some(&Value::Array(a)));
            }
            let mut it = t.split(',');
            Some((it.next()?.trim().parse::<f64>().ok()? as i32, it.next()?.trim().parse::<f64>().ok()? as i32))
        }
        _ => None,
    }
}

/// Snapshot(full_values=true): field values are shown whole and exactly (set per call on the worker thread).
pub static FULL_VALUES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn full_values() -> bool {
    FULL_VALUES.load(std::sync::atomic::Ordering::Relaxed)
}

/// A field value for the element list: cut at 200 characters unless full_values is on.
pub fn field_value(raw: &str, cleaned: String) -> String {
    if full_values() { raw.to_string() } else { truncate_chars(&cleaned, 200) }
}

/// `[value:"..."]` rendering: exact (escaped) with full_values, else compact.
pub fn render_value(v: &str) -> String {
    if full_values() { format!("  [value:{v:?}]") } else { format!("  [value:\"{}\"]", v.replace('"', "'")) }
}

pub fn truncate_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push('…');
        t
    }
}

pub fn clean_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        let c = if c.is_whitespace() || c.is_control() { ' ' } else { c };
        if c == ' ' {
            if !prev_space && !out.is_empty() { out.push(' '); }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    let t = out.trim_end();
    truncate_chars(t, 160)
}

/// Simple text table matching the Python server's tabulate-like layout.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut w: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let pad = |s: &str, n: usize| format!("{s}{}", " ".repeat(n.saturating_sub(s.chars().count())));
    let mut out = String::new();
    out.push_str(&headers.iter().enumerate().map(|(i, h)| pad(h, w[i])).collect::<Vec<_>>().join("  "));
    out.push('\n');
    out.push_str(&w.iter().map(|n| "-".repeat(*n)).collect::<Vec<_>>().join("  "));
    out.push('\n');
    for r in rows {
        out.push_str(r.iter().enumerate().map(|(i, c)| pad(c, w[i])).collect::<Vec<_>>().join("  ").trim_end());
        out.push('\n');
    }
    out
}

pub fn fuzzy_score(hay: &str, needle: &str) -> i32 {
    let h = hay.to_lowercase();
    let n = needle.to_lowercase();
    let n = n.trim();
    if n.is_empty() { return 0; }
    if h == n { return 1000; }
    if h.starts_with(n) { return 800; }
    if h.contains(n) { return 600 - (h.len() as i32 - n.len() as i32).min(200); }
    let toks: Vec<&str> = n.split_whitespace().collect();
    let hit = toks.iter().filter(|t| h.contains(*t)).count();
    if hit == 0 { return 0; }
    (300 * hit / toks.len()) as i32
}
