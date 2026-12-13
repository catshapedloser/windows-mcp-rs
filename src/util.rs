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

/// Lock a std::sync::Mutex without panicking on poison.
pub fn lock_or_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Reap a detached child process on a background thread so Unix never accumulates `<defunct>` zombies.
pub fn reap_in_background(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("child-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Structure-aware truncation: preserves valid JSON or keeps 45% head + 55% tail line-aligned
/// so compiler errors, stack traces, and test summaries are never chopped off.
pub fn smart_truncate(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars || max_chars < 64 {
        return truncate_chars(s, max_chars);
    }
    let trimmed = s.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if let Ok(compact) = serde_json::to_string(&val) {
                if compact.chars().count() <= max_chars {
                    return compact;
                }
            }
            fn trim_val(v: Value, depth: usize) -> Value {
                match v {
                    Value::Array(arr) if arr.len() > 24 => {
                        let omitted = arr.len() - 20;
                        let mut out: Vec<Value> = arr.into_iter().take(20).map(|x| trim_val(x, depth + 1)).collect();
                        out.push(serde_json::json!({"_truncated_items": omitted}));
                        Value::Array(out)
                    }
                    Value::Array(arr) => Value::Array(arr.into_iter().map(|x| trim_val(x, depth + 1)).collect()),
                    Value::Object(map) => Value::Object(map.into_iter().map(|(k, x)| (k, trim_val(x, depth + 1))).collect()),
                    Value::String(st) if depth > 0 && st.chars().count() > 400 => Value::String(truncate_chars(&st, 400)),
                    other => other,
                }
            }
            if let Ok(pruned) = serde_json::to_string(&trim_val(val, 0)) {
                if pruned.chars().count() <= max_chars {
                    return pruned;
                }
            }
        }
    }
    let head_budget = (max_chars as f64 * 0.45) as usize;
    let tail_budget = max_chars.saturating_sub(head_budget + 80);
    let chars: Vec<char> = s.chars().collect();
    let mut head_end = head_budget.min(chars.len());
    if let Some(nl) = chars[..head_end].iter().rposition(|&c| c == '\n') {
        if nl > head_end / 2 {
            head_end = nl;
        }
    }
    let mut tail_start = chars.len().saturating_sub(tail_budget);
    if let Some(nl) = chars[tail_start..].iter().position(|&c| c == '\n') {
        if tail_start + nl + 1 < chars.len() {
            tail_start += nl + 1;
        }
    }
    if tail_start <= head_end {
        return truncate_chars(s, max_chars);
    }
    let omitted_chars = tail_start - head_end;
    let omitted_lines = chars[head_end..tail_start].iter().filter(|&&c| c == '\n').count();
    let head: String = chars[..head_end].iter().collect();
    let tail: String = chars[tail_start..].iter().collect();
    format!("{head}\n... [truncated {omitted_chars} chars / {omitted_lines} lines] ...\n{tail}")
}

/// 64-bit perceptual difference hash (dHash) over an 8x9 grayscale grid sampled from BGRA pixels.
/// Hamming distance <= 2 means visually identical frame.
pub fn dhash_bgra(bgra: &[u8], w: u32, h: u32) -> u64 {
    if w < 9 || h < 8 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return 0;
    }
    let mut grid = [0u16; 9 * 8];
    for gy in 0..8usize {
        let py = (gy * (h as usize - 1)) / 7;
        for gx in 0..9usize {
            let px = (gx * (w as usize - 1)) / 8;
            let idx = (py * (w as usize) + px) * 4;
            let b = bgra[idx] as u16;
            let g = bgra[idx + 1] as u16;
            let r = bgra[idx + 2] as u16;
            grid[gy * 9 + gx] = (r * 77 + g * 150 + b * 29) >> 8;
        }
    }
    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..8usize {
        for gx in 0..8usize {
            if grid[gy * 9 + gx] > grid[gy * 9 + gx + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}
