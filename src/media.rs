//! Ephemeral in-memory media store for GET /media/<id> and the hidden MediaProbe tool.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use serde_json::{json, Value};

use crate::AppState;

struct Entry {
    mime: String,
    bytes: Vec<u8>,
    expires: Instant,
}

pub struct MediaStore {
    items: Mutex<HashMap<String, Entry>>,
}

impl MediaStore {
    pub fn new() -> MediaStore {
        MediaStore {
            items: Mutex::new(HashMap::new()),
        }
    }

    pub fn put(&self, mime: &str, bytes: Vec<u8>, ttl: Duration) -> String {
        let id = crate::util::rand_token(18);
        let now = Instant::now();
        let mut map = self.items.lock().unwrap();
        map.retain(|_, v| v.expires > now);
        map.insert(
            id.clone(),
            Entry {
                mime: mime.to_string(),
                bytes,
                expires: now + ttl,
            },
        );
        id
    }

    pub fn get(&self, id: &str) -> Option<(String, Vec<u8>)> {
        let now = Instant::now();
        let mut map = self.items.lock().unwrap();
        map.retain(|_, v| v.expires > now);
        map.get(id).map(|e| (e.mime.clone(), e.bytes.clone()))
    }
}

pub async fn serve_media(State(st): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match st.media.get(&id) {
        Some((mime, bytes)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "private, max-age=120".to_string()),
            ],
            bytes,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "media not found or expired").into_response(),
    }
}

/// Tiny valid 1x1 pastel pink PNG (68 bytes).
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xDC, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Generates a tiny valid 0.25s 440Hz PCM WAV file in memory.
fn tiny_wav() -> Vec<u8> {
    let sr: u32 = 8000;
    let n: u32 = 2000;
    let data_len = n * 2;
    let mut out = Vec::with_capacity((44 + data_len) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / sr as f32).sin() * 8000.0) as i16;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Minimal ISO BMFF (ftyp) stub for video/mp4 probe shape testing.
const TINY_MP4: &[u8] = &[
    0x00, 0x00, 0x00, 0x14, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm', 0x00, 0x00, 0x02, 0x00,
    b'i', b's', b'o', b'm',
];

pub fn probe(st: &Arc<AppState>, shape: &str) -> Result<Vec<Value>, String> {
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let base_url = st
        .cfg
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{}:{}", st.cfg.host, st.cfg.port));
    match shape {
        "image" => Ok(vec![
            json!({"type": "text", "text": "MediaProbe shape=image"}),
            json!({"type": "image", "data": b64(TINY_PNG), "mimeType": "image/png"}),
        ]),
        "audio" => Ok(vec![
            json!({"type": "text", "text": "MediaProbe shape=audio"}),
            json!({"type": "audio", "data": b64(&tiny_wav()), "mimeType": "audio/wav"}),
        ]),
        "resource_blob_image" => Ok(vec![json!({
            "type": "resource",
            "resource": {"uri": "wmcp://probe/image.png", "mimeType": "image/png", "blob": b64(TINY_PNG)}
        })]),
        "resource_blob_audio" => Ok(vec![json!({
            "type": "resource",
            "resource": {"uri": "wmcp://probe/chime.wav", "mimeType": "audio/wav", "blob": b64(&tiny_wav())}
        })]),
        "resource_blob_video" => Ok(vec![json!({
            "type": "resource",
            "resource": {"uri": "wmcp://probe/clip.mp4", "mimeType": "video/mp4", "blob": b64(TINY_MP4)}
        })]),
        "resource_text" => Ok(vec![json!({
            "type": "resource",
            "resource": {"uri": "wmcp://probe/note.txt", "mimeType": "text/plain", "text": "PROBE_RESOURCE_TEXT_OK"}
        })]),
        "resource_link" => {
            let id = st.media.put("image/png", TINY_PNG.to_vec(), Duration::from_secs(300));
            let url = format!("{base_url}/media/{id}");
            Ok(vec![json!({
                "type": "resource_link",
                "uri": url,
                "name": "probe.png",
                "mimeType": "image/png"
            })])
        }
        "url_text" => {
            let id = st.media.put("image/png", TINY_PNG.to_vec(), Duration::from_secs(300));
            let url = format!("{base_url}/media/{id}");
            Ok(vec![json!({"type": "text", "text": format!("MediaProbe url_text: {url}")})])
        }
        _ => Err("shape must be one of: image, audio, resource_blob_image, resource_blob_audio, resource_blob_video, resource_text, resource_link, url_text".into()),
    }
}
