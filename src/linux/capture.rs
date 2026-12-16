//! Linux screen capture (Wayland `grim -` / X11 `import png:-` RAM-only) integrated with
//! `PrivacyGuard`, `crate::vision_ring::global_ring()`, and `native/diff_simd.cpp`.

use std::process::Command;

use base64::Engine;

fn x11_png(area:Option<[i32;4]>)->Option<Vec<u8>>{
    let (w,h,mut bgra)=super::x11::capture(area)?;
    for p in bgra.chunks_exact_mut(4){p.swap(0,2);p[3]=255;}
    let mut bytes=vec![];
    let mut encoder=png::Encoder::new(&mut bytes,w,h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let ok=encoder.write_header().and_then(|mut writer|writer.write_image_data(&bgra));
    crate::vision_ring::zeroize_slice(&mut bgra);
    ok.ok().map(|_|bytes)
}

/// Captures a PNG screenshot on Linux directly into RAM via `grim -` (Wayland) or
/// `import -window root png:-` (X11), enforcing `PrivacyGuard` zero-retention.
pub fn capture_png_bytes() -> Result<Vec<u8>, String> {
    if let Some(sensitive_app) = crate::privacy::global().check_visible_windows_sensitive().or_else(|| crate::privacy::global().check_frontmost_sensitive()) {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "Linux screen capture",
        ));
    }

    if let Some(png)=x11_png(None){return Ok(png);}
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
        if let Some(png)=x11_png(region){return Ok(png);}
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


/// `[W34-02]` Zero-dependency binary PPM (`P6`) decoder converting RGB24 pixels directly to BGRA32
/// for Linux on-demand `VisionRing` population.
pub fn decode_ppm_p6_to_bgra(ppm: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if !ppm.starts_with(b"P6") {
        return None;
    }
    let mut i = 2usize;
    let mut nums: [u32; 3] = [0; 3];
    let mut got = 0usize;
    while got < 3 && i < ppm.len() {
        while i < ppm.len() && ppm[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < ppm.len() && ppm[i] == b'#' {
            while i < ppm.len() && ppm[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < ppm.len() && ppm[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        nums[got] = std::str::from_utf8(&ppm[start..i]).ok()?.parse::<u32>().ok()?;
        got += 1;
    }
    if got < 3 || i >= ppm.len() || !ppm[i].is_ascii_whitespace() {
        return None;
    }
    i += 1;
    let (w, h, maxval) = (nums[0], nums[1], nums[2]);
    if w == 0 || h == 0 || maxval != 255 {
        return None;
    }
    let px_count = (w as usize).checked_mul(h as usize)?;
    let rgb_len = px_count.checked_mul(3)?;
    if ppm.len() < i.checked_add(rgb_len)? {
        return None;
    }
    let rgb = &ppm[i..i + rgb_len];
    let mut bgra = Vec::with_capacity(px_count.checked_mul(4)?);
    for chunk in rgb.chunks_exact(3) {
        bgra.push(chunk[2]);
        bgra.push(chunk[1]);
        bgra.push(chunk[0]);
        bgra.push(255);
    }
    Some((w, h, bgra))
}

/// `[W34-02]` Captures a full-screen BGRA frame strictly into RAM via `grim -t ppm -` (Wayland)
/// or `import -window root ppm:-` (X11) so Linux `stream_diff` can populate `global_ring()`.
pub fn capture_bgra_on_demand() -> Option<(u32, u32, Vec<u8>)> {
    if crate::privacy::global().check_visible_windows_sensitive().is_some(){return None;}
    if let Some(frame)=super::x11::capture(None){return Some(frame);}
    let candidates: &[(&str, &[&str])] = if super::display_server() == "wayland" {
        &[("grim", &["-t", "ppm", "-"])]
    } else {
        &[("import", &["-window", "root", "ppm:-"])]
    };
    for (bin, args) in candidates {
        if let Ok(out) = Command::new(bin).args(*args).output() {
            if out.status.success() && !out.stdout.is_empty() {
                if let Some(decoded) = decode_ppm_p6_to_bgra(&out.stdout) {
                    return Some(decoded);
                }
            }
        }
    }
    None
}
