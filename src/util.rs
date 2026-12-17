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

/// `Snapshot(find=...)`: the UI tree lines saying any of the words, each under its window and
/// with what sits inside it. The read already stored the ids, so `label=` still works.
pub fn find_in_view(text: &str, find: &str) -> String {
    const LINES: usize = 60;
    const INSIDE: usize = 8;
    let words = find_words(find);
    let Some((head, tree)) = text.split_once("\nUI Tree:\n").filter(|_| !words.is_empty()) else {
        return text.to_string();
    };
    let head = head.split("\nOpened Windows:").next().unwrap_or(head).trim_end();
    let (mut window, mut inside, mut room) = (None, None, 0);
    let (mut found, mut kept, mut more) = (String::new(), 0, 0);
    for line in tree.lines() {
        if line.trim().is_empty() || line.starts_with("label= takes") || line.starts_with("Use [id:N]") {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        if depth == 0 {
            window = Some(line);
        }
        let low = line.to_lowercase();
        let hit = words.iter().any(|w| starts_a_word(&low, w));
        let child = inside.is_some_and(|d| depth > d);
        if hit {
            (inside, room) = (Some(depth), INSIDE);
        } else if !child {
            inside = None;
        }
        if !hit && (!child || room == 0) {
            continue;
        }
        if !hit {
            room -= 1;
        }
        if kept == LINES {
            more += 1;
            continue;
        }
        if let Some(title) = window.take().filter(|w| *w != line) {
            found.push_str(title);
            found.push('\n');
        }
        found.push_str(line);
        found.push('\n');
        kept += 1;
    }
    let words = words.join(", ");
    if found.is_empty() {
        return format!("{head}\n\nNothing in the UI tree says: {words}. Read without find for everything.\n");
    }
    if more > 0 {
        found.push_str(&format!("... {more} more lines; use narrower words, or window_handle= for one whole window.\n"));
    }
    format!("{head}\n\nUI Tree (only lines saying: {words}):\n{found}label= takes [id:N].\n")
}

/// On a busy desktop most of a read is windows nobody asked about. Each window after the front
/// one keeps its top, its bottom and anything you can type in, and says how to get the rest.
/// Windows named in `keep` (the app being worked in) stay whole. Small reads are left alone.
pub fn fold_background(text: &str, keep: &[String]) -> String {
    const BUSY: usize = 8_000;
    const TOP: usize = 24;
    const BOTTOM: usize = 10;
    const FIELDS: usize = 6;
    let Some((head, tree)) = text.split_once("\nUI Tree:\n").filter(|(_, tree)| tree.len() > BUSY) else {
        return text.to_string();
    };
    let depth = |l: &str| l.len() - l.trim_start().len();
    let lines: Vec<&str> = tree.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let (mut at, mut front) = (0, true);
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        out.push(line.to_string());
        if depth(line) != 1 || !line.trim_start().starts_with("window ") {
            continue;
        }
        let end = lines[at..].iter().position(|l| depth(l) <= 1).map_or(lines.len(), |n| at + n);
        let inside = &lines[at..end];
        at = end;
        let in_hand = keep.iter().any(|name| line.trim_start()["window \"".len()..].starts_with(name.as_str()));
        if std::mem::take(&mut front) || in_hand || inside.len() <= TOP + BOTTOM + FIELDS {
            out.extend(inside.iter().map(|l| l.to_string()));
            continue;
        }
        let middle = &inside[TOP..inside.len() - BOTTOM];
        let typable = |l: &&&str| l.contains("[focused]") || l.contains("[action: type]") || l.contains("text field") || l.contains("text entry area");
        let kept: Vec<&str> = middle.iter().filter(typable).take(FIELDS).copied().collect();
        out.extend(inside[..TOP].iter().map(|l| l.to_string()));
        out.push(format!("  ... {} lines of this window are not shown: find=\"words\", or window_handle from the list above reads it all.", middle.len() - kept.len()));
        out.extend(kept.iter().map(|l| l.to_string()));
        out.extend(inside[inside.len() - BOTTOM..].iter().map(|l| l.to_string()));
    }
    format!("{head}\nUI Tree:\n{}", out.join("\n"))
}

/// The words of a find, split at commas. "1,100" stays one number.
fn find_words(find: &str) -> Vec<String> {
    let chars: Vec<char> = find.chars().collect();
    let digit = |at: usize| chars.get(at).is_some_and(char::is_ascii_digit);
    let mut words = vec![String::new()];
    for (at, &c) in chars.iter().enumerate() {
        if c == ',' && !(at > 0 && digit(at - 1) && digit(at + 1)) {
            words.push(String::new());
        } else if let Some(word) = words.last_mut() {
            word.push(c);
        }
    }
    words.iter().map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect()
}

/// "wi" finds "Wi-Fi" and "with" but not "switch". Scripts without spaces match anywhere.
fn starts_a_word(line: &str, word: &str) -> bool {
    let anywhere = !word.starts_with(|c: char| c.is_ascii_alphanumeric());
    line.match_indices(word).any(|(at, _)| anywhere || !line[..at].ends_with(|c: char| c.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod find_tests {
    use super::find_in_view;

    const VIEW: &str = "Cursor Position: (1, 2)\nFocused Window:\nMail\n\nOpened Windows:\nNotes\n\nUI Tree:\nwindow \"Inbox\"\n (1,1) button \"Reply\" [id:1]\n row \"Invoice.pdf\"\n  (2,2) button \"Open\" [id:2]\n (3,3) button \"Archive\" [id:3]\nwindow \"Notes\"\n (4,4) text \"invoice draft\"\n\nlabel= takes [id:N]; loc= takes (x,y).\n";

    #[test]
    fn keeps_matches_with_their_window_and_insides() {
        let out = find_in_view(VIEW, "invoice, nothing");
        assert_eq!(
            out,
            "Cursor Position: (1, 2)\nFocused Window:\nMail\n\nUI Tree (only lines saying: invoice, nothing):\nwindow \"Inbox\"\n row \"Invoice.pdf\"\n  (2,2) button \"Open\" [id:2]\nwindow \"Notes\"\n (4,4) text \"invoice draft\"\nlabel= takes [id:N].\n"
        );
        let window = find_in_view(VIEW, "inbox");
        assert_eq!(window.matches("window \"Inbox\"").count(), 1);
        assert!(window.contains("Archive") && !window.contains("invoice draft"));
    }

    #[test]
    fn matches_the_start_of_words() {
        assert!(find_in_view(VIEW, "voice").contains("Nothing"));
        assert!(find_in_view(VIEW, "chive").contains("Nothing"));
        assert!(find_in_view(VIEW, "chive, .pdf").contains("Invoice.pdf"));
        assert!(super::starts_a_word("\u{4fdd}\u{5b58}\u{6587}\u{4ef6}", "\u{6587}\u{4ef6}"));
    }

    #[test]
    fn only_windows_behind_the_front_one_are_folded() {
        let rows = |name: &str, n: usize| (0..n).map(|i| format!("  (1,{i}) text \"{name} row {i} with enough words to weigh something\"\n")).collect::<String>();
        let back = rows("back", 30) + "  (9,9) text entry area [id:7]\n" + &rows("late", 60);
        let view = format!("Cursor: (1, 2)\n\nUI Tree:\ndesktop\n window \"Front\"\n{} window \"Back\"\n{back} dock \"Dock\"\n  (2,2) button \"Trash\"\n\nlabel= takes [id:N].\n", rows("front", 80));
        let out = super::fold_background(&view, &[]);
        assert!(super::fold_background(&view, &["Back".to_string()]).contains("back row 29"), "the window being worked in stays whole");
        assert!(out.contains("front row 79"), "the front window stays whole");
        assert!(out.contains("back row 23") && !out.contains("back row 24"));
        assert!(out.contains("text entry area [id:7]"), "a field in the middle is kept");
        assert!(out.contains("late row 59") && !out.contains("late row 49"));
        assert!(out.contains("56 lines of this window are not shown"));
        assert!(out.ends_with(" dock \"Dock\"\n  (2,2) button \"Trash\"\n\nlabel= takes [id:N].\n"));
        let small = "h\nUI Tree:\ndesktop\n window \"A\"\n window \"B\"\n  (1,1) text \"x\"\n";
        assert_eq!(super::fold_background(small, &[]), small);
    }

    #[test]
    fn a_number_keeps_its_commas() {
        assert_eq!(super::find_words("1,100,869, Save,2 items"), ["1,100,869", "save", "2 items"]);
    }

    #[test]
    fn a_reader_thread_keeps_full_values() {
        super::FULL_VALUES.sync_scope(true, || {
            let seen = std::thread::scope(|s| {
                let bare = s.spawn(super::full_values).join().unwrap();
                (bare, s.spawn(super::carrying(super::full_values)).join().unwrap())
            });
            assert_eq!(seen, (false, true));
        });
    }

    #[test]
    fn says_when_nothing_matches_and_leaves_other_text_alone() {
        assert!(find_in_view(VIEW, "zebra").contains("Nothing in the UI tree says: zebra."));
        assert_eq!(find_in_view(VIEW, " , "), VIEW);
        assert_eq!(find_in_view("no tree here", "a"), "no tree here");
    }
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

// Snapshot(full_values=true): field values are shown whole and exactly (set per call on the worker thread).
tokio::task_local!{pub static FULL_VALUES: bool;}

pub fn full_values() -> bool {
    FULL_VALUES.try_with(|flag|*flag).unwrap_or(false)
}

/// `full_values` is task local, so a new thread starts without it. Call this on the parent and
/// run what it returns on the child.
pub fn carrying<R>(work: impl FnOnce() -> R) -> impl FnOnce() -> R {
    let full = full_values();
    move || FULL_VALUES.sync_scope(full, work)
}

/// A field value for the element list: cut at 200 characters unless full_values is on.
pub fn field_value(raw: &str, cleaned: String) -> String {
    if full_values() { raw.to_string() } else { truncate_chars(&cleaned, 200) }
}

/// `[value:"..."]` rendering: exact (escaped) with full_values, else compact.
pub fn render_value(v: &str) -> String {
    if full_values() { format!(" [value:{v:?}]") } else { format!(" [value:\"{}\"]", v.replace('"', "'")) }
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

/// A window title no longer than `max` characters. The middle goes: the start says what
/// it is and the end says which app, and one long title would pad every row beside it.
pub fn clip_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let tail = max / 3;
    let head: String = s.chars().take(max - tail - 1).collect();
    let end: String = s.chars().skip(n - tail).collect();
    format!("{head}\u{2026}{end}")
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


/// Fast adaptive polling schedule for WaitFor: 10ms -> 20ms -> 40ms -> 80ms cap.
/// Detects rapid UI state transitions within ~10ms instead of wasting 200-500ms on fixed sleeps,
/// while capping idle polling at 80ms for longer waits.
#[derive(Debug, Clone, Copy)]
pub struct AdaptivePoll {
    cur_ms: u64,
    cap_ms: u64,
}

impl AdaptivePoll {
    pub const INITIAL_MS: u64 = 10;
    pub const DEFAULT_CAP_MS: u64 = 80;

    /// Builds an adaptive poll schedule from an optional `interval` parameter (in seconds).
    /// Caps at 80ms so coarse schema/caller defaults (e.g. 0.25s-0.5s) never waste hundreds of ms,
    /// while honoring smaller explicit caps down to 10ms.
    pub fn from_interval_secs(interval_secs: Option<f64>) -> Self {
        let cap_ms = match interval_secs {
            Some(s) if s.is_finite() && s > 0.0 => {
                ((s * 1000.0).round() as u64).clamp(Self::INITIAL_MS, Self::DEFAULT_CAP_MS)
            }
            _ => Self::DEFAULT_CAP_MS,
        };
        Self { cur_ms: Self::INITIAL_MS.min(cap_ms), cap_ms }
    }

    /// Returns the next sleep duration (clamped to `remaining`) and advances the backoff (x2 up to `cap_ms`).
    pub fn next_delay(&mut self, remaining: std::time::Duration) -> std::time::Duration {
        let d = std::time::Duration::from_millis(self.cur_ms).min(remaining);
        self.cur_ms = self.cur_ms.saturating_mul(2).min(self.cap_ms);
        d
    }
}

#[cfg(test)]
mod adaptive_poll_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn test_adaptive_poll_default_ramp_and_cap() {
        for input in [None, Some(0.25), Some(0.5), Some(2.0), Some(-1.0), Some(f64::NAN)] {
            let mut p = AdaptivePoll::from_interval_secs(input);
            let rem = Duration::from_secs(10);
            assert_eq!(p.next_delay(rem), Duration::from_millis(10));
            assert_eq!(p.next_delay(rem), Duration::from_millis(20));
            assert_eq!(p.next_delay(rem), Duration::from_millis(40));
            assert_eq!(p.next_delay(rem), Duration::from_millis(80));
            assert_eq!(p.next_delay(rem), Duration::from_millis(80));
        }
    }

    #[test]
    fn test_adaptive_poll_honors_smaller_explicit_cap_and_remaining() {
        let mut p = AdaptivePoll::from_interval_secs(Some(0.05));
        let rem = Duration::from_secs(10);
        assert_eq!(p.next_delay(rem), Duration::from_millis(10));
        assert_eq!(p.next_delay(rem), Duration::from_millis(20));
        assert_eq!(p.next_delay(rem), Duration::from_millis(40));
        assert_eq!(p.next_delay(rem), Duration::from_millis(50));
        assert_eq!(p.next_delay(rem), Duration::from_millis(50));

        // Never overshoots remaining timeout budget
        assert_eq!(p.next_delay(Duration::from_millis(12)), Duration::from_millis(12));
    }

    #[test]
    fn test_adaptive_poll_fast_transition_detection_latency() {
        let start = Instant::now();
        let ready_at = Duration::from_millis(12);
        let mut poll = AdaptivePoll::from_interval_secs(Some(0.25));
        let mut polls = 0usize;
        loop {
            polls += 1;
            if start.elapsed() >= ready_at {
                break;
            }
            let d = poll.next_delay(Duration::from_secs(1));
            std::thread::sleep(d);
        }
        let elapsed_ms = start.elapsed().as_millis();
        // Transition at 12ms should be caught on the 2nd or 3rd poll (~10-30ms), never ~250ms.
        assert!(u128::from(elapsed_ms) < time_limit(100), "expected fast detection (<100ms), got {elapsed_ms}ms after {polls} polls");
        assert!(polls >= 2);
    }
}


/// Parses a Linux application launch command safely without `sh -c`, rejecting shell metacharacters
/// outside quotes, control/backtick/subshell tokens everywhere, and direct shell interpreters.
pub fn parse_safe_launch_cmd(raw: &str) -> Result<(String, Vec<String>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("App name cannot be empty".into());
    }
    const ALWAYS_FORBIDDEN: &[char] = &['\0', '\n', '\r', '`'];
    if let Some(bad) = trimmed.chars().find(|c| ALWAYS_FORBIDDEN.contains(c)) {
        return Err(format!(
            "Refused unsafe character '{bad}' in launch command (sh -c disabled)"
        ));
    }
    if trimmed.contains("$(") {
        return Err("Refused unsafe subshell token '$(' in launch command (sh -c disabled)".into());
    }
    const UNQUOTED_FORBIDDEN: &[char] = &[';', '&', '|', '$', '(', ')', '<', '>'];
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in trimmed.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if UNQUOTED_FORBIDDEN.contains(&ch) => {
                return Err(format!(
                    "Refused unsafe shell metacharacter '{ch}' in launch command (sh -c disabled)"
                ));
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("Unterminated quote in launch command".into());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err("App name cannot be empty".into());
    }
    let bin = parts.remove(0);
    let bin_base_raw = std::path::Path::new(&bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&bin)
        .to_ascii_lowercase();
    let bin_base = bin_base_raw
        .strip_suffix(".exe")
        .or_else(|| bin_base_raw.strip_suffix(".cmd"))
        .or_else(|| bin_base_raw.strip_suffix(".bat"))
        .or_else(|| bin_base_raw.strip_suffix(".com"))
        .unwrap_or(&bin_base_raw);
    const BLOCKED_EXACT: &[&str] = &[
        "sh", "bash", "dash", "zsh", "fish", "csh", "tcsh", "ksh",
        "env", "osascript", "pwsh", "powershell", "cmd", "xargs",
        "awk", "gawk", "mawk", "nawk", "swift", "expect",
        "nohup", "nice", "timeout", "sudo", "doas", "ssh", "busybox",
        "wscript", "cscript", "mshta",
    ];
    const BLOCKED_VERSIONED_PREFIXES: &[&str] = &[
        "python", "perl", "ruby", "node", "php", "lua",
    ];
    let is_versioned_blocked = BLOCKED_VERSIONED_PREFIXES.iter().any(|pref| {
        if let Some(rest) = bin_base.strip_prefix(pref) {
            rest.is_empty()
                || rest
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '_')
        } else {
            false
        }
    });
    if BLOCKED_EXACT.contains(&bin_base) || is_versioned_blocked {
        return Err(format!(
            "Refused shell interpreter '{bin}' in launch command (sh -c disabled)"
        ));
    }
    Ok((bin, parts))
}


/// Timing limits are tuned on real Macs. Hosted CI machines are several times
/// slower and noisy, so tests give them room there.
#[cfg(test)]
pub(crate) fn time_limit(tuned: u128) -> u128 {
    if std::env::var_os("CI").is_some() { tuned * 5 } else { tuned }
}

/// For one sample of a few microseconds: a single pause on a shared runner
/// outlasts any multiple of that, so CI gets a floor.
#[cfg(test)]
pub(crate) fn one_sample_limit_us(tuned: u128) -> u128 {
    if std::env::var_os("CI").is_some() { time_limit(tuned).max(10_000) } else { tuned }
}

#[cfg(test)]
mod w9_safe_launch_tests {
    use super::*;

    #[test]
    fn test_w9_parse_safe_launch_cmd_rejects_shell_injection() {
        let (bin, args) = parse_safe_launch_cmd("firefox --new-window 'https://example.com'").unwrap();
        assert_eq!(bin, "firefox");
        assert_eq!(args, vec!["--new-window", "https://example.com"]);

        // Wave 11 [W11-01]: Quoted URLs with '&' and '(' are valid, while shell interpreters are blocked.
        let (bin2, args2) = parse_safe_launch_cmd("firefox 'https://example.com?a=1&b=2'").unwrap();
        assert_eq!(bin2, "firefox");
        assert_eq!(args2, vec!["https://example.com?a=1&b=2"]);
        let (bin3, args3) = parse_safe_launch_cmd(r#"open "My Doc (Final).pdf""#).unwrap();
        assert_eq!(bin3, "open");
        assert_eq!(args3, vec!["My Doc (Final).pdf"]);
        for shell_bad in ["sh -c \"id\"", "/bin/bash -c 'whoami'", "zsh -lc ls", "fish -c date"] {
            assert!(
                parse_safe_launch_cmd(shell_bad).is_err(),
                "Shell interpreter launch must be rejected: {shell_bad}"
            );
        }

        for bad in [
            "firefox; rm -rf /",
            "firefox && id",
            "firefox | cat /etc/passwd",
            "firefox $(whoami)",
            "firefox `id`",
            "",
        ] {
            assert!(
                parse_safe_launch_cmd(bad).is_err(),
                "Command injection payload must be rejected: {bad}"
            );
        }
    }

    #[test]
    fn test_w13_parse_safe_launch_cmd_blocks_wrapper_interpreters() {
        for bad in [
            "env sh -c id",
            "/usr/bin/env bash -c whoami",
            "python3 -c 'import os'",
            "python -c 'print(1)'",
            r#"osascript -e 'do shell script "id"'"#,
            "pwsh -Command Get-Process",
            "powershell -c dir",
            "node -e 'process.exit(0)'",
            r#"perl -e 'system("id")'"#,
            "ruby -e 'puts 1'",
            "xargs rm",
            "cmd /c dir",
        ] {
            assert!(
                parse_safe_launch_cmd(bad).is_err(),
                "wrapper/script interpreter should be rejected: {bad}"
            );
        }
    }

    #[test]
    fn test_w15_parse_safe_launch_cmd_blocks_versioned_and_exe() {
        for bad in [
            "python3.12 -c 'import os'",
            "/usr/bin/python3.11 -c pass",
            "perl5.34 -e 'system(\"id\")'",
            "ruby3.3 -e 'puts 1'",
            "php8.2 -r 'echo 1;'",
            "cmd.exe /c dir",
            "pwsh.exe -c ls",
            "mshta.exe http://evil.example",
            "wscript.exe foo.vbs",
            "sudo rm -rf /tmp/x",
            "nohup /bin/ls",
            "awk 'BEGIN{system(\"id\")}'",
            "swift -e 'print(1)'",
            "busybox sh",
        ] {
            assert!(
                parse_safe_launch_cmd(bad).is_err(),
                "expected parse_safe_launch_cmd to reject: {bad}"
            );
        }
        assert!(parse_safe_launch_cmd("firefox --new-window https://example.com").is_ok());
    }
}

#[cfg(test)]
mod clip_tests {
    #[test]
    fn a_long_title_keeps_its_start_and_its_app() {
        let title = "Implement a self-contained pure-NumPy function for the ternary quantizer - Google Gemini - Google Chrome";
        let short = super::clip_middle(title, 64);
        assert_eq!(short.chars().count(), 64);
        assert!(short.starts_with("Implement a self-contained") && short.ends_with("- Google Chrome"));
        assert_eq!(super::clip_middle("Ticket - Google Chrome", 64), "Ticket - Google Chrome");
    }
}
