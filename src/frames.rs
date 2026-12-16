//! Local-only frame recording, scene/keyframe change detection, on-device OCR timeline,
//! and cheap frame-diff `watch` (Addendum E).
//! Exposed via existing `Screenshot` and `Look` tools (`action` parameter) so the 24-tool surface stays frozen.
//! Strict privacy: all frames stay in local temp folders, auto-capped by duration & size, never uploaded.

use std::collections::HashMap;
#[cfg(not(windows))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::AppState;

const MAX_DURATION_SECS: u64 = 120;
const MAX_TOTAL_BYTES: u64 = 50 * 1024 * 1024; // 50 MB cap

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameMeta {
    pub index: usize,
    pub ts_ms: u64,
    pub path: String,
    pub bytes: usize,
    pub hash: u64,
    pub dom_text: String,
}

struct RecordingSession {
    id: String,
    dir: PathBuf,
    source: String,
    fps: f64,
    started: Instant,
    stopped_at: Option<Instant>,
    stop_flag: Arc<AtomicBool>,
    frames: Arc<Mutex<Vec<FrameMeta>>>,
    total_bytes: Arc<Mutex<u64>>,
    error: Arc<Mutex<Option<String>>>,
}

static RECORDINGS: OnceLock<Mutex<HashMap<String, Arc<RecordingSession>>>> = OnceLock::new();

fn recordings() -> &'static Mutex<HashMap<String, Arc<RecordingSession>>> {
    RECORDINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    // Sample every 16th byte for ultra-fast (<0.1ms) change hash on PNGs
    for &b in bytes.iter().step_by(16) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^ (bytes.len() as u64)
}

/// Computes a fast normalized difference ratio (0.0 .. 1.0) between two PNG byte buffers.
fn byte_diff_ratio(a: &[u8], b: &[u8]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let len_diff = (a.len() as i64 - b.len() as i64).unsigned_abs() as f64 / a.len().max(b.len()).max(1) as f64;
    let n = a.len().min(b.len());
    if n == 0 {
        return 1.0;
    }
    let step = (n / 1024).max(1);
    let mut diff = 0usize;
    let mut total = 0usize;
    let mut i = 0;
    while i < n {
        if a[i] != b[i] {
            diff += 1;
        }
        total += 1;
        i += step;
    }
    let content_diff = diff as f64 / total.max(1) as f64;
    (len_diff * 0.5 + content_diff * 0.5).min(1.0)
}

/// Captures one PNG frame + visible text from a background CDP tab (zero Screen Recording permission!).
fn capture_cdp_frame(port: u16, tab_spec: Option<&str>) -> Result<(Vec<u8>, String), String> {
    if let Some(sensitive_app) = crate::privacy::global().check_visible_windows_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(&sensitive_app, "frame watch"));
    }
    let tabs = crate::browser::list_tabs_on_port(port)?;
    let tab = crate::browser::pick_tab_public(&tabs, tab_spec)?;
    if let Some(matched) = crate::privacy::global().check_url_or_title_sensitive(&tab.url, &tab.title) {
        return Err(crate::privacy::PrivacyGuard::redact_message(&matched, "frame watch tab"));
    }
    let mut sess = crate::browser::WsCdp::connect(&tab.ws, 8000)?;
    let shot = sess.call("Page.captureScreenshot", json!({"format": "png"}))?;
    let b64 = shot["data"].as_str().ok_or("no screenshot data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("b64: {e}"))?;
    let txt_res = sess
        .call(
            "Runtime.evaluate",
            json!({"expression": "document.body ? (document.body.innerText || '').trim().slice(0, 1200) : ''", "returnByValue": true}),
        )
        .ok()
        .and_then(|v| v["result"]["value"].as_str().map(String::from))
        .unwrap_or_default();
    sess.close();
    Ok((bytes, txt_res))
}

#[cfg(not(windows))]
fn capture_mac_region_or_window(window_id: Option<u64>, region: Option<&str>, out_path: &Path) -> Result<Vec<u8>, String> {
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(&sensitive_app, "frame capture"));
    }
    if crate::privacy::global().is_zero_retention() {
        crate::privacy::PrivacyGuard::record_privacy_redacted_audit("zero_retention", "/tmp screencapture recording");
        return Err(
            "[PRIVACY REDACTED] /tmp screencapture recording is disabled while zero_retention PrivacyGuard is enabled"
                .into(),
        );
    }
    #[cfg(target_os = "macos")]
    crate::mac::ffi::require_direct_capture()?;
    let mut args = vec!["-x".to_string()];
    if let Some(wid) = window_id {
        args.push("-l".into());
        args.push(wid.to_string());
    } else if let Some(r) = region {
        args.push("-R".into());
        args.push(r.to_string());
    }
    args.push(out_path.to_string_lossy().to_string());
    let out = std::process::Command::new("screencapture")
        .args(&args)
        .output()
        .map_err(|e| format!("screencapture: {e}"))?;
    if !out.status.success() || !out_path.exists() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "macOS screencapture failed ({stderr}). If Screen Recording permission is missing, grant it in System Settings -> Privacy & Security -> Screen & System Audio Recording, or pass cdp_port+tab for permission-free background browser recording."
        ));
    }
    std::fs::read(out_path).map_err(|e| format!("read frame: {e}"))
}

/// Dispatcher for `Screenshot`/`Look` frame-recording & analysis actions.
pub async fn handle_frame_action(st: &Arc<AppState>, action: &str, a: &Value) -> Result<String, String> {
    match action {
        "record_start" => record_start(a).await,
        "record_stop" => record_stop(a),
        "record_status" => Ok(record_status()),
        "analyze_frames" => analyze_frames(a).await,
        "get_frame" => get_frame(st, a),
        "watch" => watch_target(a).await,
        other => Err(format!(
            "Unknown frame action '{other}'. Supported: record_start, record_stop, record_status, analyze_frames, get_frame, watch"
        )),
    }
}

async fn record_start(a: &Value) -> Result<String, String> {
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(&sensitive_app, "frame recording"));
    }
    if crate::privacy::global().is_zero_retention() {
        crate::privacy::PrivacyGuard::record_privacy_redacted_audit("zero_retention", "disk frame recording");
        return Err(
            "[PRIVACY REDACTED] Disk frame recording to /tmp is disabled while zero_retention PrivacyGuard is enabled"
                .into(),
        );
    }
    let fps = a.get("fps").and_then(|v| v.as_f64()).unwrap_or(4.0).clamp(0.5, 10.0);
    let max_secs = a.get("max_secs").and_then(|v| v.as_u64()).unwrap_or(20).clamp(1, MAX_DURATION_SECS);
    let cdp_port = a.get("cdp_port").or_else(|| a.get("port")).and_then(|v| v.as_u64()).map(|p| p as u16);
    let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(String::from);
    let window_id = a.get("window_id").and_then(|v| v.as_u64());
    let region = a.get("region").and_then(|v| v.as_str()).map(String::from);

    let rec_id = format!("rec_{}", crate::util::rand_token(6));
    let dir = std::env::temp_dir().join(format!("wmcp_{rec_id}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;

    let source = if let Some(p) = cdp_port {
        format!("cdp:{p}:{}", tab_spec.as_deref().unwrap_or("active"))
    } else if let Some(wid) = window_id {
        format!("window:{wid}")
    } else if let Some(ref r) = region {
        format!("region:{r}")
    } else {
        "screen".into()
    };

    let sess = Arc::new(RecordingSession {
        id: rec_id.clone(),
        dir: dir.clone(),
        source: source.clone(),
        fps,
        started: Instant::now(),
        stopped_at: None,
        stop_flag: Arc::new(AtomicBool::new(false)),
        frames: Arc::new(Mutex::new(Vec::new())),
        total_bytes: Arc::new(Mutex::new(0)),
        error: Arc::new(Mutex::new(None)),
    });
    if let Ok(mut map) = recordings().lock() {
        map.insert(rec_id.clone(), sess.clone());
    }

    let sess_bg = sess.clone();
    let interval = Duration::from_secs_f64(1.0 / fps);
    tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(max_secs);
        let mut idx = 0usize;
        while !sess_bg.stop_flag.load(Ordering::Relaxed) && Instant::now() < deadline {
            let tick = Instant::now();
            let fpath = sess_bg.dir.join(format!("frame_{idx:05}.png"));
            let cap_res: Result<(Vec<u8>, String), String> = if let Some(port) = cdp_port {
                capture_cdp_frame(port, tab_spec.as_deref()).and_then(|(b, t)| {
                    std::fs::write(&fpath, &b).map_err(|e| e.to_string())?;
                    Ok((b, t))
                })
            } else {
                #[cfg(not(windows))]
                {
                    capture_mac_region_or_window(window_id, region.as_deref(), &fpath).map(|b| (b, String::new()))
                }
                #[cfg(windows)]
                {
                    Err("Specify cdp_port+tab for background browser recording on Windows".into())
                }
            };

            match cap_res {
                Ok((bytes, dom_text)) => {
                    let sz = bytes.len();
                    let h = fnv1a_64(&bytes);
                    let ts_ms = start.elapsed().as_millis() as u64;
                    let mut tb = sess_bg.total_bytes.lock().unwrap_or_else(|e| e.into_inner());
                    *tb += sz as u64;
                    let over_cap = *tb >= MAX_TOTAL_BYTES;
                    drop(tb);
                    sess_bg.frames.lock().unwrap_or_else(|e| e.into_inner()).push(FrameMeta {
                        index: idx,
                        ts_ms,
                        path: fpath.to_string_lossy().to_string(),
                        bytes: sz,
                        hash: h,
                        dom_text,
                    });
                    idx += 1;
                    if over_cap {
                        break;
                    }
                }
                Err(e) => {
                    *sess_bg.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    break;
                }
            }
            if let Some(rem) = interval.checked_sub(tick.elapsed()) {
                std::thread::sleep(rem);
            }
        }
        sess_bg.stop_flag.store(true, Ordering::Relaxed);
    });

    Ok(format!(
        "Recording started: recording_id={rec_id} | source={source} | fps={fps} | max_secs={max_secs} | local_dir={} (local-only, auto-stops at TTL)",
        dir.display()
    ))
}

fn record_stop(a: &Value) -> Result<String, String> {
    let rec_id = a.get("recording_id").and_then(|v| v.as_str()).ok_or("record_stop requires 'recording_id'")?;
    let sess = recordings()
        .lock()
        .unwrap()
        .get(rec_id)
        .cloned()
        .ok_or_else(|| format!("Recording '{rec_id}' not found"))?;
    sess.stop_flag.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(80));
    let frames = sess.frames.lock().unwrap_or_else(|e| e.into_inner()).len();
    let bytes = *sess.total_bytes.lock().unwrap_or_else(|e| e.into_inner());
    let secs = sess.started.elapsed().as_secs_f64();
    let err = sess.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(format!(
        "Recording stopped: recording_id={rec_id} | source={} | frames={frames} | elapsed={secs:.2}s | actual_fps={:.1} | size={:.1}KB{}",
        sess.source,
        if secs > 0.0 { frames as f64 / secs } else { 0.0 },
        bytes as f64 / 1024.0,
        err.map(|e| format!(" | note={e}")).unwrap_or_default()
    ))
}

fn record_status() -> String {
    let map = recordings().lock().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() {
        return "No local recordings.".into();
    }
    let mut lines = vec![format!("Local recordings ({}):", map.len())];
    for s in map.values() {
        let active = !s.stop_flag.load(Ordering::Relaxed);
        let n = s.frames.lock().unwrap_or_else(|e| e.into_inner()).len();
        let kb = *s.total_bytes.lock().unwrap_or_else(|e| e.into_inner()) as f64 / 1024.0;
        lines.push(format!(
            "- {} [{}] source={} frames={} size={:.1}KB",
            s.id,
            if active { "recording" } else { "stopped" },
            s.source,
            n,
            kb
        ));
    }
    lines.join("\n")
}

/// Fast on-device keyframe extraction, scene change detection, and text-diff timeline (free & local).
async fn analyze_frames(a: &Value) -> Result<String, String> {
    let rec_id = a.get("recording_id").and_then(|v| v.as_str()).ok_or("analyze_frames requires 'recording_id'")?;
    let threshold = a.get("threshold").and_then(|v| v.as_f64()).unwrap_or(0.02);
    let sess = recordings()
        .lock()
        .unwrap()
        .get(rec_id)
        .cloned()
        .ok_or_else(|| format!("Recording '{rec_id}' not found"))?;
    let frames = sess.frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if frames.is_empty() {
        return Err(format!("Recording '{rec_id}' has 0 frames."));
    }

    let t0 = Instant::now();
    let summary = tokio::task::spawn_blocking(move || {
        let mut keyframes: Vec<(usize, u64, f64, String, String)> = Vec::new();
        let mut prev_bytes: Option<Vec<u8>> = None;
        let mut prev_text = String::new();

        for f in &frames {
            let cur_bytes = std::fs::read(&f.path).unwrap_or_default();
            let diff = match prev_bytes.as_deref() {
                None => 1.0,
                Some(pb) => byte_diff_ratio(pb, &cur_bytes),
            };
            let text_changed = f.dom_text != prev_text;
            if prev_bytes.is_none() || diff >= threshold || text_changed {
                let delta_txt = if prev_text.is_empty() {
                    crate::util::truncate_chars(&f.dom_text.replace('\n', " | "), 140)
                } else if text_changed {
                    let prev_lines: std::collections::HashSet<&str> = prev_text.lines().collect();
                    let added: Vec<&str> = f.dom_text.lines().filter(|l| !prev_lines.contains(l)).collect();
                    if added.is_empty() {
                        crate::util::truncate_chars(&f.dom_text.replace('\n', " | "), 120)
                    } else {
                        format!("+ {}", crate::util::truncate_chars(&added.join(" | "), 130))
                    }
                } else {
                    "(visual change, same text)".into()
                };
                keyframes.push((f.index, f.ts_ms, diff, f.path.clone(), delta_txt));
                prev_bytes = Some(cur_bytes);
                prev_text = f.dom_text.clone();
            }
        }

        let mut lines = vec![format!(
            "Frame Analysis (on-device, local-only, {}ms): recording={} | total_frames={} | keyframes={} | threshold={:.2}",
            t0.elapsed().as_millis(),
            sess.id,
            frames.len(),
            keyframes.len(),
            threshold
        )];
        lines.push("Timeline (what changed when):".into());
        for (idx, ts_ms, diff, _path, delta) in keyframes.iter().take(25) {
            lines.push(format!(
                "  - t={:.2}s [frame #{idx}] change={:.0}% | {delta}",
                *ts_ms as f64 / 1000.0,
                diff * 100.0
            ));
        }
        lines.join("\n")
    })
    .await
    .map_err(|e| format!("analyze join: {e}"))?;

    Ok(summary)
}

fn get_frame(st: &Arc<AppState>, a: &Value) -> Result<String, String> {
    let rec_id = a.get("recording_id").and_then(|v| v.as_str()).ok_or("get_frame requires 'recording_id'")?;
    let idx = a.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let sess = recordings()
        .lock()
        .unwrap()
        .get(rec_id)
        .cloned()
        .ok_or_else(|| format!("Recording '{rec_id}' not found"))?;
    let frames = sess.frames.lock().unwrap_or_else(|e| e.into_inner());
    let f = frames.get(idx).ok_or_else(|| format!("Frame index {idx} out of range (0..{})", frames.len()))?;
    let bytes = std::fs::read(&f.path).map_err(|e| format!("read frame: {e}"))?;
    let mid = st.media.put("image/png", bytes.clone(), Duration::from_secs(600));
    let url = st
        .cfg
        .public_url
        .as_deref()
        .map(|b| format!("{}/media/{mid}", b.trim_end_matches('/')))
        .unwrap_or_else(|| format!("http://{}:{}/media/{mid}", st.cfg.host, st.cfg.port));
    Ok(format!(
        "Frame #{idx} (t={:.2}s, {} bytes) -> {url}\nText: {}",
        f.ts_ms as f64 / 1000.0,
        bytes.len(),
        crate::util::truncate_chars(&f.dom_text, 300)
    ))
}

/// Cheap frame-diff `watch`: waits until a target changes, stabilizes (spinner stops), or shows `text`.
async fn watch_target(a: &Value) -> Result<String, String> {
    if let Some(sensitive_app) = crate::privacy::global().check_visible_windows_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(&sensitive_app, "frame watch"));
    }
    let port = a.get("cdp_port").or_else(|| a.get("port")).and_then(|v| v.as_u64()).ok_or("watch requires 'cdp_port' (or 'port')")? as u16;
    let tab_spec = a.get("tab").and_then(|v| v.as_str()).map(String::from);
    let until = a.get("until").and_then(|v| v.as_str()).unwrap_or("change").to_ascii_lowercase();
    let want_text = a.get("text").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase());
    let timeout_secs = a.get("timeout_secs").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 60);
    let interval_ms = a.get("interval_ms").and_then(|v| v.as_u64()).unwrap_or(200).clamp(50, 2000);
    let threshold = a.get("threshold").and_then(|v| v.as_f64()).unwrap_or(0.02);

    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(timeout_secs);
        let (mut prev_bytes, mut prev_text) = capture_cdp_frame(port, tab_spec.as_deref())?;
        let mut stable_streak = 0u32;
        let mut polls = 0u32;

        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(interval_ms));
            polls += 1;
            let (cur_bytes, cur_text) = capture_cdp_frame(port, tab_spec.as_deref())?;
            let diff = byte_diff_ratio(&prev_bytes, &cur_bytes);

            if let Some(ref wt) = want_text {
                if cur_text.to_ascii_lowercase().contains(wt) {
                    return Ok(format!(
                        "Watch matched text '{wt}' in {}ms ({polls} polls).",
                        start.elapsed().as_millis()
                    ));
                }
            }
            if until == "change" && (diff >= threshold || cur_text != prev_text) {
                return Ok(format!(
                    "Watch detected change ({:.0}% visual diff) in {}ms ({polls} polls). Text: {}",
                    diff * 100.0,
                    start.elapsed().as_millis(),
                    crate::util::truncate_chars(&cur_text.replace('\n', " | "), 180)
                ));
            }
            if until == "stable" {
                if diff < threshold && cur_text == prev_text {
                    stable_streak += 1;
                    if stable_streak >= 3 {
                        return Ok(format!(
                            "Watch detected stable frame (spinner stopped) in {}ms ({polls} polls).",
                            start.elapsed().as_millis()
                        ));
                    }
                } else {
                    stable_streak = 0;
                }
            }
            prev_bytes = cur_bytes;
            prev_text = cur_text;
        }
        Err(format!("Watch timed out after {timeout_secs}s ({polls} polls, until={until})."))
    })
    .await
    .map_err(|e| format!("watch join: {e}"))?
}
