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

/// `[W29-02]` Formats Linux crop geometry cleanly for negative-origin multi-monitor setups.
/// On Wayland (`grim -g`), signed negative monitor offsets are preserved verbatim (`"{x},{y} {w}x{h}"`).
/// On X11 (`import -crop`), clamping `x < 0` or `y < 0` shrinks `w`/`h` by the clipped delta so the crop box never shifts.
pub fn format_crop_geometry(wayland: bool, x: i32, y: i32, w: i32, h: i32) -> Result<String, String> {
    if w <= 0 || h <= 0 {
        return Err(format!("Invalid crop region [{x},{y},{w},{h}]: width and height must be positive"));
    }
    if wayland {
        Ok(format!("{x},{y} {w}x{h}"))
    } else {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let w0 = w.saturating_sub(x0.saturating_sub(x));
        let h0 = h.saturating_sub(y0.saturating_sub(y));
        if w0 <= 0 || h0 <= 0 {
            return Err(format!("Requested region [{x},{y},{w},{h}] does not intersect X11 root bounds"));
        }
        Ok(format!("{w0}x{h0}+{x0}+{y0}"))
    }
}

/// `[W27-01]` / `[W29-02]` Captures a PNG screenshot cropped to `[x, y, w, h]` when `region` is supplied
/// (using `grim -g` on Wayland or `import -crop` on X11, strictly RAM-only), returning an explicit error on crop failure.
pub fn capture_png_bytes_region(region: Option<[i32; 4]>) -> Result<Vec<u8>, String> {
    if let Some([x, y, w, h]) = region {
        if let Some(sensitive_app) = crate::privacy::global()
            .check_visible_windows_sensitive()
            .or_else(|| crate::privacy::global().check_frontmost_sensitive())
        {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "Linux screen capture",
            ));
        }
        let wayland = super::display_server() == "wayland";
        let geom = format_crop_geometry(wayland, x, y, w, h)?;
        if wayland {
            let out = Command::new("grim")
                .args(["-g", &geom, "-"])
                .output()
                .map_err(|e| format!("Wayland cropped capture (grim -g {geom}) failed: {e}"))?;
            if out.status.success() && !out.stdout.is_empty() {
                return Ok(out.stdout);
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let code = out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into());
            return Err(format!(
                "Wayland cropped capture (grim -g {geom}) failed (exit={code}, stderr={})",
                if stderr.is_empty() { "empty output" } else { &stderr }
            ));
        } else {
            let out = Command::new("import")
                .args(["-window", "root", "-crop", &geom, "+repage", "png:-"])
                .output()
                .map_err(|e| format!("X11 cropped capture (import -crop {geom}) failed: {e}"))?;
            if out.status.success() && !out.stdout.is_empty() {
                return Ok(out.stdout);
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let code = out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into());
            return Err(format!(
                "X11 cropped capture (import -crop {geom}) failed (exit={code}, stderr={})",
                if stderr.is_empty() { "empty output" } else { &stderr }
            ));
        }
    }
    capture_png_bytes()
}

/// Returns a base64 PNG data string for the current Linux desktop.
pub fn capture_base64_png() -> Result<String, String> {
    let bytes = capture_png_bytes()?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// `[W27-01]` Returns a base64 PNG data string cropped to optional `[x, y, w, h]`.
pub fn capture_base64_png_region(region: Option<[i32; 4]>) -> Result<String, String> {
    let bytes = capture_png_bytes_region(region)?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[cfg(test)]
mod w31_linux_capture_tests {
    use super::*;

    #[test]
    fn test_w31_format_crop_geometry_negative_origins() {
        assert_eq!(format_crop_geometry(false, -200, 50, 500, 400).unwrap(), "300x400+0+50");
        assert_eq!(format_crop_geometry(false, 10, -100, 400, 350).unwrap(), "400x250+10+0");
        assert!(format_crop_geometry(false, -500, 0, 300, 200).is_err());
        assert!(format_crop_geometry(false, 0, -400, 300, 200).is_err());
        assert_eq!(format_crop_geometry(true, -200, -100, 500, 400).unwrap(), "-200,-100 500x400");
        assert!(format_crop_geometry(true, 0, 0, 0, 100).is_err());
        assert!(format_crop_geometry(false, 0, 0, 100, -5).is_err());
    }
}
