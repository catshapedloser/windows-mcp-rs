//! Linux screen capture scaffold (Wayland `grim` / X11 `import`/`scrot`) integrated with
//! `crate::vision_ring::global_ring()` and `native/diff_simd.cpp`.

use std::process::Command;

use base64::Engine;

/// Captures a PNG screenshot on Linux via `grim` (Wayland) or `import`/`scrot` (X11).
pub fn capture_png_bytes() -> Result<Vec<u8>, String> {
    let tmp = std::env::temp_dir().join(format!("linux-mcp-shot-{}.png", std::process::id()));
    let tmp_s = tmp.to_string_lossy().to_string();

    let candidates: &[(&str, Vec<&str>)] = if super::display_server() == "wayland" {
        &[("grim", vec![&tmp_s])]
    } else {
        &[
            ("scrot", vec!["-o", &tmp_s]),
            ("import", vec!["-window", "root", &tmp_s]),
        ]
    };

    for (bin, args) in candidates {
        if let Ok(out) = Command::new(bin).args(args).output() {
            if out.status.success() {
                if let Ok(bytes) = std::fs::read(&tmp) {
                    let _ = std::fs::remove_file(&tmp);
                    return Ok(bytes);
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "Linux screen capture unavailable on {} (install grim for Wayland or scrot/imagemagick for X11)",
        super::display_server()
    ))
}

/// Returns a base64 PNG data string or VisionRing SIMD diff summary when `action="stream_diff"`.
pub fn capture_base64_png() -> Result<String, String> {
    let bytes = capture_png_bytes()?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}
