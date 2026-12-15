//! Windows.Media.Ocr (WinRT) text recognition on captured BGRA frames.
//! Features 4x4 tile-based changed-region OCR: if only a subset of tiles changed since the previous
//! frame, runs OCR only on the dirty bounding box and merges with cached lines outside it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::capture::{self, Frame};

#[derive(Clone)]
pub struct OcrLineItem {
    pub text: String,
    pub cx: i32,
    pub cy: i32,
}

const GRID: usize = 4;

struct OcrTileCache {
    left: i32,
    top: i32,
    orig_w: u32,
    orig_h: u32,
    dw: u32,
    dh: u32,
    tile_hashes: [u64; GRID * GRID],
    at: Instant,
    lines: Vec<OcrLineItem>,
}

fn compute_tile_hashes(buf: &[u8], w: u32, h: u32) -> [u64; GRID * GRID] {
    let mut hashes = [0xcbf29ce484222325u64; GRID * GRID];
    let tw = (w as usize / GRID).max(1);
    let th = (h as usize / GRID).max(1);
    let stride = w as usize * 4;
    for ty in 0..GRID {
        let y0 = ty * th;
        let y1 = if ty + 1 == GRID { h as usize } else { (ty + 1) * th };
        for tx in 0..GRID {
            let x0 = tx * tw;
            let x1 = if tx + 1 == GRID { w as usize } else { (tx + 1) * tw };
            let mut hv = hashes[ty * GRID + tx];
            let mut y = y0;
            while y < y1 {
                let row = y * stride;
                let mut x = x0;
                while x + 2 <= x1 {
                    let off = row + x * 4;
                    let word = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap());
                    hv ^= word;
                    hv = hv.wrapping_mul(0x100000001b3);
                    x += 8;
                }
                y += 4;
            }
            hashes[ty * GRID + tx] = hv;
        }
    }
    hashes
}

pub struct Ocr {
    engine: Option<OcrEngine>,
    max_dim: u32,
    cache: RefCell<Option<OcrTileCache>>,
}

impl Ocr {
    pub fn new() -> Ocr {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().ok();
        let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).min(1440);
        Ocr {
            engine,
            max_dim,
            cache: RefCell::new(None),
        }
    }

    fn recognize_raw(
        engine: &OcrEngine,
        bytes: &[u8],
        w: u32,
        h: u32,
        origin_x: i32,
        origin_y: i32,
        scale_x: f64,
        scale_y: f64,
    ) -> Result<Vec<OcrLineItem>, String> {
        let writer = DataWriter::new().map_err(|e| format!("DataWriter::new: {e}"))?;
        writer.WriteBytes(bytes).map_err(|e| format!("DataWriter::WriteBytes: {e}"))?;
        let ibuf = writer.DetachBuffer().map_err(|e| format!("DetachBuffer: {e}"))?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(
            &ibuf,
            BitmapPixelFormat::Bgra8,
            w as i32,
            h as i32,
        )
        .map_err(|e| format!("SoftwareBitmap: {e}"))?;

        let res = engine
            .RecognizeAsync(&bmp)
            .map_err(|e| format!("RecognizeAsync: {e}"))?
            .get()
            .map_err(|e| format!("RecognizeAsync.get: {e}"))?;

        let lines = res.Lines().map_err(|e| format!("Lines: {e}"))?;
        let mut out = Vec::new();
        for line in lines {
            let text = line.Text().map(|s| s.to_string()).unwrap_or_default();
            let text = crate::util::clean_name(&text);
            if text.is_empty() {
                continue;
            }
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            if let Ok(words) = line.Words() {
                for word in words {
                    if let Ok(r) = word.BoundingRect() {
                        min_x = min_x.min(r.X);
                        min_y = min_y.min(r.Y);
                        max_x = max_x.max(r.X + r.Width);
                        max_y = max_y.max(r.Y + r.Height);
                    }
                }
            }
            if !min_x.is_finite() || !max_x.is_finite() {
                continue;
            }
            let left = origin_x + (min_x as f64 * scale_x).round() as i32;
            let top = origin_y + (min_y as f64 * scale_y).round() as i32;
            let right = origin_x + (max_x as f64 * scale_x).round() as i32;
            let bottom = origin_y + (max_y as f64 * scale_y).round() as i32;
            out.push(OcrLineItem {
                text,
                cx: (left + right) / 2,
                cy: (top + bottom) / 2,
            });
        }
        Ok(out)
    }

    /// Recognizes text lines in `frame` and returns them with screen coordinates.
    pub fn recognize(&self, frame: &Frame) -> Result<Vec<OcrLineItem>, String> {
        let engine = self.engine.as_ref().ok_or("Windows.Media.Ocr engine unavailable")?;
        if frame.w == 0 || frame.h == 0 {
            return Ok(Vec::new());
        }
        let (owned_buf, w, h, scale_x, scale_y): (Option<Vec<u8>>, u32, u32, f64, f64) =
            if frame.w > self.max_dim || frame.h > self.max_dim {
                let max_w = if frame.w >= frame.h {
                    self.max_dim
                } else {
                    ((frame.w as u64 * self.max_dim as u64) / frame.h as u64).max(1) as u32
                };
                let (buf, dw, dh) = capture::downscale(frame, max_w);
                (Some(buf), dw, dh, frame.w as f64 / dw as f64, frame.h as f64 / dh as f64)
            } else {
                (None, frame.w, frame.h, 1.0, 1.0)
            };
        let bytes: &[u8] = owned_buf.as_deref().unwrap_or(&frame.data);
        let tile_hashes = compute_tile_hashes(bytes, w, h);

        // Check tile cache (valid for 8s on matching geometry)
        let mut partial_crop: Option<(u32, u32, u32, u32, Vec<OcrLineItem>)> = None;
        if let Some(c) = self.cache.borrow().as_ref() {
            if c.left == frame.left
                && c.top == frame.top
                && c.orig_w == frame.w
                && c.orig_h == frame.h
                && c.dw == w
                && c.dh == h
                && c.at.elapsed() < Duration::from_secs(8)
            {
                let mut dirty_count = 0usize;
                let (mut min_tx, mut min_ty, mut max_tx, mut max_ty) = (GRID, GRID, 0usize, 0usize);
                for ty in 0..GRID {
                    for tx in 0..GRID {
                        if c.tile_hashes[ty * GRID + tx] != tile_hashes[ty * GRID + tx] {
                            dirty_count += 1;
                            min_tx = min_tx.min(tx);
                            min_ty = min_ty.min(ty);
                            max_tx = max_tx.max(tx);
                            max_ty = max_ty.max(ty);
                        }
                    }
                }
                if dirty_count == 0 {
                    return Ok(c.lines.clone());
                }
                // If <= 6 tiles changed, OCR only the dirty bounding box (+24px margin)
                if dirty_count <= 6 && w >= 128 && h >= 128 {
                    let tw = (w / GRID as u32).max(1);
                    let th = (h / GRID as u32).max(1);
                    let cx0 = (min_tx as u32 * tw).saturating_sub(24);
                    let cy0 = (min_ty as u32 * th).saturating_sub(24);
                    let cx1 = (((max_tx + 1) as u32 * tw) + 24).min(w);
                    let cy1 = (((max_ty + 1) as u32 * th) + 24).min(h);
                    let cw = cx1.saturating_sub(cx0);
                    let ch = cy1.saturating_sub(cy0);
                    if cw * ch * 2 < w * h && cw >= 32 && ch >= 32 {
                        partial_crop = Some((cx0, cy0, cw, ch, c.lines.clone()));
                    }
                }
            }
        }

        let merged = if let Some((cx0, cy0, cw, ch, prev_lines)) = partial_crop {
            // Copy dirty sub-rect into contiguous BGRA buffer
            let mut sub = vec![0u8; (cw as usize) * (ch as usize) * 4];
            let src_stride = w as usize * 4;
            let dst_stride = cw as usize * 4;
            for y in 0..ch as usize {
                let s_off = (cy0 as usize + y) * src_stride + cx0 as usize * 4;
                let d_off = y * dst_stride;
                sub[d_off..d_off + dst_stride].copy_from_slice(&bytes[s_off..s_off + dst_stride]);
            }
            let ox = frame.left + (cx0 as f64 * scale_x).round() as i32;
            let oy = frame.top + (cy0 as f64 * scale_y).round() as i32;
            let ox1 = frame.left + ((cx0 + cw) as f64 * scale_x).round() as i32;
            let oy1 = frame.top + ((cy0 + ch) as f64 * scale_y).round() as i32;
            let fresh = Self::recognize_raw(engine, &sub, cw, ch, ox, oy, scale_x, scale_y)?;
            let mut kept: Vec<OcrLineItem> = prev_lines
                .into_iter()
                .filter(|l| l.cx < ox || l.cx > ox1 || l.cy < oy || l.cy > oy1)
                .collect();
            kept.extend(fresh);
            kept.sort_by_key(|l| (l.cy / 16, l.cx));
            kept
        } else {
            Self::recognize_raw(engine, bytes, w, h, frame.left, frame.top, scale_x, scale_y)?
        };

        *self.cache.borrow_mut() = Some(OcrTileCache {
            left: frame.left,
            top: frame.top,
            orig_w: frame.w,
            orig_h: frame.h,
            dw: w,
            dh: h,
            tile_hashes,
            at: Instant::now(),
            lines: merged.clone(),
        });
        Ok(merged)
    }
    /// `[W35-02]` Cropped live WinRT OCR helper for `watch_trigger(expect_ocr=...)`.
    pub fn recognize_bgra_region(
        bgra: &[u8],
        w: u32,
        h: u32,
        region_px: Option<[u32; 4]>,
    ) -> Result<String, &'static str> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|_| "winrt_ocr_unavailable")?;
        let (buf_owned, rw, rh) = if let Some([x0, y0, cw, ch]) = region_px {
            let x1 = x0.saturating_add(cw).min(w);
            let y1 = y0.saturating_add(ch).min(h);
            if x1 <= x0 || y1 <= y0 || w == 0 || h == 0 {
                return Ok(String::new());
            }
            let out_w = x1 - x0;
            let out_h = y1 - y0;
            let src_stride = (w as usize).saturating_mul(4);
            let dst_stride = (out_w as usize).saturating_mul(4);
            let mut sub = vec![0u8; dst_stride.saturating_mul(out_h as usize)];
            for row in 0..out_h as usize {
                let s_off = (y0 as usize + row) * src_stride + (x0 as usize) * 4;
                let d_off = row * dst_stride;
                if s_off + dst_stride <= bgra.len() {
                    sub[d_off..d_off + dst_stride].copy_from_slice(&bgra[s_off..s_off + dst_stride]);
                }
            }
            (Some(sub), out_w, out_h)
        } else {
            (None, w, h)
        };
        let slice = buf_owned.as_deref().unwrap_or(bgra);
        let lines = Self::recognize_raw(&engine, slice, rw, rh, 0, 0, 1.0, 1.0)
            .map_err(|_| "winrt_ocr_failed")?;
        Ok(lines
            .into_iter()
            .map(|l| l.text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" "))
    }

}
