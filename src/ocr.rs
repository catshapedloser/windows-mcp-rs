//! Windows.Media.Ocr (WinRT) text recognition on captured BGRA frames.
//! Features `AF-33` 8x8 tile-based incremental dirty-region OCR (`src/pilot/ocr_diff.rs`):
//! skips unchanged frames, crops strictly to 16 px-padded dirty bounding boxes, evicts
//! intersecting cached boxes cleanly, and wipes immediately on privacy blanking.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

use crate::capture::{self, Frame};
use crate::pilot::ocr_diff::{OcrTextBox, Rect};

#[derive(Clone)]
pub struct OcrLineItem {
    pub text: String,
    pub cx: i32,
    pub cy: i32,
}

struct OcrGeometry {
    left: i32,
    top: i32,
    orig_w: u32,
    orig_h: u32,
    dw: u32,
    dh: u32,
    at: Instant,
}

pub struct Ocr {
    engine: Option<OcrEngine>,
    max_dim: u32,
    cache: RefCell<Option<OcrGeometry>>,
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

    fn recognize_raw_boxes(
        engine: &OcrEngine,
        bytes: &[u8],
        w: u32,
        h: u32,
        crop_x: u32,
        crop_y: u32,
    ) -> Result<Vec<OcrTextBox>, String> {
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
            if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
                continue;
            }
            let x = crop_x.saturating_add(min_x.max(0.0).floor() as u32);
            let y = crop_y.saturating_add(min_y.max(0.0).floor() as u32);
            let bw = (max_x - min_x).max(1.0).ceil() as u32;
            let bh = (max_y - min_y).max(1.0).ceil() as u32;
            out.push(OcrTextBox {
                text,
                rect: Rect::new(x, y, bw, bh),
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

        let geom_valid = self.cache.borrow().as_ref().is_some_and(|c| {
            c.left == frame.left
                && c.top == frame.top
                && c.orig_w == frame.w
                && c.orig_h == frame.h
                && c.dw == w
                && c.dh == h
                && c.at.elapsed() < Duration::from_secs(8)
        });
        if !geom_valid {
            crate::pilot::ocr_diff::wipe_global_ocr_map();
        }

        let privacy_blanked = crate::privacy::global().check_frontmost_sensitive().is_some();
        let boxes = crate::pilot::ocr_diff::run_global_incremental_ocr(
            bytes,
            w,
            h,
            0,
            privacy_blanked,
            |crop_opt| {
                if let Some(c) = crop_opt {
                    if c.w == 0 || c.h == 0 {
                        return Ok(Vec::new());
                    }
                    let mut sub = vec![0u8; (c.w as usize) * (c.h as usize) * 4];
                    let src_stride = w as usize * 4;
                    let dst_stride = c.w as usize * 4;
                    for y in 0..c.h as usize {
                        let s_off = (c.y as usize + y) * src_stride + c.x as usize * 4;
                        let d_off = y * dst_stride;
                        if s_off + dst_stride <= bytes.len() {
                            sub[d_off..d_off + dst_stride]
                                .copy_from_slice(&bytes[s_off..s_off + dst_stride]);
                        }
                    }
                    Self::recognize_raw_boxes(engine, &sub, c.w, c.h, c.x, c.y)
                } else {
                    Self::recognize_raw_boxes(engine, bytes, w, h, 0, 0)
                }
            },
        )?;

        *self.cache.borrow_mut() = Some(OcrGeometry {
            left: frame.left,
            top: frame.top,
            orig_w: frame.w,
            orig_h: frame.h,
            dw: w,
            dh: h,
            at: Instant::now(),
        });

        let mut merged: Vec<OcrLineItem> = boxes
            .into_iter()
            .map(|b| {
                let cx = frame.left
                    + ((b.rect.x as f64 + b.rect.w as f64 * 0.5) * scale_x).round() as i32;
                let cy = frame.top
                    + ((b.rect.y as f64 + b.rect.h as f64 * 0.5) * scale_y).round() as i32;
                OcrLineItem {
                    text: b.text,
                    cx,
                    cy,
                }
            })
            .collect();
        merged.sort_by_key(|l| (l.cy / 16, l.cx));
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
        let lines = Self::recognize_raw_boxes(&engine, slice, rw, rh, 0, 0)
            .map_err(|_| "winrt_ocr_failed")?;
        Ok(lines
            .into_iter()
            .map(|l| l.text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" "))
    }

}
