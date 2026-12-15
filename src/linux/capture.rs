//! Linux screen capture (Wayland `grim -` / X11 `import png:-` RAM-only) integrated with
//! `PrivacyGuard`, `crate::vision_ring::global_ring()`, and `native/diff_simd.cpp`.

use std::process::Command;

use base64::Engine;

/// Captures a PNG screenshot on Linux directly into RAM via `grim -` (Wayland) or
/// `import -window root png:-` (X11), enforcing `PrivacyGuard` zero-retention.
pub fn capture_png_bytes() -> Result<Vec<u8>, String> {
    if let Some(sensitive_app) = crate::privacy::global().check_visible_windows_sensitive().or_else(|| crate::privacy::global().check_frontmost_sensitive()) {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "Linux screen capture",
        ));
    }

    // Prefer strictly RAM-only stdout capture (zero /tmp disk writes).
    let ram_candidates: &[(&str, &[&str])] = if super::display_server() == "wayland" {
        &[("grim", &["-"])]
    } else {
        &[("import", &["-window", "root", "png:-"])]
    };

    for (bin, args) in ram_candidates {
        if let Ok(out) = Command::new(bin).args(*args).output() {
            if out.status.success() && !out.stdout.is_empty() {
                return Ok(out.stdout);
            }
        }
    }

    // Never touch disk when Zero-Retention PrivacyGuard is active.
    if crate::privacy::global().is_zero_retention() {
        return Err(format!(
            "Linux RAM-only screen capture unavailable on {} (install grim for Wayland or imagemagick `import` for X11; /tmp fallback blocked by Zero-Retention PrivacyGuard)",
            super::display_server()
        ));
    }

    // Non-zero-retention X11 fallback via scrot with immediate unlink.
    let tmp = std::env::temp_dir().join(format!("linux-mcp-shot-{}.png", std::process::id()));
    let tmp_s = tmp.to_string_lossy().to_string();
    if let Ok(out) = Command::new("scrot").args(["-o", &tmp_s]).output() {
        if out.status.success() {
            if let Ok(bytes) = std::fs::read(&tmp) {
                let _ = std::fs::remove_file(&tmp);
                return Ok(bytes);
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "Linux screen capture unavailable on {} (install grim for Wayland or imagemagick/scrot for X11)",
        super::display_server()
    ))
}

/// Returns a base64 PNG data string for the current Linux desktop.
pub fn capture_base64_png() -> Result<String, String> {
    let bytes = capture_png_bytes()?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}
