//! Real mouse/keyboard input through CGEvent (needs the Accessibility permission).
//!
//! Physical `CGEventPost` HID sequences are serialized with a dedicated `HID_LOCK` mutex so
//! concurrent `spawn_blocking` automation tasks never interleave mouse/key down/up events,
//! while read-only AX queries and background actions run fully in parallel.

use std::sync::Mutex;
use std::time::Duration;

use super::ffi::*;

static HID_LOCK: Mutex<()> = Mutex::new(());

const HID: u32 = 0; // kCGHIDEventTap
const MOUSE_MOVED: u32 = 5;
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const LEFT_DRAGGED: u32 = 6;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const FIELD_CLICK_STATE: u32 = 1;

/// Maximum UTF-16 code units sent in one `CGEventKeyboardSetUnicodeString` keydown/keyup pair.
/// CoreGraphics supports up to 20 UniChars per event; 16 stays safely within the macOS limit.
pub const UNICODE_BURST_MAX_UNITS: usize = 16;

/// Safe macOS HID cadence between consecutive chunked keyboard bursts for native apps.
pub const INTER_CHUNK_DELAY_NATIVE: Duration = Duration::from_millis(2);
/// Safe macOS HID cadence between consecutive chunked keyboard bursts for web/Chromium/Electron inputs.
pub const INTER_CHUNK_DELAY_WEB: Duration = Duration::from_millis(4);
/// Post-burst drain delay after the final chunk so target input queues finish committing trailing text.
pub const TAIL_DRAIN_NATIVE: Duration = Duration::from_millis(10);
pub const TAIL_DRAIN_WEB: Duration = Duration::from_millis(30);
/// Pause between Cmd+A and Backspace so async web/Electron renderers apply selection before deleting.
pub const SELECT_ALL_DELETE_GAP: Duration = Duration::from_millis(12);

/// Returns `(inter_chunk_delay, tail_drain)` for native vs web/Chromium/Electron targets.
pub const fn chunk_cadence(web: bool) -> (Duration, Duration) {
    if web {
        (INTER_CHUNK_DELAY_WEB, TAIL_DRAIN_WEB)
    } else {
        (INTER_CHUNK_DELAY_NATIVE, TAIL_DRAIN_NATIVE)
    }
}

pub const SHIFT: u64 = 0x0002_0000;
pub const CONTROL: u64 = 0x0004_0000;
pub const OPTION: u64 = 0x0008_0000;
pub const COMMAND: u64 = 0x0010_0000;
pub const FN: u64 = 0x0080_0000;

pub const K_RETURN: u16 = 36;
pub const K_TAB: u16 = 48;
pub const K_DELETE: u16 = 51;
pub const K_ESCAPE: u16 = 53;
pub const K_FORWARD_DELETE: u16 = 117;
pub const K_A: u16 = 0;
pub const K_UP: u16 = 126;
pub const K_DOWN: u16 = 125;

#[inline]
pub fn with_hid_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = HID_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

fn post_unlocked(e: CGEventRef) {
    if !e.is_null() {
        unsafe {
            CGEventPost(HID, e);
            CFRelease(e);
        }
    }
}

fn pt(x: i32, y: i32) -> CGPoint {
    CGPoint { x: x as f64, y: y as f64 }
}

fn move_to_unlocked(x: i32, y: i32) {
    unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), MOUSE_MOVED, pt(x, y), 0)) }
}

pub fn move_to(x: i32, y: i32) {
    with_hid_lock(|| move_to_unlocked(x, y));
}

fn button_types(button: &str) -> (u32, u32, u32) {
    match button {
        "right" => (RIGHT_DOWN, RIGHT_UP, 1),
        "middle" => (OTHER_DOWN, OTHER_UP, 2),
        _ => (LEFT_DOWN, LEFT_UP, 0),
    }
}

pub fn click_flags(x: i32, y: i32, button: &str, clicks: u32, flags: u64) {
    with_hid_lock(|| {
        let (d, u, b) = button_types(button);
        move_to_unlocked(x, y);
        for i in 1..=clicks.max(1) {
            unsafe {
                for ty in [d, u] {
                    let e = CGEventCreateMouseEvent(std::ptr::null(), ty, pt(x, y), b);
                    if !e.is_null() {
                        CGEventSetIntegerValueField(e, FIELD_CLICK_STATE, i as i64);
                        if flags != 0 {
                            CGEventSetFlags(e, flags);
                        }
                    }
                    post_unlocked(e);
                }
            }
        }
    });
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) {
    click_flags(x, y, button, clicks, 0)
}

pub fn scroll(horizontal: bool, amount: i32) {
    with_hid_lock(|| {
        // Line units; positive = up / left in CoreGraphics, so flip horizontal to match "right" = positive.
        let (v, h) = if horizontal { (0, -amount * 3) } else { (amount * 3, 0) };
        unsafe { post_unlocked(CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, v, h, 0)) }
    });
}

pub fn drag(from: (i32, i32), to: (i32, i32), duration_s: f64) {
    with_hid_lock(|| {
        move_to_unlocked(from.0, from.1);
        unsafe {
            post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DOWN, pt(from.0, from.1), 0));
        }
        let steps = ((duration_s * 60.0) as i32).clamp(8, 600);
        let step_delay = Duration::from_secs_f64((duration_s / steps as f64).max(0.002));
        for i in 1..=steps {
            let f = i as f64 / steps as f64;
            let x = from.0 + ((to.0 - from.0) as f64 * f) as i32;
            let y = from.1 + ((to.1 - from.1) as f64 * f) as i32;
            unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DRAGGED, pt(x, y), 0)) }
            if i < steps {
                std::thread::sleep(step_delay);
            }
        }
        unsafe { post_unlocked(CGEventCreateMouseEvent(std::ptr::null(), LEFT_UP, pt(to.0, to.1), 0)) }
    });
}

pub fn smooth_move(to: (i32, i32), duration_s: f64) {
    let from = super::sys::cursor();
    let steps = ((duration_s * 60.0) as i32).clamp(2, 600);
    let step_delay = Duration::from_secs_f64(duration_s / steps as f64);
    for i in 1..=steps {
        let f = i as f64 / steps as f64;
        let x = from.0 + ((to.0 - from.0) as f64 * f) as i32;
        let y = from.1 + ((to.1 - from.1) as f64 * f) as i32;
        move_to(x, y);
        if i < steps {
            std::thread::sleep(step_delay);
        }
    }
}

fn key_unlocked(code: u16, flags: u64) {
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
            if !e.is_null() {
                CGEventSetFlags(e, flags);
            }
            post_unlocked(e);
        }
    }
}

pub fn key(code: u16, flags: u64) {
    with_hid_lock(|| key_unlocked(code, flags));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TypeAction {
    /// A plain-text burst of UTF-16 code units (never splits a surrogate pair).
    UnicodeBurst(Vec<u16>),
    /// A dedicated macOS virtual keycode (Return, Tab, Backspace, Escape, Forward Delete).
    Key(u16),
}

/// Splits `text` into chunked UTF-16 bursts (up to `max_units` UTF-16 code units per burst for
/// plain text runs, never splitting a UTF-16 surrogate pair across bursts) and dedicated key or
/// isolated control-char actions for newlines, tabs, and control characters.
pub(crate) fn plan_type_actions(text: &str, max_units: usize) -> Vec<TypeAction> {
    let cap = max_units.max(1);
    let mut actions = Vec::new();
    let mut buf: Vec<u16> = Vec::with_capacity(cap.min(UNICODE_BURST_MAX_UNITS));
    let flush = |buf: &mut Vec<u16>, actions: &mut Vec<TypeAction>| {
        if !buf.is_empty() {
            actions.push(TypeAction::UnicodeBurst(std::mem::take(buf)));
        }
    };
    for c in text.chars() {
        match c {
            '\r' => continue,
            '\n' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_RETURN));
            }
            '\t' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_TAB));
            }
            '\x08' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_DELETE));
            }
            '\x1b' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_ESCAPE));
            }
            '\x7f' => {
                flush(&mut buf, &mut actions);
                actions.push(TypeAction::Key(K_FORWARD_DELETE));
            }
            c if c.is_control() => {
                flush(&mut buf, &mut actions);
                let mut b = [0u16; 2];
                let u = c.encode_utf16(&mut b);
                actions.push(TypeAction::UnicodeBurst(u.to_vec()));
            }
            _ => {
                let mut b = [0u16; 2];
                let u = c.encode_utf16(&mut b);
                if !buf.is_empty() && buf.len() + u.len() > cap {
                    flush(&mut buf, &mut actions);
                }
                buf.extend_from_slice(u);
                if buf.len() >= cap {
                    flush(&mut buf, &mut actions);
                }
            }
        }
    }
    flush(&mut buf, &mut actions);
    actions
}

fn post_unicode_burst_unlocked(units: &[u16]) {
    if units.is_empty() {
        return;
    }
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
            if !e.is_null() {
                CGEventSetFlags(e, 0);
                CGEventKeyboardSetUnicodeString(e, units.len(), units.as_ptr());
            }
            post_unlocked(e);
        }
    }
}

fn post_type_action(action: &TypeAction) {
    with_hid_lock(|| match action {
        TypeAction::UnicodeBurst(units) => post_unicode_burst_unlocked(units),
        TypeAction::Key(code) => key_unlocked(*code, 0),
    });
}

/// Types text in chunked `CGEventKeyboardSetUnicodeString` bursts (up to 16 UTF-16 code units
/// per keydown/keyup pair) with dedicated keycodes for newlines, tabs, and control characters.
/// Uses native inter-chunk pacing and tail drain.
pub fn type_text(text: &str) {
    type_text_for_web(text, false);
}

/// Types text in chunked `CGEventKeyboardSetUnicodeString` bursts with target-aware pacing
/// (`4ms` inter-chunk + `30ms` tail drain for web/Chromium/Electron; `2ms` + `10ms` for native)
/// so async web input queues never drop or reorder trailing chunks.
/// Planning and inter-chunk pacing happen outside `HID_LOCK` to minimize lock hold time.
pub fn type_text_for_web(text: &str, web: bool) {
    let actions = plan_type_actions(text, UNICODE_BURST_MAX_UNITS);
    if actions.is_empty() {
        return;
    }
    let (inter_chunk, tail_drain) = chunk_cadence(web);
    let last = actions.len().saturating_sub(1);
    for (idx, action) in actions.iter().enumerate() {
        post_type_action(action);
        if idx < last {
            std::thread::sleep(inter_chunk);
        }
    }
    std::thread::sleep(tail_drain);
}

/// Types one character per keydown/keyup pair with an explicit pause between events and a clean
/// tail drain after the final event. Used as a slower retry fallback when a field rejects bursts.
pub fn type_text_paced(text: &str, pause_ms: u64) {
    let actions = plan_type_actions(text, 1);
    if actions.is_empty() {
        return;
    }
    let last = actions.len().saturating_sub(1);
    let delay = Duration::from_millis(pause_ms);
    for (idx, action) in actions.iter().enumerate() {
        post_type_action(action);
        if idx < last && pause_ms > 0 {
            std::thread::sleep(delay);
        }
    }
    std::thread::sleep(Duration::from_millis(pause_ms.saturating_mul(2).max(10)));
}

/// Selects all and deletes within `HID_LOCK`, pausing briefly between Cmd+A and Backspace so
/// async Chromium/Electron/React renderers apply the selection before receiving Delete.
pub fn select_all_delete() {
    with_hid_lock(|| {
        key_unlocked(K_A, COMMAND);
        std::thread::sleep(SELECT_ALL_DELETE_GAP);
        key_unlocked(K_DELETE, 0);
    });
}

fn keycode(name: &str) -> Option<u16> {
    let n = name.to_lowercase();
    let c = match n.as_str() {
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8, "v" => 9,
        "b" => 11, "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "6" => 22, "5" => 23, "=" | "equal" | "plus" => 24, "9" => 25,
        "7" => 26, "-" | "minus" => 27, "8" => 28, "0" => 29, "]" => 30, "o" => 31, "u" => 32, "[" => 33, "i" => 34,
        "p" => 35, "enter" | "return" => 36, "l" => 37, "j" => 38, "'" | "quote" => 39, "k" => 40, ";" | "semicolon" => 41,
        "\\" | "backslash" => 42, "," | "comma" => 43, "/" | "slash" => 44, "n" => 45, "m" => 46, "." | "period" => 47,
        "tab" => 48, "space" | "spacebar" => 49, "`" | "grave" => 50, "backspace" | "back" => 51, "esc" | "escape" => 53,
        "f17" => 64, "f5" => 96, "f6" => 97, "f7" => 98, "f3" => 99, "f8" => 100, "f9" => 101, "f11" => 103,
        "f13" => 105, "f14" => 107, "f10" => 109, "f12" => 111, "f15" => 113, "help" | "insert" => 114, "home" => 115,
        "pageup" | "pgup" | "page_up" => 116, "delete" | "del" | "forwarddelete" => 117, "f4" => 118, "end" => 119,
        "f2" => 120, "pagedown" | "pgdn" | "page_down" => 121, "f1" => 122, "left" | "arrowleft" => 123,
        "right" | "arrowright" => 124, "down" | "arrowdown" => 125, "up" | "arrowup" => 126,
        _ => return None,
    };
    Some(c)
}

/// "cmd+shift+t", "ctrl+c", "enter", "win+space" ("win"/"super"/"meta" = Command).
pub fn shortcut(spec: &str) -> Result<(), String> {
    let parts: Vec<String> = spec.split('+').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("empty shortcut".into());
    }
    let mut flags = 0u64;
    let mut code = None;
    for p in &parts {
        match p.as_str() {
            "cmd" | "command" | "win" | "super" | "meta" | "windows" => flags |= COMMAND,
            "ctrl" | "control" => flags |= CONTROL,
            "alt" | "option" | "opt" => flags |= OPTION,
            "shift" => flags |= SHIFT,
            "fn" => flags |= FN,
            k => code = Some(keycode(k).ok_or_else(|| format!("Unknown key '{k}' in shortcut '{spec}'"))?),
        }
    }
    match code {
        Some(c) => {
            let f = if matches!(c, 115..=126) { flags | FN } else { flags };
            key(c, f);
        }
        None => {
            // Modifier-only press (e.g. "cmd"): tap the modifier key itself.
            let c = if flags & COMMAND != 0 { 55 } else if flags & CONTROL != 0 { 59 } else if flags & OPTION != 0 { 58 } else { 56 };
            key(c, 0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn test_hid_lock_serializes_exclusively() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..4 {
                let a = active.clone();
                let m = max_active.clone();
                s.spawn(move || {
                    with_hid_lock(|| {
                        let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
                        m.fetch_max(cur, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(10));
                        a.fetch_sub(1, Ordering::SeqCst);
                    });
                });
            }
        });
        assert_eq!(max_active.load(Ordering::SeqCst), 1, "HID_LOCK must serialize physical HID calls");
    }

    #[test]
    fn test_utf16_chunking_empty_and_ascii_boundaries() {
        assert!(plan_type_actions("", UNICODE_BURST_MAX_UNITS).is_empty());

        let short = plan_type_actions("hello", UNICODE_BURST_MAX_UNITS);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0], TypeAction::UnicodeBurst("hello".encode_utf16().collect()));

        let exact_16 = "0123456789abcdef";
        let actions_16 = plan_type_actions(exact_16, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_16.len(), 1);
        assert_eq!(actions_16[0], TypeAction::UnicodeBurst(exact_16.encode_utf16().collect()));

        let len_17 = "0123456789abcdefg";
        let actions_17 = plan_type_actions(len_17, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_17.len(), 2);
        assert_eq!(actions_17[0], TypeAction::UnicodeBurst("0123456789abcdef".encode_utf16().collect()));
        assert_eq!(actions_17[1], TypeAction::UnicodeBurst("g".encode_utf16().collect()));

        let len_32 = "0123456789abcdef0123456789ABCDEF";
        let actions_32 = plan_type_actions(len_32, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions_32.len(), 2);
        assert_eq!(actions_32[0], TypeAction::UnicodeBurst("0123456789abcdef".encode_utf16().collect()));
        assert_eq!(actions_32[1], TypeAction::UnicodeBurst("0123456789ABCDEF".encode_utf16().collect()));
    }

    #[test]
    fn test_utf16_chunking_never_splits_surrogate_pairs() {
        // 15 ASCII chars + 1 emoji (2 UTF-16 units) must flush at 15 and place the full pair in chunk 2.
        let boundary = "0123456789abcde😀";
        let actions = plan_type_actions(boundary, UNICODE_BURST_MAX_UNITS);
        assert_eq!(actions.len(), 2);
        match (&actions[0], &actions[1]) {
            (TypeAction::UnicodeBurst(c1), TypeAction::UnicodeBurst(c2)) => {
                assert_eq!(c1.len(), 15);
                assert_eq!(c2.len(), 2);
                assert_eq!(String::from_utf16(c1).unwrap(), "0123456789abcde");
                assert_eq!(String::from_utf16(c2).unwrap(), "😀");
            }
            _ => panic!("expected two UnicodeBurst actions, got {actions:?}"),
        }

        // 14 ASCII chars + 1 emoji (2 UTF-16 units) = exactly 16 UTF-16 units in one burst.
        let exact_fit = "0123456789abcd😀";
        let fit_actions = plan_type_actions(exact_fit, UNICODE_BURST_MAX_UNITS);
        assert_eq!(fit_actions.len(), 1);
        if let TypeAction::UnicodeBurst(c1) = &fit_actions[0] {
            assert_eq!(c1.len(), 16);
            assert_eq!(String::from_utf16(c1).unwrap(), exact_fit);
        } else {
            panic!("expected single UnicodeBurst");
        }

        // 9 emojis = 18 UTF-16 units -> 8 emojis (16 units) + 1 emoji (2 units).
        let emojis = "😀😃😄😁😆😅😂🤣😊";
        let emoji_actions = plan_type_actions(emojis, UNICODE_BURST_MAX_UNITS);
        assert_eq!(emoji_actions.len(), 2);
        let mut reconstructed = String::new();
        for action in &emoji_actions {
            match action {
                TypeAction::UnicodeBurst(units) => {
                    assert!(units.len() <= UNICODE_BURST_MAX_UNITS);
                    reconstructed.push_str(&String::from_utf16(units).expect("valid UTF-16 chunk"));
                }
                _ => panic!("unexpected non-burst action"),
            }
        }
        assert_eq!(reconstructed, emojis);

        // Mixed BMP non-ASCII + ZWJ emoji sequence: every chunk must stay <= 16 units and decode validly.
        let mixed = "日本語テスト🚀👩\u{200D}💻café—über🎉1234567890";
        let mixed_actions = plan_type_actions(mixed, UNICODE_BURST_MAX_UNITS);
        let mut out = String::new();
        for action in &mixed_actions {
            if let TypeAction::UnicodeBurst(units) = action {
                assert!(units.len() <= UNICODE_BURST_MAX_UNITS);
                out.push_str(&String::from_utf16(units).expect("must never split surrogate pair"));
            } else {
                panic!("unexpected action {action:?}");
            }
        }
        assert_eq!(out, mixed);
    }

    #[test]
    fn test_utf16_chunking_control_chars_and_newlines() {
        let input = "line1\r\nline2\tcol2\x08\x1b\x7f\x0cend";
        let actions = plan_type_actions(input, UNICODE_BURST_MAX_UNITS);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("line1".encode_utf16().collect()),
                TypeAction::Key(K_RETURN),
                TypeAction::UnicodeBurst("line2".encode_utf16().collect()),
                TypeAction::Key(K_TAB),
                TypeAction::UnicodeBurst("col2".encode_utf16().collect()),
                TypeAction::Key(K_DELETE),
                TypeAction::Key(K_ESCAPE),
                TypeAction::Key(K_FORWARD_DELETE),
                TypeAction::UnicodeBurst(vec![0x000c]),
                TypeAction::UnicodeBurst("end".encode_utf16().collect()),
            ]
        );
    }

    #[test]
    fn test_utf16_chunking_paced_mode_preserves_surrogates() {
        let actions = plan_type_actions("a😀\nb", 1);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("a".encode_utf16().collect()),
                TypeAction::UnicodeBurst("😀".encode_utf16().collect()),
                TypeAction::Key(K_RETURN),
                TypeAction::UnicodeBurst("b".encode_utf16().collect()),
            ]
        );
    }

    #[test]
    fn test_chunk_cadence_web_vs_native() {
        let (web_gap, web_drain) = chunk_cadence(true);
        let (nat_gap, nat_drain) = chunk_cadence(false);
        assert_eq!(web_gap, Duration::from_millis(4));
        assert_eq!(nat_gap, Duration::from_millis(2));
        assert!(web_gap > nat_gap);
        assert!(web_drain >= Duration::from_millis(20));
        assert!(nat_drain >= Duration::from_millis(8));
        assert!(SELECT_ALL_DELETE_GAP >= Duration::from_millis(10));
    }

    #[test]
    fn test_utf16_chunking_apple_support_and_multi_sentence() {
        let msg = "Yes, please connect me with an Apple Advisor.";
        let actions = plan_type_actions(msg, UNICODE_BURST_MAX_UNITS);
        assert_eq!(
            actions,
            vec![
                TypeAction::UnicodeBurst("Yes, please conn".encode_utf16().collect()),
                TypeAction::UnicodeBurst("ect me with an A".encode_utf16().collect()),
                TypeAction::UnicodeBurst("pple Advisor.".encode_utf16().collect()),
            ]
        );
        let mut rebuilt = String::new();
        for a in &actions {
            if let TypeAction::UnicodeBurst(u) = a {
                assert!(u.len() <= UNICODE_BURST_MAX_UNITS);
                rebuilt.push_str(&String::from_utf16(u).expect("valid UTF-16"));
            } else {
                panic!("unexpected key action");
            }
        }
        assert_eq!(rebuilt, msg);

        let multi = "Hi, I dropped my phone on concrete. The rear camera lens got scuffed.\nYes, please connect me with an Apple Advisor! 📱";
        let multi_actions = plan_type_actions(multi, UNICODE_BURST_MAX_UNITS);
        let mut out = String::new();
        for a in &multi_actions {
            match a {
                TypeAction::UnicodeBurst(u) => {
                    assert!(!u.is_empty() && u.len() <= UNICODE_BURST_MAX_UNITS);
                    out.push_str(&String::from_utf16(u).expect("valid UTF-16 chunk"));
                }
                TypeAction::Key(K_RETURN) => out.push('\n'),
                other => panic!("unexpected action: {other:?}"),
            }
        }
        assert_eq!(out, multi);
    }
}
