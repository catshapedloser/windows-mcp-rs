//! Direct Win32 SendInput for mouse and keyboard; no artificial sleeps.

use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

/// Synthetic `SendInput` `dwExtraInfo` tag ("WMCP" = `0x574D_4350`) matching macOS `CGEvent` tagging
/// so `WH_KEYBOARD_LL` / `WH_MOUSE_LL` ignore agent-generated events with zero ambiguity.
pub const SYNTHETIC_EXTRA_INFO: usize = crate::interrupt::SYNTHETIC_EVENT_TAG as usize;

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        crate::interrupt::global().mark_synthetic_input();
        unsafe {
            SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: SYNTHETIC_EXTRA_INFO } },
    }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let ext = matches!(
        vk,
        VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            | VK_RMENU | VK_RCONTROL | VK_LWIN | VK_RWIN | VK_APPS | VK_DIVIDE | VK_NUMLOCK | VK_SNAPSHOT
    );
    let mut f = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if ext {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: f, time: 0, dwExtraInfo: SYNTHETIC_EXTRA_INFO } } }
}

fn unicode(c: u16, up: bool) -> INPUT {
    let f = KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: c, dwFlags: f, time: 0, dwExtraInfo: SYNTHETIC_EXTRA_INFO } } }
}

pub fn move_to(x: i32, y: i32) {
    crate::interrupt::global().mark_synthetic_cursor(x, y);
    send(&[abs_move(x, y)]);
}

/// Absolute move as a real input event (needed for drag feedback in many apps).
fn abs_move(x: i32, y: i32) -> INPUT {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let nx = ((x - vx) as i64 * 65535 / (vw - 1).max(1) as i64) as i32;
        let ny = ((y - vy) as i64 * 65535 / (vh - 1).max(1) as i64) as i32;
        mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0, nx, ny)
    }
}

pub fn button_flags(button: &str) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match button {
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    }
}

pub fn click(x: i32, y: i32, button: &str, clicks: u32) {
    move_to(x, y);
    let (d, u) = button_flags(button);
    let mut v = vec![abs_move(x, y)];
    for _ in 0..clicks {
        v.push(mouse(d, 0, 0, 0));
        v.push(mouse(u, 0, 0, 0));
    }
    send(&v);
}

pub fn click_with_modifier(x: i32, y: i32, vk: Option<VIRTUAL_KEY>) {
    move_to(x, y);
    let mut v = Vec::new();
    if let Some(k) = vk {
        v.push(key(k, false));
    }
    v.push(abs_move(x, y));
    v.push(mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0));
    v.push(mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0));
    if let Some(k) = vk {
        v.push(key(k, true));
    }
    send(&v);
}

pub fn scroll(horizontal: bool, amount: i32) {
    let f = if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
    send(&[mouse(f, amount * 120, 0, 0)]);
}

pub fn drag(from: (i32, i32), to: (i32, i32), duration_s: f64) {
    move_to(from.0, from.1);
    send(&[abs_move(from.0, from.1), mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)]);
    let steps = ((duration_s * 100.0).round() as i32).clamp(8, 300);
    let step_ms = if duration_s > 0.0 { (duration_s * 1000.0 / steps as f64) as u64 } else { 2 };
    for i in 1..=steps {
        if crate::interrupt::check_interrupt().is_err() {
            send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]);
            return;
        }
        let x = from.0 + (to.0 - from.0) * i / steps;
        let y = from.1 + (to.1 - from.1) * i / steps;
        crate::interrupt::global().mark_synthetic_cursor(x, y);
        send(&[abs_move(x, y)]);
        std::thread::sleep(std::time::Duration::from_millis(step_ms));
    }
    move_to(to.0, to.1);
    send(&[abs_move(to.0, to.1), mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]);
}

pub fn smooth_move(to: (i32, i32), duration_s: f64) {
    let from = crate::desktop::cursor();
    // `[W21-02]` Fast cached foreground process stem (<0.1ms) instead of full `EnumWindows`.
    let front_app = crate::desktop::foreground_process_stem();
    let mult = crate::control::global_mouse_speed_for_app(front_app.as_deref());
    let (eff_dur, steps_u) = crate::control::scale_mouse_move_timing(duration_s, mult);
    if eff_dur <= 0.0 || from == to {
        move_to(to.0, to.1);
        return;
    }
    let steps = (steps_u as i32).clamp(1, 300);
    let step_ms = ((eff_dur * 1000.0) / steps as f64).round().max(1.0) as u64;
    for i in 1..=steps {
        if crate::interrupt::check_interrupt().is_err() {
            return;
        }
        move_to(from.0 + (to.0 - from.0) * i / steps, from.1 + (to.1 - from.1) * i / steps);
        std::thread::sleep(std::time::Duration::from_millis(step_ms));
    }
    move_to(to.0, to.1);
}

pub fn vk_from_name(name: &str) -> Option<VIRTUAL_KEY> {
    let n = name.trim().to_ascii_lowercase();
    let vk = match n.as_str() {
        "ctrl" | "control" | "lctrl" => VK_CONTROL,
        "rctrl" => VK_RCONTROL,
        "alt" | "menu" | "lalt" | "option" => VK_MENU,
        "ralt" | "altgr" => VK_RMENU,
        "shift" | "lshift" => VK_SHIFT,
        "rshift" => VK_RSHIFT,
        "win" | "windows" | "super" | "meta" | "cmd" | "command" | "lwin" | "start" => VK_LWIN,
        "rwin" => VK_RWIN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" | "spacebar" => VK_SPACE,
        "backspace" | "back" | "bksp" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" | "prior" => VK_PRIOR,
        "pagedown" | "pgdn" | "next" => VK_NEXT,
        "up" | "arrowup" => VK_UP,
        "down" | "arrowdown" => VK_DOWN,
        "left" | "arrowleft" => VK_LEFT,
        "right" | "arrowright" => VK_RIGHT,
        "capslock" | "caps" => VK_CAPITAL,
        "numlock" => VK_NUMLOCK,
        "scrolllock" => VK_SCROLL,
        "printscreen" | "prtsc" | "print" | "snapshot" => VK_SNAPSHOT,
        "pause" | "break" => VK_PAUSE,
        "apps" | "contextmenu" => VK_APPS,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "volumemute" | "mute" => VK_VOLUME_MUTE,
        "playpause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" | "previoustrack" => VK_MEDIA_PREV_TRACK,
        "plus" => VK_OEM_PLUS,
        "minus" => VK_OEM_MINUS,
        _ => {
            if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
                if (1..=24).contains(&f) {
                    return Some(VIRTUAL_KEY(VK_F1.0 + f - 1));
                }
            }
            let mut ch = n.chars();
            let c = ch.next()?;
            if ch.next().is_some() {
                return None;
            }
            if c.is_ascii_alphanumeric() {
                return Some(VIRTUAL_KEY(c.to_ascii_uppercase() as u16));
            }
            let r = unsafe { VkKeyScanW(c as u16) };
            if r == -1 {
                return None;
            }
            return Some(VIRTUAL_KEY((r & 0xff) as u16));
        }
    };
    Some(vk)
}

/// "ctrl+shift+esc" -> press in order, release in reverse, one SendInput call.
pub fn shortcut(spec: &str) -> Result<(), String> {
    let parts: Vec<&str> = if spec.trim() == "+" { vec!["+"] } else { spec.split('+').filter(|s| !s.trim().is_empty()).collect() };
    let mut vks = Vec::new();
    for p in &parts {
        vks.push(vk_from_name(p).ok_or_else(|| format!("Unknown key '{p}' in shortcut '{spec}'"))?);
    }
    let mut v: Vec<INPUT> = vks.iter().map(|k| key(*k, false)).collect();
    v.extend(vks.iter().rev().map(|k| key(*k, true)));
    send(&v);
    Ok(())
}

pub fn press(vk: VIRTUAL_KEY) {
    send(&[key(vk, false), key(vk, true)]);
}

pub fn type_text(text: &str) {
    let mut v = Vec::with_capacity(text.len() * 2);
    for ch in text.chars() {
        match ch {
            '\n' => {
                v.push(key(VK_RETURN, false));
                v.push(key(VK_RETURN, true));
            }
            '\r' => {}
            '\t' => {
                v.push(key(VK_TAB, false));
                v.push(key(VK_TAB, true));
            }
            _ => {
                let mut b = [0u16; 2];
                for u in ch.encode_utf16(&mut b) {
                    v.push(unicode(*u, false));
                    v.push(unicode(*u, true));
                }
            }
        }
    }
    // Chunk to keep the target app's input queue from overflowing on very long text.
    for c in v.chunks(400) {
        send(c);
    }
}

pub fn select_all_delete() {
    send(&[key(VK_CONTROL, false), key(VIRTUAL_KEY(b'A' as u16), false), key(VIRTUAL_KEY(b'A' as u16), true), key(VK_CONTROL, true)]);
    press(VK_BACK);
}

pub fn ctrl_key(vk: VIRTUAL_KEY) {
    send(&[key(VK_CONTROL, false), key(vk, false), key(vk, true), key(VK_CONTROL, true)]);
}
