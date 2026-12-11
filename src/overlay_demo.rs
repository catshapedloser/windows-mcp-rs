//! Scripted live showcase for the "Gemini is working" activity overlay (`--overlay-demo`).
//! Creates a clean, non-activating demo window and walks through scanning sweeps, curved cat-paw
//! hops, target highlight boxes, typing shimmer, click ripples, success sparkles, error sweat-drop,
//! and all 4 visual themes (halftone, pastel, neon, sakura).

use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, BLACK_BRUSH};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::control::AgentControl;
use crate::overlay::{ActionKind, OverlayEvent, OverlayHandle};

unsafe extern "system" fn demo_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Runs the scripted overlay demo for `total_secs` (default 26s) and exits cleanly.
pub fn run_demo(total_secs: u64, initial_theme: &str) {
    let class_name = w!("WindowsMcpOverlayDemoHost");
    let (demo_hwnd, x0, y0, w, h) = unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(demo_wnd_proc),
            lpszClassName: class_name,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let sw = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let sh = GetSystemMetrics(SM_CYSCREEN).max(720);
        let w = (sw as f32 * 0.48) as i32;
        let h = (sh as f32 * 0.52) as i32;
        let x0 = (sw - w) / 2;
        let y0 = (sh - h) / 2;
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class_name,
            w!("Gemini Overlay Demo Showcase"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x0,
            y0,
            w,
            h,
            None,
            None,
            None,
            None,
        )
        .expect("demo window");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        (hwnd, x0, y0, w, h)
    };

    let ctrl = AgentControl::new(initial_theme);
    let overlay = OverlayHandle::start(true, 0.85, ctrl.clone());
    let hwnd_i = demo_hwnd.0 as isize;
    let scale = (total_secs as f64 / 26.0).clamp(0.1, 2.0);
    let wait = |ms: u64| {
        let end = std::time::Instant::now() + Duration::from_millis(((ms as f64) * scale).round() as u64);
        while std::time::Instant::now() < end {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    let steps: Vec<(ActionKind, (f32, f32), Option<(f32, f32, f32, f32)>, &str, &str, Option<&str>, Option<&str>, u64)> = vec![
        (ActionKind::Scan, (0.50, 0.25), None, "Scanning application form...", "Snapshot (halftone RGB theme)", Some("Filling Full Name"), Some("halftone"), 2400),
        (ActionKind::Click, (0.35, 0.32), Some((0.18, 0.27, 0.56, 0.10)), "Focusing Full Name field", "Clicking Full Name input", Some("Typing your name"), None, 1800),
        (ActionKind::Type, (0.38, 0.32), Some((0.18, 0.27, 0.56, 0.10)), "Typing Jane Doe", "Typing into Full Name", Some("Filling Email Address"), None, 2400),
        (ActionKind::Click, (0.35, 0.48), Some((0.18, 0.43, 0.56, 0.10)), "Focusing Email field", "Clicking Email input", Some("Typing email address"), Some("pastel"), 1800),
        (ActionKind::Type, (0.42, 0.48), Some((0.18, 0.43, 0.56, 0.10)), "Typing jane@example.com", "Typing Email (pastel theme)", Some("Attaching resume PDF"), None, 2400),
        (ActionKind::Click, (0.52, 0.64), Some((0.18, 0.59, 0.42, 0.10)), "Attaching Resume PDF", "Browser upload via CDP", Some("Clicking Submit"), Some("neon"), 2200),
        (ActionKind::Error, (0.52, 0.64), Some((0.18, 0.59, 0.42, 0.10)), "Oops! Retrying upload...", "Handling transient error (neon)", Some("Verifying attachment"), None, 2200),
        (ActionKind::Click, (0.68, 0.80), Some((0.54, 0.74, 0.28, 0.11)), "Clicking 'Submit Application'", "Submitting form (sakura theme)", Some("Confirming submission"), Some("sakura"), 2400),
        (ActionKind::Success, (0.68, 0.80), Some((0.54, 0.74, 0.28, 0.11)), "Application submitted!", "All steps complete", None, Some("halftone"), 2600),
    ];

    for (kind, (px, py), hi, cap, stp, nxt, th, ms) in steps {
        ctrl.record("OverlayDemo", cap.to_string(), "ok", 18, stp.to_string(), kind == ActionKind::Error);
        if let Some(tname) = th {
            ctrl.set_theme(tname);
        }
        overlay.notify(OverlayEvent {
            kind,
            target_hwnd: Some(hwnd_i),
            point: Some((x0 + (w as f32 * px) as i32, y0 + (h as f32 * py) as i32)),
            caption: cap.to_string(),
            step: stp.to_string(),
            next_step: nxt.map(String::from),
            highlight_rect: hi.map(|(rx, ry, rw, rh)| {
                (
                    x0 + (w as f32 * rx) as i32,
                    y0 + (h as f32 * ry) as i32,
                    (w as f32 * rw) as i32,
                    (h as f32 * rh) as i32,
                )
            }),
            theme_override: th.map(String::from),
        });
        wait(ms);
    }

    // Hold briefly so sleepy pose and fade-out can be observed
    wait(2000);
    unsafe {
        let _ = DestroyWindow(demo_hwnd);
    }
    eprintln!("overlay demo finished cleanly");
}

/// Writes PNG renders of the overlay (caption bubble, status bar) for common screen sizes, composited on a
/// light and a dark backdrop, so text legibility and sizes can be checked without a display
/// (`--overlay-dump-png <dir>`). Prints the computed pixel sizes.
pub fn dump_png(dir: &std::path::Path) {
    use crate::control::RunState;
    use crate::overlay_draw::*;
    let _ = std::fs::create_dir_all(dir);
    let user_scale = 0.85f32;
    for &(sw, sh) in &[(1920, 1080), (2560, 1440), (2880, 1800)] {
        let sf = screen_factor(sw, sh);
        let eff = (sf * user_scale).clamp(0.5, 3.2);
        let ts = caption_text_scale(eff);
        let tp = bar_text_scale(eff);
        println!(
            "{sw}x{sh}: screen_factor={sf:.2} eff={eff:.2} caption_text={ts:.2}x (cap height {:.1}px, advance {:.1}px) bar_text={tp:.2}x (cap height {:.1}px) paw width ~{:.0}px",
            7.0 * ts, 6.0 * ts, 7.0 * tp, 24.0 * eff * PAW_K
        );
        for (tag, bg) in [("light", (236u8, 238u8, 244u8)), ("dark", (28, 30, 38))] {
            // caption bubble + paw
            let (pw, ph) = paw_window_size(eff);
            let mut buf = vec![0u8; (pw * ph * 4) as usize];
            draw_paw_and_bubble(
                &mut buf, pw, ph, 44.0 * eff, ph as f32 * 0.32, 1.0, 1.0, PawMood::Click, 0.0, None, None, 0.0,
                "Clicking Submit", Some("Typing email address"), false, Theme::Halftone, sf, user_scale,
            );
            write_png(&dir.join(format!("caption_{sw}x{sh}_{tag}.png")), pw, ph, &buf, bg);
            // status bar
            let (bw, bh) = pill_size(eff);
            let mut bbuf = vec![0u8; (bw * bh * 4) as usize];
            let mut spark = [0.0f32; 24];
            for (i, v) in spark.iter_mut().enumerate() {
                *v = ((i as f32 * 0.7).sin() * 0.5 + 0.5) * 0.9;
            }
            draw_status_pill(&mut bbuf, bw, bh, 1.0, 1.0, "Click (812,430)", 42, 187, "Laptop", RunState::Running, &spark, Theme::Halftone, sf, user_scale);
            write_png(&dir.join(format!("statusbar_{sw}x{sh}_{tag}.png")), bw, bh, &bbuf, bg);
            println!("  {tag}: caption window {pw}x{ph}, status bar {bw}x{bh}");
        }
    }
}

/// Premultiplied BGRA over an opaque background colour -> uncompressed RGB PNG.
fn write_png(path: &std::path::Path, w: i32, h: i32, bgra: &[u8], bg: (u8, u8, u8)) {
    let mut raw = Vec::with_capacity((w * h * 3 + h) as usize);
    for y in 0..h {
        raw.push(0u8);
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let a = bgra[i + 3] as u32;
            let over = |c: u8, b: u8| -> u8 { (c as u32 + b as u32 * (255 - a) / 255).min(255) as u8 };
            raw.push(over(bgra[i + 2], bg.0));
            raw.push(over(bgra[i + 1], bg.1));
            raw.push(over(bgra[i], bg.2));
        }
    }
    let mut z = vec![0x78u8, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        z.push(if chunks.peek().is_none() { 1 } else { 0 });
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in &raw {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    fn crc(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    let _ = std::fs::write(path, out);
}
