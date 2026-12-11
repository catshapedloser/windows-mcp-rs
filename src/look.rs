//! Multimodal Look engine:
//! 1) Default FREE on-device engine: WinRT BitmapDecoder (PNG/JPG/WEBP/BMP/GIF) + Windows.Media.Ocr
//!    + dominant color palette + 3x3 spatial color/luminance map + compact Braille/block visual preview
//!    + local Windows speech-to-text for audio files.
//! 2) Optional free-tier Gemini API path (ONLY when `[rust] gemini_api_key` is set, enforcing
//!    `[rust] look_daily_cap` default 50/day).

use std::collections::HashMap;
use std::path::Path;

use base64::Engine;
use serde_json::{json, Value};
use windows::Graphics::Imaging::{BitmapDecoder, BitmapPixelFormat};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

use crate::capture::Frame;
use crate::ocr::Ocr;

/// Decodes any image format supported by Windows Imaging Component (PNG, JPEG, WEBP, BMP, GIF, TIFF)
/// into a top-down BGRA `Frame` using WinRT `BitmapDecoder`.
pub fn decode_image_bytes(bytes: &[u8]) -> Result<Frame, String> {
    let stream = InMemoryRandomAccessStream::new().map_err(|e| format!("InMemoryRandomAccessStream: {e}"))?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|e| format!("CreateDataWriter: {e}"))?;
    writer.WriteBytes(bytes).map_err(|e| format!("WriteBytes: {e}"))?;
    writer
        .StoreAsync()
        .map_err(|e| format!("StoreAsync: {e}"))?
        .get()
        .map_err(|e| format!("StoreAsync.get: {e}"))?;
    let _ = writer.DetachStream();
    stream.Seek(0).map_err(|e| format!("Seek: {e}"))?;

    let decoder = BitmapDecoder::CreateAsync(&stream)
        .map_err(|e| format!("BitmapDecoder::CreateAsync: {e}"))?
        .get()
        .map_err(|e| format!("BitmapDecoder::CreateAsync.get: {e}"))?;
    let w = decoder.PixelWidth().map_err(|e| format!("PixelWidth: {e}"))?;
    let h = decoder.PixelHeight().map_err(|e| format!("PixelHeight: {e}"))?;
    let bmp = decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| format!("GetSoftwareBitmapAsync: {e}"))?
        .get()
        .map_err(|e| format!("GetSoftwareBitmapAsync.get: {e}"))?;
    let bgra = windows::Graphics::Imaging::SoftwareBitmap::Convert(&bmp, BitmapPixelFormat::Bgra8)
        .map_err(|e| format!("SoftwareBitmap::Convert: {e}"))?;

    let expected = (w as usize) * (h as usize) * 4;
    let buf = windows::Storage::Streams::Buffer::Create(expected as u32)
        .map_err(|e| format!("Buffer::Create: {e}"))?;
    bgra.CopyToBuffer(&buf).map_err(|e| format!("CopyToBuffer: {e}"))?;
    let reader = windows::Storage::Streams::DataReader::FromBuffer(&buf)
        .map_err(|e| format!("DataReader::FromBuffer: {e}"))?;
    let mut data = vec![0u8; expected];
    reader.ReadBytes(&mut data).map_err(|e| format!("ReadBytes: {e}"))?;
    Ok(Frame {
        left: 0,
        top: 0,
        w,
        h,
        data,
    })
}

fn color_name(r: u8, g: u8, b: u8) -> &'static str {
    let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let l = (max + min) * 0.5;
    if d < 0.08 {
        if l < 0.14 { return "black/charcoal"; }
        if l < 0.35 { return "dark gray"; }
        if l < 0.65 { return "gray"; }
        if l < 0.88 { return "light gray"; }
        return "white";
    }
    let hue = if max == rf {
        ((gf - bf) / d).rem_euclid(6.0) * 60.0
    } else if max == gf {
        ((bf - rf) / d + 2.0) * 60.0
    } else {
        ((rf - gf) / d + 4.0) * 60.0
    };
    let tone = if l < 0.25 { "dark " } else if l > 0.72 { "pastel " } else { "" };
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

/// Runs free on-device visual analysis on a BGRA `Frame`:
/// dimensions, brightness/theme, top dominant colors, 3x3 spatial color grid,
/// compact ASCII/Unicode luminance preview, and Windows.Media.Ocr text with coordinates.
pub fn analyze_frame_local(frame: &Frame, ocr: &Ocr, question: &str) -> String {
    let w = frame.w as usize;
    let h = frame.h as usize;
    if w == 0 || h == 0 || frame.data.len() < w * h * 4 {
        return "Empty frame.".into();
    }

    // Sample pixels on a stride for fast (<10ms) color/luminance statistics
    let sx = (w / 160).max(1);
    let sy = (h / 120).max(1);
    let mut bins: HashMap<(u8, u8, u8), u64> = HashMap::new();
    let mut total_samples: u64 = 0;
    let mut luma_sum: f64 = 0.0;
    let mut zone_rgb = [[(0u64, 0u64, 0u64, 0u64); 3]; 3];

    for y in (0..h).step_by(sy) {
        let zy = (y * 3 / h).min(2);
        for x in (0..w).step_by(sx) {
            let zx = (x * 3 / w).min(2);
            let i = (y * w + x) * 4;
            let b = frame.data[i];
            let g = frame.data[i + 1];
            let r = frame.data[i + 2];
            // Quantize to 5-bit buckets for dominant palette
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

    let avg_luma = luma_sum / total_samples.max(1) as f64;
    let mode = if avg_luma < 85.0 { "dark" } else if avg_luma > 175.0 { "light" } else { "mid-tone" };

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

    // 3x3 spatial color map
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

    // Compact 56x18 luminance structural preview (ASCII shading)
    let pw = 56usize;
    let ph = 18usize;
    let ramp: &[u8] = b" .:-=+*#%@";
    let mut preview = String::new();
    for py in 0..ph {
        let y = (py * h + h / 2) / ph;
        for px in 0..pw {
            let x = (px * w + w / 2) / pw;
            let i = (y.min(h - 1) * w + x.min(w - 1)) * 4;
            let lum = 0.299 * frame.data[i + 2] as f32 + 0.587 * frame.data[i + 1] as f32 + 0.114 * frame.data[i] as f32;
            let idx = ((lum / 255.0) * (ramp.len() - 1) as f32).round() as usize;
            preview.push(ramp[idx.min(ramp.len() - 1)] as char);
        }
        preview.push('\n');
    }

    // On-device Windows.Media.Ocr
    let ocr_text = match ocr.recognize(frame) {
        Ok(lines) if !lines.is_empty() => {
            let mut s = format!("OCR Text ({} lines):\n", lines.len());
            for item in lines.iter().take(200) {
                s.push_str(&format!("  ({},{}) \"{}\"\n", item.cx, item.cy, item.text.replace('"', "'")));
            }
            s
        }
        Ok(_) => "OCR Text: (no text detected)\n".into(),
        Err(e) => format!("OCR Text: unavailable ({e})\n"),
    };

    format!(
        "Engine: on-device (free local Windows.Media.Ocr + color/layout/luminance analyzer)\n\
         Question: {question}\n\
         Image: {}x{} (origin {},{}), overall tone: {mode} (avg luminance {avg_luma:.0}/255)\n\
         Dominant Colors: {}\n\
         3x3 Spatial Color Map:\n{grid}\
         Structural Preview (56x18 luminance):\n{preview}\
         {ocr_text}",
        frame.w,
        frame.h,
        frame.left,
        frame.top,
        palette.join(", ")
    )
}

/// Checks and increments the daily free-tier Gemini API usage counter in `<cfg_dir>/look_usage.json`.
fn check_and_bump_cap(cfg_dir: &Path, cap: u32) -> Result<u32, String> {
    let path = cfg_dir.join("look_usage.json");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut cur: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"date": today, "count": 0}));
    let count = if cur["date"].as_str() == Some(today.as_str()) {
        cur["count"].as_u64().unwrap_or(0) as u32
    } else {
        0
    };
    if count >= cap {
        return Err(format!("Daily Look Gemini API cap reached ({count}/{cap} for {today}). Increase [rust] look_daily_cap or use engine='on-device'."));
    }
    let next = count + 1;
    cur = json!({"date": today, "count": next});
    let _ = std::fs::write(&path, cur.to_string());
    Ok(next)
}

/// Calls the free-tier Gemini API with inline base64 media (only when `gemini_api_key` is configured).
pub async fn call_gemini_api(
    api_key: &str,
    model: &str,
    cfg_dir: &Path,
    cap: u32,
    question: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<String, String> {
    if bytes.len() > 15 * 1024 * 1024 {
        return Err("Media exceeds 15 MB inline limit for Look.".into());
    }
    let used = check_and_bump_cap(cfg_dir, cap)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let body = json!({
        "contents": [{
            "parts": [
                {"text": question},
                {"inline_data": {"mime_type": mime, "data": b64}}
            ]
        }]
    });
    let tmp = std::env::temp_dir().join(format!("wmcp_look_{}.json", crate::util::rand_token(8)));
    std::fs::write(&tmp, body.to_string()).map_err(|e| format!("write temp req: {e}"))?;
    let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
    let out = tokio::process::Command::new("curl.exe")
        .args([
            "-sS",
            "--max-time",
            "30",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("x-goog-api-key: {api_key}"),
            "-X",
            "POST",
            "--data-binary",
            &format!("@{}", tmp.display()),
            &url,
        ])
        .creation_flags(0x0800_0000)
        .output()
        .await;
    let _ = std::fs::remove_file(&tmp);
    let out = out.map_err(|e| format!("curl failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("Gemini API HTTP call failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("invalid Gemini API JSON: {e}"))?;
    if let Some(err) = v.get("error") {
        let msg = err["message"].as_str().unwrap_or("unknown API error");
        return Err(format!("Gemini API error: {msg}"));
    }
    let text = v["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if text.is_empty() {
        return Err("Gemini API returned an empty response.".into());
    }
    Ok(format!("Engine: gemini-api ({model}, free-tier daily usage {used}/{cap})\n{text}"))
}

pub fn mime_from_path(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

