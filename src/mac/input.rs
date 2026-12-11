//! Real mouse/keyboard input through CGEvent (needs the Accessibility permission).

use std::time::Duration;

use super::ffi::*;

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

pub const SHIFT: u64 = 0x0002_0000;
pub const CONTROL: u64 = 0x0004_0000;
pub const OPTION: u64 = 0x0008_0000;
pub const COMMAND: u64 = 0x0010_0000;
pub const FN: u64 = 0x0080_0000;

pub const K_RETURN: u16 = 36;
pub const K_TAB: u16 = 48;
pub const K_DELETE: u16 = 51;
pub const K_A: u16 = 0;
pub const K_UP: u16 = 126;
pub const K_DOWN: u16 = 125;

fn post(e: CGEventRef) {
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

pub fn move_to(x: i32, y: i32) {
    unsafe { post(CGEventCreateMouseEvent(std::ptr::null(), MOUSE_MOVED, pt(x, y), 0)) }
}

fn button_types(button: &str) -> (u32, u32, u32) {
    match button {
        "right" => (RIGHT_DOWN, RIGHT_UP, 1),
        "middle" => (OTHER_DOWN, OTHER_UP, 2),
        _ => (LEFT_DOWN, LEFT_UP, 0),
    }
}

pub fn click_flags(x: i32, y: i32, button: &str, clicks: u32, flags: u64) {
    let (d, u, b) = button_types(button);
    move_to(x, y);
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
                post(e);
            }
        }
    }
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) {
    click_flags(x, y, button, clicks, 0)
}

pub fn scroll(horizontal: bool, amount: i32) {
    // Line units; positive = up / left in CoreGraphics, so flip horizontal to match "right" = positive.
    let (v, h) = if horizontal { (0, -amount * 3) } else { (amount * 3, 0) };
    unsafe { post(CGEventCreateScrollWheelEvent2(std::ptr::null(), 1, 2, v, h, 0)) }
}

pub fn drag(from: (i32, i32), to: (i32, i32), duration_s: f64) {
    move_to(from.0, from.1);
    unsafe {
        post(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DOWN, pt(from.0, from.1), 0));
    }
    let steps = ((duration_s * 60.0) as i32).clamp(8, 600);
    for i in 1..=steps {
        let f = i as f64 / steps as f64;
        let x = from.0 + ((to.0 - from.0) as f64 * f) as i32;
        let y = from.1 + ((to.1 - from.1) as f64 * f) as i32;
        unsafe { post(CGEventCreateMouseEvent(std::ptr::null(), LEFT_DRAGGED, pt(x, y), 0)) }
        std::thread::sleep(Duration::from_secs_f64((duration_s / steps as f64).max(0.004)));
    }
    unsafe { post(CGEventCreateMouseEvent(std::ptr::null(), LEFT_UP, pt(to.0, to.1), 0)) }
}

pub fn smooth_move(to: (i32, i32), duration_s: f64) {
    let from = super::sys::cursor();
    let steps = ((duration_s * 60.0) as i32).clamp(2, 600);
    for i in 1..=steps {
        let f = i as f64 / steps as f64;
        move_to(from.0 + ((to.0 - from.0) as f64 * f) as i32, from.1 + ((to.1 - from.1) as f64 * f) as i32);
        std::thread::sleep(Duration::from_secs_f64(duration_s / steps as f64));
    }
}

pub fn key(code: u16, flags: u64) {
    unsafe {
        for down in [true, false] {
            let e = CGEventCreateKeyboardEvent(std::ptr::null(), code, down);
            if !e.is_null() {
                CGEventSetFlags(e, flags);
            }
            post(e);
        }
    }
}

/// Types one character per key event with a pause between them. Chromium (and other web views)
/// can drop or replace text when several characters arrive in one event, so web fields use this.
pub fn type_text_paced(text: &str, pause_ms: u64) {
    for c in text.chars() {
        match c {
            '\n' => key(K_RETURN, 0),
            '\r' => continue,
            '\t' => key(K_TAB, 0),
            _ => {
                let mut b = [0u16; 2];
                let u = c.encode_utf16(&mut b);
                unsafe {
                    for down in [true, false] {
                        let e = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
                        if !e.is_null() {
                            CGEventSetFlags(e, 0);
                            CGEventKeyboardSetUnicodeString(e, u.len(), u.as_ptr());
                        }
                        post(e);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(pause_ms));
    }
}

pub fn type_text(text: &str) {
    let mut buf: Vec<u16> = Vec::new();
    let flush = |buf: &mut Vec<u16>| {
        for chunk in buf.chunks(16) {
            unsafe {
                for down in [true, false] {
                    let e = CGEventCreateKeyboardEvent(std::ptr::null(), 0, down);
                    if !e.is_null() {
                        CGEventSetFlags(e, 0);
                        CGEventKeyboardSetUnicodeString(e, chunk.len(), chunk.as_ptr());
                    }
                    post(e);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        buf.clear();
    };
    for c in text.chars() {
        match c {
            '\n' => {
                flush(&mut buf);
                key(K_RETURN, 0);
            }
            '\r' => {}
            '\t' => {
                flush(&mut buf);
                key(K_TAB, 0);
            }
            _ => {
                let mut b = [0u16; 2];
                buf.extend_from_slice(c.encode_utf16(&mut b));
            }
        }
    }
    flush(&mut buf);
}

pub fn select_all_delete() {
    key(K_A, COMMAND);
    key(K_DELETE, 0);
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
