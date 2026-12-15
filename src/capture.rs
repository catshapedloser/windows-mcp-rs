//! GPU screen capture via DXGI Desktop Duplication (persistent, reused across calls) with a GDI
//! fallback; box-filter downscale to <=1280px, annotation overlay, JPEG (q75) encoding.

use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;

pub struct Frame {
    pub left: i32,
    pub top: i32,
    pub w: u32,
    pub h: u32,
    /// BGRA, top-down
    pub data: Vec<u8>,
}

/// Owned BGRA capture region returned by `capture_region_bgra` for `VisionRing` / `stream_diff` (`[W15-01]`).
pub struct BgraCapture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub redacted_windows: u16,
}

struct DxgiCaptureReq {
    rect: RECT,
    reply: std::sync::mpsc::SyncSender<Option<BgraCapture>>,
}

struct ComGuard(bool);
impl ComGuard {
    fn init() -> Self {
        let ok = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
            .is_ok()
        };
        Self(ok)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// `[W19-01]` / `[W21-01]` Dedicated thread-affine `capture-dxgi` worker with COM initialization
/// and `catch_unwind` recovery so a driver fault resets `Capturer` instead of killing the worker.
fn dxgi_capture_worker_tx() -> &'static std::sync::mpsc::SyncSender<DxgiCaptureReq> {
    static WORKER_TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<DxgiCaptureReq>> =
        std::sync::OnceLock::new();
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<DxgiCaptureReq>(1);
        let _ = std::thread::Builder::new()
            .name("capture-dxgi".into())
            .spawn(move || {
                let _com = ComGuard::init();
                let mut cap: Option<Capturer> = None;
                while let Ok(req) = rx.recv() {
                    let out = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if cap.is_none() {
                            cap = Some(Capturer::new());
                        }
                        let c = cap.as_mut().expect("capturer initialized");
                        let mut frame = c.capture(req.rect);
                        if frame.w == 0 || frame.h == 0 || frame.data.is_empty() {
                            *c = Capturer::new();
                            frame = c.capture(req.rect);
                        }
                        if frame.w == 0 || frame.h == 0 || frame.data.is_empty() {
                            None
                        } else {
                            Some(BgraCapture {
                                width: frame.w,
                                height: frame.h,
                                bgra: frame.data,
                                redacted_windows: 0,
                            })
                        }
                    })) {
                        Ok(v) => v,
                        Err(_) => {
                            cap = None;
                            None
                        }
                    };
                    let _ = req.reply.send(out);
                }
            });
        tx
    })
}

/// Captures a virtual-screen region as top-down BGRA via a dedicated thread-affine DXGI/GDI worker (`[W19-01]` / `[W21-01]`).
/// Uses non-blocking `try_send` so a stalled worker never deadlocks callers.
pub fn capture_region_bgra(x: i32, y: i32, w: i32, h: i32) -> Option<BgraCapture> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let rect = RECT {
        left: x,
        top: y,
        right: x.saturating_add(w),
        bottom: y.saturating_add(h),
    };
    let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
    dxgi_capture_worker_tx()
        .try_send(DxgiCaptureReq { rect, reply: reply_tx })
        .ok()?;
    let mut shot = reply_rx
        .recv_timeout(std::time::Duration::from_millis(2500))
        .ok()
        .flatten()?;
    let scale = (shot.width as f64 / w.max(1) as f64).clamp(1.0, 4.0);
    let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
    shot.redacted_windows = crate::privacy::redact_bgra_rects(
        &mut shot.bgra,
        shot.width,
        shot.height,
        x,
        y,
        scale,
        &sens_rects,
    ) as u16;
    Some(shot)
}

struct Out {
    dup: Option<IDXGIOutputDuplication>,
    output: IDXGIOutput1,
    rect: RECT,
    rotated: bool,
    staging: Option<ID3D11Texture2D>,
    last: Vec<u8>,
    has_frame: bool,
}

struct Dxgi {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    outs: Vec<Out>,
}

pub struct Capturer {
    dxgi: Option<Dxgi>,
    pub backend: &'static str,
}

impl Capturer {
    pub fn new() -> Capturer {
        let dxgi = unsafe { Dxgi::new().ok() };
        let backend = if dxgi.is_some() { "dxgi" } else { "gdi" };
        Capturer { dxgi, backend }
    }

    /// Captures the rectangle `r` (virtual-screen coordinates).
    pub fn capture(&mut self, r: RECT) -> Frame {
        if let Some(d) = &mut self.dxgi {
            match unsafe { d.capture(r) } {
                Ok(f) => {
                    self.backend = "dxgi";
                    return f;
                }
                Err(_) => {
                    // Rebuild once (mode change, secure desktop, GPU reset), else fall back to GDI.
                    self.dxgi = unsafe { Dxgi::new().ok() };
                    if let Some(d) = &mut self.dxgi {
                        if let Ok(f) = unsafe { d.capture(r) } {
                            self.backend = "dxgi";
                            return f;
                        }
                    }
                }
            }
        }
        self.backend = "gdi";
        gdi_capture(r)
    }
}

impl Dxgi {
    unsafe fn new() -> windows::core::Result<Dxgi> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let adapter = factory.EnumAdapters1(0)?;
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();
        let mut outs = Vec::new();
        // Outputs on adapter 0 (integrated / primary GPU). Others are handled by GDI fallback.
        let mut i = 0;
        while let Ok(o) = adapter.EnumOutputs(i) {
            i += 1;
            let desc = o.GetDesc()?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let o1: IDXGIOutput1 = o.cast()?;
            let dup = o1.DuplicateOutput(&dev)?;
            outs.push(Out {
                dup: Some(dup),
                output: o1,
                rect: desc.DesktopCoordinates,
                rotated: desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED,
                staging: None,
                last: Vec::new(),
                has_frame: false,
            });
        }
        if outs.is_empty() || outs.iter().any(|o| o.rotated) {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
        Ok(Dxgi { dev, ctx, outs })
    }

    unsafe fn refresh(&mut self, idx: usize) -> windows::core::Result<()> {
        let o = &mut self.outs[idx];
        let w = (o.rect.right - o.rect.left) as u32;
        let h = (o.rect.bottom - o.rect.top) as u32;
        let dup = match &o.dup {
            Some(d) => d.clone(),
            None => {
                let d = o.output.DuplicateOutput(&self.dev)?;
                o.dup = Some(d.clone());
                d
            }
        };
        let mut waited = 0;
        loop {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            let timeout = if o.has_frame { 0 } else { 100 };
            match dup.AcquireNextFrame(timeout, &mut info, &mut res) {
                Ok(()) => {
                    let res = res.unwrap();
                    let tex: ID3D11Texture2D = res.cast()?;
                    if o.staging.is_none() {
                        let mut d = D3D11_TEXTURE2D_DESC::default();
                        tex.GetDesc(&mut d);
                        d.Usage = D3D11_USAGE_STAGING;
                        d.BindFlags = 0;
                        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                        d.MiscFlags = 0;
                        d.MipLevels = 1;
                        d.ArraySize = 1;
                        let mut st = None;
                        self.dev.CreateTexture2D(&d, None, Some(&mut st))?;
                        o.staging = st;
                    }
                    let st = o.staging.as_ref().unwrap();
                    let mut used_dirty_rects = false;
                    if o.has_frame && info.TotalMetadataBufferSize > 0 {
                        // First check GetFrameMoveRects: if any move rects exist (e.g. scrolling or dragging),
                        // fall back to full CopyResource so o.staging never retains stale/corrupted pixels.
                        let mut move_buf = [DXGI_OUTDUPL_MOVE_RECT::default(); 16];
                        let mut move_req_bytes = 0u32;
                        let move_buf_bytes = (move_buf.len() * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
                        let move_res = dup.GetFrameMoveRects(move_buf_bytes, move_buf.as_mut_ptr(), &mut move_req_bytes);
                        let move_rects_count = if move_res.is_ok() {
                            (move_req_bytes as usize) / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()
                        } else {
                            // Buffer too small or error -> assume move rects present and fall back to CopyResource.
                            1
                        };

                        let max_rects = (info.TotalMetadataBufferSize as usize / std::mem::size_of::<RECT>()).clamp(1, 256);
                        let mut rects = vec![RECT::default(); max_rects];
                        let mut req_bytes = 0u32;
                        let buf_bytes = (rects.len() * std::mem::size_of::<RECT>()) as u32;
                        let dirty_ok = move_rects_count == 0
                            && dup.GetFrameDirtyRects(buf_bytes, rects.as_mut_ptr(), &mut req_bytes).is_ok();
                        if dirty_ok {
                            let dirty_overflow = (req_bytes as usize) > (buf_bytes as usize);
                            let count = (req_bytes as usize) / std::mem::size_of::<RECT>();
                            let mut dirty_area = 0u64;
                            for r in &rects[..count.min(rects.len())] {
                                let rw = (r.right - r.left).max(0) as u64;
                                let rh = (r.bottom - r.top).max(0) as u64;
                                dirty_area = dirty_area.saturating_add(rw.saturating_mul(rh));
                            }
                            let total_area = (w as u64).saturating_mul(h as u64).max(1);
                            if should_use_dirty_rect_copy(move_rects_count, count, dirty_overflow, dirty_area, total_area) {
                                for r in &rects[..count.min(rects.len())] {
                                    let x0 = (r.left.max(0) as u32).min(w);
                                    let y0 = (r.top.max(0) as u32).min(h);
                                    let x1 = (r.right.max(0) as u32).min(w);
                                    let y1 = (r.bottom.max(0) as u32).min(h);
                                    if x1 > x0 && y1 > y0 {
                                        let src_box = D3D11_BOX {
                                            left: x0,
                                            top: y0,
                                            front: 0,
                                            right: x1,
                                            bottom: y1,
                                            back: 1,
                                        };
                                        self.ctx.CopySubresourceRegion(st, 0, x0, y0, 0, &tex, 0, Some(&src_box));
                                    }
                                }
                                used_dirty_rects = true;
                            }
                        }
                    }
                    if !used_dirty_rects {
                        self.ctx.CopyResource(st, &tex);
                    }
                    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                    let mapped = self.ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m));
                    if mapped.is_ok() {
                        o.last.resize((w * h * 4) as usize, 0);
                        let src = m.pData as *const u8;
                        let row = (w * 4) as usize;
                        for y in 0..h as usize {
                            std::ptr::copy_nonoverlapping(src.add(y * m.RowPitch as usize), o.last.as_mut_ptr().add(y * row), row);
                        }
                        self.ctx.Unmap(st, 0);
                        o.has_frame = true;
                        // Feed Windows DXGI BGRA frame into shared VisionRing + SIMD diff (native/diff_simd.cpp).
                        let mut pooled = crate::vision_ring::global_ring().acquire_buffer(o.last.len());
                        pooled.copy_from_slice(&o.last);
                        let logical_w = (o.rect.right - o.rect.left).max(1) as f64;
                        let dpi_scale = (w as f64 / logical_w).clamp(1.0, 4.0);
                        let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
                        let redacted = crate::privacy::redact_bgra_rects(
                            &mut pooled,
                            w,
                            h,
                            o.rect.left,
                            o.rect.top,
                            dpi_scale,
                            &sens_rects,
                        ) as u16;
                        let _ = crate::vision_ring::global_ring().push_frame_arc_scaled_redacted(
                            o.rect.left,
                            o.rect.top,
                            w,
                            h,
                            dpi_scale,
                            redacted,
                            pooled,
                        );
                    }
                    let _ = dup.ReleaseFrame();
                    mapped?;
                    return Ok(());
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if o.has_frame {
                        return Ok(()); // nothing changed since the last frame we hold
                    }
                    waited += timeout;
                    if waited >= 600 {
                        return Err(e);
                    }
                }
                Err(e) => {
                    o.dup = None;
                    o.has_frame = false;
                    return Err(e);
                }
            }
        }
    }

    unsafe fn capture(&mut self, r: RECT) -> windows::core::Result<Frame> {
        let w = (r.right - r.left).max(1) as u32;
        let h = (r.bottom - r.top).max(1) as u32;
        let mut data = vec![0u8; (w * h * 4) as usize];
        let mut covered = 0u64;
        for i in 0..self.outs.len() {
            let or = self.outs[i].rect;
            let ix0 = r.left.max(or.left);
            let iy0 = r.top.max(or.top);
            let ix1 = r.right.min(or.right);
            let iy1 = r.bottom.min(or.bottom);
            if ix1 <= ix0 || iy1 <= iy0 {
                continue;
            }
            self.refresh(i)?;
            let o = &self.outs[i];
            let ow = (or.right - or.left) as usize;
            let row = ((ix1 - ix0) * 4) as usize;
            for y in iy0..iy1 {
                let s = ((y - or.top) as usize * ow + (ix0 - or.left) as usize) * 4;
                let d = ((y - r.top) as usize * w as usize + (ix0 - r.left) as usize) * 4;
                data[d..d + row].copy_from_slice(&o.last[s..s + row]);
            }
            covered += ((ix1 - ix0) as u64) * ((iy1 - iy0) as u64);
        }
        if covered < (w as u64 * h as u64) {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
        Ok(Frame { left: r.left, top: r.top, w, h, data })
    }
}

fn gdi_capture(r: RECT) -> Frame {
    let w = (r.right - r.left).max(1);
    let h = (r.bottom - r.top).max(1);
    let mut data = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, bmp.into());
            let _ = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
            std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), data.len());
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    Frame { left: r.left, top: r.top, w: w as u32, h: h as u32, data }
}

/// Box-filter downscale (BGRA) to fit `max_w`; returns (data, w, h).
pub fn downscale(f: &Frame, max_w: u32) -> (Vec<u8>, u32, u32) {
    if f.w <= max_w {
        return (f.data.clone(), f.w, f.h);
    }
    let dw = max_w;
    let dh = ((f.h as u64 * dw as u64 + f.w as u64 / 2) / f.w as u64).max(1) as u32;
    let (sw, sh) = (f.w as usize, f.h as usize);
    // Fast path for exact 2x2 downscale (e.g. 2880x1800 -> 1440x900)
    if sw == (dw as usize) * 2 && sh == (dh as usize) * 2 {
        let mut out = vec![0u8; (dw as usize) * (dh as usize) * 4];
        let src = &f.data;
        let row_bytes = sw * 4;
        for y in 0..dh as usize {
            let r0 = (y * 2) * row_bytes;
            let r1 = r0 + row_bytes;
            let dst_row = y * (dw as usize) * 4;
            for x in 0..dw as usize {
                let s0 = r0 + x * 8;
                let s1 = r1 + x * 8;
                let d = dst_row + x * 4;
                out[d]     = ((src[s0]     as u16 + src[s0 + 4] as u16 + src[s1]     as u16 + src[s1 + 4] as u16 + 2) >> 2) as u8;
                out[d + 1] = ((src[s0 + 1] as u16 + src[s0 + 5] as u16 + src[s1 + 1] as u16 + src[s1 + 5] as u16 + 2) >> 2) as u8;
                out[d + 2] = ((src[s0 + 2] as u16 + src[s0 + 6] as u16 + src[s1 + 2] as u16 + src[s1 + 6] as u16 + 2) >> 2) as u8;
                out[d + 3] = 255;
            }
        }
        return (out, dw, dh);
    }
    let xmap: Vec<(usize, usize)> = (0..dw as usize)
        .map(|x| {
            let a = x * sw / dw as usize;
            let b = ((x + 1) * sw / dw as usize).max(a + 1).min(sw);
            (a, b)
        })
        .collect();
    // horizontal pass -> u16 sums averaged
    let mut tmp = vec![0u8; dw as usize * sh * 4];
    for y in 0..sh {
        let srow = &f.data[y * sw * 4..(y + 1) * sw * 4];
        let drow = &mut tmp[y * dw as usize * 4..(y + 1) * dw as usize * 4];
        for (x, &(a, b)) in xmap.iter().enumerate() {
            let n = (b - a) as u32;
            let (mut s0, mut s1, mut s2) = (0u32, 0u32, 0u32);
            for px in a..b {
                s0 += srow[px * 4] as u32;
                s1 += srow[px * 4 + 1] as u32;
                s2 += srow[px * 4 + 2] as u32;
            }
            drow[x * 4] = (s0 / n) as u8;
            drow[x * 4 + 1] = (s1 / n) as u8;
            drow[x * 4 + 2] = (s2 / n) as u8;
            drow[x * 4 + 3] = 255;
        }
    }
    let mut out = vec![0u8; dw as usize * dh as usize * 4];
    let row = dw as usize * 4;
    let mut acc = vec![0u32; row];
    for y in 0..dh as usize {
        let a = y * sh / dh as usize;
        let b = ((y + 1) * sh / dh as usize).max(a + 1).min(sh);
        acc.iter_mut().for_each(|v| *v = 0);
        for sy in a..b {
            let r = &tmp[sy * row..(sy + 1) * row];
            for i in 0..row {
                acc[i] += r[i] as u32;
            }
        }
        let n = (b - a) as u32;
        let o = &mut out[y * row..(y + 1) * row];
        for i in 0..row {
            o[i] = (acc[i] / n) as u8;
        }
    }
    (out, dw, dh)
}

pub fn encode_jpeg(data: &[u8], w: u32, h: u32, q: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h / 6) as usize);
    let enc = jpeg_encoder::Encoder::new(&mut out, q);
    let _ = enc.encode(data, w as u16, h as u16, jpeg_encoder::ColorType::Bgra);
    out
}

// ---------- drawing helpers (BGRA) ----------

pub struct Canvas<'a> {
    pub d: &'a mut [u8],
    pub w: i32,
    pub h: i32,
}

const PALETTE: [(u8, u8, u8); 8] = [
    (230, 25, 75), (60, 180, 75), (0, 130, 200), (245, 130, 48),
    (145, 30, 180), (240, 50, 230), (0, 128, 128), (170, 110, 40),
];

pub fn color(i: usize) -> (u8, u8, u8) {
    PALETTE[i % PALETTE.len()]
}

impl Canvas<'_> {
    pub fn px(&mut self, x: i32, y: i32, c: (u8, u8, u8)) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            let i = ((y * self.w + x) * 4) as usize;
            self.d[i] = c.2;
            self.d[i + 1] = c.1;
            self.d[i + 2] = c.0;
        }
    }
    pub fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: (u8, u8, u8), t: i32) {
        for k in 0..t {
            for x in x0..=x1 {
                self.px(x, y0 + k, c);
                self.px(x, y1 - k, c);
            }
            for y in y0..=y1 {
                self.px(x0 + k, y, c);
                self.px(x1 - k, y, c);
            }
        }
    }
    pub fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: (u8, u8, u8)) {
        for y in y0..y1 {
            for x in x0..x1 {
                self.px(x, y, c);
            }
        }
    }
    pub fn hline(&mut self, y: i32, c: (u8, u8, u8)) {
        for x in 0..self.w {
            self.px(x, y, c);
        }
    }
    pub fn vline(&mut self, x: i32, c: (u8, u8, u8)) {
        for y in 0..self.h {
            self.px(x, y, c);
        }
    }
    /// Draws a number with a 3x5 bitmap font, scale 2, on a filled label box.
    pub fn label(&mut self, x: i32, y: i32, n: usize, c: (u8, u8, u8)) {
        const F: [u16; 10] = [0x7B6F, 0x2C97, 0x73E7, 0x73CF, 0x5BC9, 0x79CF, 0x79EF, 0x7249, 0x7BEF, 0x7BCF];
        let s = n.to_string();
        let sc = 2;
        let bw = s.len() as i32 * 4 * sc + sc;
        let bh = 5 * sc + 2 * sc;
        let (x, y) = (x.clamp(0, (self.w - bw).max(0)), (y - bh).clamp(0, (self.h - bh).max(0)));
        self.fill(x, y, x + bw, y + bh, c);
        for (i, ch) in s.bytes().enumerate() {
            let g = F[(ch - b'0') as usize];
            for row in 0..5 {
                for col in 0..3 {
                    if g >> (14 - (row * 3 + col)) & 1 == 1 {
                        let ox = x + sc + i as i32 * 4 * sc + col * sc;
                        let oy = y + sc + row * sc;
                        self.fill(ox, oy, ox + sc, oy + sc, (255, 255, 255));
                    }
                }
            }
        }
    }
    pub fn cursor(&mut self, x: i32, y: i32) {
        for r in 9..12 {
            for a in 0..360 {
                let t = (a as f32).to_radians();
                self.px(x + (r as f32 * t.cos()) as i32, y + (r as f32 * t.sin()) as i32, (255, 0, 0));
            }
        }
    }
}


/// Pure decision helper for DXGI dirty-rect copy vs full `CopyResource` fallback.
/// Returns `false` (forcing full `CopyResource`) whenever move rects are present,
/// dirty rects overflow the metadata buffer, or dirty area exceeds 60% of the frame.
pub fn should_use_dirty_rect_copy(
    move_rects_count: usize,
    dirty_rects_count: usize,
    dirty_overflow: bool,
    dirty_area: u64,
    total_area: u64,
) -> bool {
    if move_rects_count > 0 || dirty_overflow || dirty_rects_count == 0 {
        return false;
    }
    dirty_area.saturating_mul(100) <= total_area.max(1).saturating_mul(60)
}
