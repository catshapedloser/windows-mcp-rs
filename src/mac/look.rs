//! Native macOS Vision `Look` implementation:
//! - In-process Apple Vision OCR (`VNRecognizeTextRequest` via `native/vision_ocr_mac.mm`, zero subprocesses)
//! - Live BGRA color/pixel sampling (dominant palette, tone/luminance, 3x3 spatial color map, 56x18 ASCII preview)
//! - Sub-millisecond ARM64 NEON SIMD dirty-rect change reporting via `crate::vision_ring::global_ring()`

use std::collections::HashMap;
use std::ffi::CStr;
use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

use crate::mac::ffi::{self, CGPoint, CGRect, CGSize};
use crate::vision_ring::{self, BgraDiffSummary};
use crate::AppState;

extern "C" {
    fn wmcp_mac_vision_ocr_bgra(
        bgra: *const u8,
        width: u32,
        height: u32,
        stride_bytes: u32,
        accurate: i32,
        out_json_utf8: *mut *mut std::ffi::c_char,
        out_len: *mut usize,
    ) -> i32;
    fn wmcp_mac_vision_free(ptr: *mut std::ffi::c_char);
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub cx: i32,
    pub cy: i32,
}

/// Runs Apple's native Vision framework (`VNRecognizeTextRequest`) directly on a top-down BGRA buffer.
pub fn recognize_text_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    accurate: bool,
) -> Result<Vec<OcrLine>, String> {
    let stride = width.checked_mul(4).ok_or("width overflow")?;
    let expected = (stride as usize).checked_mul(height as usize).ok_or("size overflow")?;
    if width == 0 || height == 0 || bgra.len() < expected {
        return Err(format!(
            "invalid BGRA buffer for Vision OCR: {}x{}, len={}, expected={}",
            width,
            height,
            bgra.len(),
            expected
        ));
    }

    let mut out_ptr: *mut std::ffi::c_char = std::ptr::null_mut();
    let mut out_len: usize = 0;
    let rc = unsafe {
        wmcp_mac_vision_ocr_bgra(
            bgra.as_ptr(),
            width,
            height,
            stride,
            if accurate { 1 } else { 0 },
            &mut out_ptr,
            &mut out_len,
        )
    };
    if rc != 0 {
        if !out_ptr.is_null() {
            unsafe { wmcp_mac_vision_free(out_ptr) };
        }
        return Err(format!("Apple Vision VNRecognizeTextRequest failed (code {rc})"));
    }
    if out_ptr.is_null() {
        return Ok(Vec::new());
    }
    let json_str = unsafe {
        let s = CStr::from_ptr(out_ptr).to_string_lossy().into_owned();
        wmcp_mac_vision_free(out_ptr);
        s
    };
    let mut lines: Vec<OcrLine> =
        serde_json::from_str(&json_str).map_err(|e| format!("Vision JSON parse error: {e}"))?;
    // Sort top-to-bottom, then left-to-right for natural reading order
    lines.sort_by(|a, b| a.y.cmp(&b.y).then_with(|| a.x.cmp(&b.x)));
    Ok(lines)
}

#[derive(Clone, Debug, PartialEq)]
pub enum LookSource {
    Screen,
    Region { x: i32, y: i32, w: i32, h: i32 },
    Window(String),
    File(String),
    Url(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LookArgs {
    pub question: String,
    pub source: LookSource,
    pub accurate: bool,
}

fn str_arg(a: &Value, k: &str) -> Option<String> {
    a.get(k)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn parse_look_args(a: &Value) -> Result<LookArgs, String> {
    let question = str_arg(a, "question")
        .unwrap_or_else(|| "Describe what is visible and read all text.".to_string());
    let engine = str_arg(a, "engine").unwrap_or_else(|| "auto".to_string());
    let accurate = !engine.eq_ignore_ascii_case("fast");

    let source = if let Some(file) = str_arg(a, "file") {
        LookSource::File(file)
    } else if let Some(url) = str_arg(a, "url") {
        LookSource::Url(url)
    } else if let Some(arr) = a.get("region").and_then(|v| v.as_array()) {
        if arr.len() != 4 {
            return Err("region must be [x, y, width, height]".into());
        }
        let vals: Vec<i32> = arr
            .iter()
            .map(|v| v.as_i64().map(|n| n as i32))
            .collect::<Option<Vec<_>>>()
            .ok_or("region elements must be integers")?;
        if vals[2] <= 0 || vals[3] <= 0 {
            return Err("region width and height must be positive".into());
        }
        LookSource::Region {
            x: vals[0],
            y: vals[1],
            w: vals[2],
            h: vals[3],
        }
    } else if let Some(win_val) = a.get("window").filter(|v| !v.is_null()) {
        let ws = if let Some(s) = win_val.as_str() {
            s.trim().to_string()
        } else if let Some(n) = win_val.as_i64() {
            n.to_string()
        } else {
            return Err("window must be a title string or numeric window id".into());
        };
        if ws.is_empty() {
            LookSource::Screen
        } else {
            LookSource::Window(ws)
        }
    } else {
        // Default to screen capture (screen=true or omitted)
        LookSource::Screen
    };

    Ok(LookArgs {
        question,
        source,
        accurate,
    })
}

fn color_name(r: u8, g: u8, b: u8) -> &'static str {
    let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let l = (max + min) * 0.5;
    if d < 0.08 {
        if l < 0.14 {
            return "black/charcoal";
        }
        if l < 0.35 {
            return "dark gray";
        }
        if l < 0.65 {
            return "gray";
        }
        if l < 0.88 {
            return "light gray";
        }
        return "white";
    }
    let hue = if max == rf {
        ((gf - bf) / d).rem_euclid(6.0) * 60.0
    } else if max == gf {
        ((bf - rf) / d + 2.0) * 60.0
    } else {
        ((rf - gf) / d + 4.0) * 60.0
    };
    let tone = if l < 0.25 {
        "dark "
    } else if l > 0.72 {
        "pastel "
    } else {
        ""
    };
    match (tone, hue as u32) {
        ("dark ", 0..=20 | 340..=360) => "dark red",
        ("pastel ", 0..=20 | 340..=360) => "pastel pink/rose",
        (_, 0..=20 | 340..=360) => "red",
        (_, 21..=45) => "orange/peach",
        (_, 46..=70) => "yellow/gold",
        ("dark ", 71..=165) => "dark green",
        ("pastel ", 71..=165) => "pastel mint/green",
        (_, 71..=165) => "green",
        (_, 166..=200) => "cyan/teal",
        ("dark ", 201..=255) => "dark blue",
        ("pastel ", 201..=255) => "pastel sky blue",
        (_, 201..=255) => "blue",
        ("dark ", 256..=305) => "dark purple",
        ("pastel ", 256..=305) => "pastel lavender/violet",
        (_, 256..=305) => "purple/violet",
        _ => "magenta/pink",
    }
}

/// Runs native macOS Vision OCR + color/luminance/spatial sampling + SIMD dirty-rect reporting
/// on a top-down BGRA pixel buffer.
pub fn analyze_bgra_frame(
    bgra: &[u8],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    question: &str,
    backend: &str,
    diff: Option<&BgraDiffSummary>,
    accurate: bool,
) -> String {
    let w = width as usize;
    let h = height as usize;
    let sx = (w / 160).max(1);
    let sy = (h / 90).max(1);
    let mut bins: HashMap<(u8, u8, u8), u64> = HashMap::new();
    let mut total_samples: u64 = 0;
    let mut luma_sum: f64 = 0.0;
    let mut zone_rgb = [[(0u64, 0u64, 0u64, 0u64); 3]; 3];

    if w > 0 && h > 0 && bgra.len() >= w * h * 4 {
        for y in (0..h).step_by(sy) {
            let zy = (y * 3 / h).min(2);
            for x in (0..w).step_by(sx) {
                let zx = (x * 3 / w).min(2);
                let i = (y * w + x) * 4;
                let b = bgra[i];
                let g = bgra[i + 1];
                let r = bgra[i + 2];
                let q = ((r & 0xE0) | 0x10, (g & 0xE0) | 0x10, (b & 0xE0) | 0x10);
                *bins.entry(q).or_insert(0) += 1;
                total_samples += 1;
                luma_sum += 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
                let z = &mut zone_rgb[zy][zx];
                z.0 += r as u64;
                z.1 += g as u64;
                z.2 += b as u64;
                z.3 += 1;
            }
        }
    }

    let avg_luma = luma_sum / total_samples.max(1) as f64;
    let mode = if avg_luma < 85.0 {
        "dark"
    } else if avg_luma > 175.0 {
        "light"
    } else {
        "mid-tone"
    };

    let mut sorted: Vec<((u8, u8, u8), u64)> = bins.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1));
    let palette: Vec<String> = sorted
        .iter()
        .take(6)
        .map(|&((r, g, b), cnt)| {
            let pct = cnt as f64 / total_samples.max(1) as f64 * 100.0;
            format!("#{r:02X}{g:02X}{b:02X} ({}, {:.1}%)", color_name(r, g, b), pct)
        })
        .collect();

    let mut grid = String::new();
    let row_names = ["Top", "Mid", "Bot"];
    for zy in 0..3 {
        let mut cells = Vec::new();
        for zx in 0..3 {
            let (rs, gs, bs, cnt) = zone_rgb[zy][zx];
            let c = cnt.max(1);
            let (r, g, b) = ((rs / c) as u8, (gs / c) as u8, (bs / c) as u8);
            cells.push(format!("{:<18} (#{r:02X}{g:02X}{b:02X})", color_name(r, g, b)));
        }
        grid.push_str(&format!("  {}: {}\n", row_names[zy], cells.join(" | ")));
    }

    let pw = 56usize;
    let ph = 18usize;
    let ramp: &[u8] = b" .:-=+*#%@";
    let mut preview = String::new();
    if w > 0 && h > 0 && bgra.len() >= w * h * 4 {
        for py in 0..ph {
            let y = (py * h + h / 2) / ph;
            for px in 0..pw {
                let x = (px * w + w / 2) / pw;
                let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
                let lum = 0.299 * bgra[i + 2] as f32
                    + 0.587 * bgra[i + 1] as f32
                    + 0.114 * bgra[i] as f32;
                let idx = ((lum / 255.0) * (ramp.len() - 1) as f32).round() as usize;
                preview.push(ramp[idx.min(ramp.len() - 1)] as char);
            }
            preview.push('\n');
        }
    }

    let t_ocr = Instant::now();
    let ocr_text = match recognize_text_bgra(bgra, width, height, accurate) {
        Ok(lines) if !lines.is_empty() => {
            let ocr_ms = t_ocr.elapsed().as_millis();
            let mut s = format!("OCR Text ({} lines, {}ms):\n", lines.len(), ocr_ms);
            for item in lines.iter().take(200) {
                s.push_str(&format!(
                    "  ({},{}) [{}x{}, conf={:.2}] \"{}\"\n",
                    origin_x + item.cx,
                    origin_y + item.cy,
                    item.w,
                    item.h,
                    item.confidence,
                    item.text.replace('"', "'")
                ));
            }
            s
        }
        Ok(_) => format!(
            "OCR Text: (no text detected, {}ms)\n",
            t_ocr.elapsed().as_millis()
        ),
        Err(e) => format!("OCR Text: unavailable ({e})\n"),
    };

    let diff_line = match diff {
        Some(d) => format!("SIMD Ring Diff: {}\n", d.format_compact()),
        None => "SIMD Ring Diff: baseline frame cached in zero-retention RAM ring\n".to_string(),
    };

    format!(
        "Engine: native macOS Apple Vision (VNRecognizeTextRequest, level={}) + SIMD BGRA diff + color/luminance analyzer\n\
         Question: {question}\n\
         Source: {backend} | Image: {width}x{height} (origin {origin_x},{origin_y}) | Tone: {mode} (avg luminance {avg_luma:.0}/255)\n\
         {diff_line}\
         Dominant Colors: {}\n\
         3x3 Spatial Color Map:\n{grid}\
         Structural Preview (56x18 luminance):\n{preview}\
         {ocr_text}",
        if accurate { "accurate" } else { "fast" },
        palette.join(", ")
    )
}

fn capture_screen_or_region(
    rect: Option<CGRect>,
    display_id: Option<u32>,
) -> Result<(Vec<u8>, u32, u32, i32, i32, &'static str, Option<BgraDiffSummary>), String> {
    let (target_rect, target_did) = if let Some(r) = rect {
        (r, display_id)
    } else {
        let did = unsafe { ffi::CGMainDisplayID() };
        let bounds = unsafe { ffi::CGDisplayBounds(did) };
        (bounds, Some(did))
    };

    let (bgra, w, h, backend) = ffi::capture_region_bgra_in_memory(target_rect, target_did)
        .ok_or_else(|| {
            let hint = if unsafe { ffi::CGPreflightScreenCaptureAccess() } {
                String::new()
            } else {
                format!(
                    " (Screen Recording permission not granted for {})",
                    crate::mac::ax::exe_path()
                )
            };
            format!("native CoreGraphics BGRA capture returned no image{hint}")
        })?;

    let ox = target_rect.origin.x.round() as i32;
    let oy = target_rect.origin.y.round() as i32;
    // Clone into RAM ring buffer for zero-retention dirty-rect tracking
    let meta = vision_ring::global_ring().push_frame(ox, oy, w, h, bgra.clone());
    Ok((bgra, w, h, ox, oy, backend, meta.diff_from_prev))
}

fn find_window_rect(query: &str) -> Option<CGRect> {
    let q_low = query.to_ascii_lowercase();
    let wins = crate::mac::sys::windows_cg_only();
    for w in wins {
        let id_match = w.id.to_string() == query;
        let title_match = w.title.to_ascii_lowercase().contains(&q_low)
            || w.app.to_ascii_lowercase().contains(&q_low);
        if (id_match || title_match) && w.rect.w() > 4 && w.rect.h() > 4 {
            return Some(CGRect {
                origin: CGPoint {
                    x: w.rect.left as f64,
                    y: w.rect.top as f64,
                },
                size: CGSize {
                    width: w.rect.w() as f64,
                    height: w.rect.h() as f64,
                },
            });
        }
    }
    None
}

/// Top-level async handler for the MCP `Look` tool on macOS.
pub async fn run_look(_st: &AppState, args: &Value) -> Result<String, String> {
    let parsed = parse_look_args(args)?;
    match parsed.source {
        LookSource::File(path) => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            tokio::task::spawn_blocking(move || {
                let raw = std::fs::read(&path)
                    .map_err(|e| format!("failed to read file '{path}': {e}"))?;
                let (bgra, w, h) = ffi::decode_image_to_bgra(&raw)
                    .ok_or_else(|| format!("ImageIO could not decode image file '{path}'"))?;
                Ok(analyze_bgra_frame(&bgra, w, h, 0, 0, &q, "file:imageio", None, accurate))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Url(url) => {
            let resp = reqwest::Client::new()
                .get(&url)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
                .map_err(|e| format!("failed to fetch URL '{url}': {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("URL '{url}' returned HTTP {}", resp.status()));
            }
            let raw = resp
                .bytes()
                .await
                .map_err(|e| format!("failed reading URL body: {e}"))?
                .to_vec();
            let q = parsed.question;
            let accurate = parsed.accurate;
            tokio::task::spawn_blocking(move || {
                let (bgra, w, h) = ffi::decode_image_to_bgra(&raw)
                    .ok_or_else(|| "ImageIO could not decode image bytes from URL".to_string())?;
                Ok(analyze_bgra_frame(&bgra, w, h, 0, 0, &q, "url:imageio", None, accurate))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Region { x, y, w, h } => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            tokio::task::spawn_blocking(move || {
                let rect = CGRect {
                    origin: CGPoint {
                        x: x as f64,
                        y: y as f64,
                    },
                    size: CGSize {
                        width: w as f64,
                        height: h as f64,
                    },
                };
                let (bgra, bw, bh, ox, oy, backend, diff) = capture_screen_or_region(Some(rect), None)?;
                Ok(analyze_bgra_frame(
                    &bgra,
                    bw,
                    bh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                ))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Window(win_q) => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            tokio::task::spawn_blocking(move || {
                let rect = find_window_rect(&win_q)
                    .ok_or_else(|| format!("no visible window matching '{win_q}'"))?;
                let (bgra, bw, bh, ox, oy, backend, diff) = capture_screen_or_region(Some(rect), None)?;
                Ok(analyze_bgra_frame(
                    &bgra,
                    bw,
                    bh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                ))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
        LookSource::Screen => {
            let q = parsed.question;
            let accurate = parsed.accurate;
            tokio::task::spawn_blocking(move || {
                let (bgra, bw, bh, ox, oy, backend, diff) = capture_screen_or_region(None, None)?;
                Ok(analyze_bgra_frame(
                    &bgra,
                    bw,
                    bh,
                    ox,
                    oy,
                    &q,
                    backend,
                    diff.as_ref(),
                    accurate,
                ))
            })
            .await
            .map_err(|e| format!("Look task join error: {e}"))?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_look_arg_parsing() {
        let a1 = parse_look_args(&json!({"question": "What is on screen?"})).unwrap();
        assert_eq!(a1.source, LookSource::Screen);
        assert!(a1.accurate);

        let a2 = parse_look_args(&json!({
            "question": "Read corner",
            "region": [10, 20, 400, 300],
            "engine": "fast"
        }))
        .unwrap();
        assert_eq!(
            a2.source,
            LookSource::Region {
                x: 10,
                y: 20,
                w: 400,
                h: 300
            }
        );
        assert!(!a2.accurate);

        let a3 = parse_look_args(&json!({"question": "Check file", "file": "/tmp/a.png"})).unwrap();
        assert_eq!(a3.source, LookSource::File("/tmp/a.png".into()));

        let a4 = parse_look_args(&json!({"question": "Check window", "window": "Finder"})).unwrap();
        assert_eq!(a4.source, LookSource::Window("Finder".into()));

        assert!(parse_look_args(&json!({"question": "Bad", "region": [1, 2, 0, 10]})).is_err());
        assert!(parse_look_args(&json!({"question": "Bad", "region": [1, 2]})).is_err());
    }

    #[test]
    fn test_look_color_and_diff_analysis() {
        let (w, h) = (120u32, 90u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        // Fill with crisp blue (B=230, G=40, R=20, A=255)
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 230;
            px[1] = 40;
            px[2] = 20;
            px[3] = 255;
        }
        let mut bgra2 = bgra.clone();
        // Change a small white square in top-left
        for y in 0..10u32 {
            for x in 0..10u32 {
                let off = ((y * w + x) * 4) as usize;
                bgra2[off] = 255;
                bgra2[off + 1] = 255;
                bgra2[off + 2] = 255;
            }
        }
        let diff = vision_ring::diff_bgra_simd(&bgra, &bgra2, w, h, w * 4, 8).unwrap();
        let report = analyze_bgra_frame(
            &bgra2,
            w,
            h,
            0,
            0,
            "What color is the frame?",
            "synthetic",
            Some(&diff),
            false,
        );
        assert!(report.contains("native macOS Apple Vision"));
        assert!(report.contains("blue"));
        assert!(report.contains("changed=100px"));
        assert!(report.contains("dirty_rect=(0,0)-(9,9)"));
        assert!(report.contains("3x3 Spatial Color Map:"));
    }

    #[test]
    fn test_macos_vision_ocr_live_pipeline() {
        // Verify Apple Vision VNRecognizeTextRequest executes cleanly on a real BGRA buffer
        let (w, h) = (256u32, 64u32);
        let bgra = vec![255u8; (w * h * 4) as usize];
        let lines = recognize_text_bgra(&bgra, w, h, false).expect("Apple Vision OCR call must succeed");
        assert!(lines.is_empty(), "blank white frame should return 0 OCR lines");
    }
}
