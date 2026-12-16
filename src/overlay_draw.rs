//! Platform-independent premultiplied-BGRA renderer (v3) for the "Gemini is working" activity overlay.
//! Pure math on BGRA buffers so Windows (UpdateLayeredWindow) and macOS (CoreGraphics/Metal) share
//! the exact same halftone dot-matrix glow, click-trail markers, precise-hotspot cat-paw cursor,
//! click particle bursts, compact typewriter caption pill, and sleek interactive top status bar.

use crate::control::RunState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Halftone,
    Pastel,
    Neon,
    Sakura,
}

impl Theme {
    pub fn parse(s: &str) -> Theme {
        match s.trim().to_ascii_lowercase().as_str() {
            "pastel" => Theme::Pastel,
            "neon" => Theme::Neon,
            "sakura" | "pink" => Theme::Sakura,
            _ => Theme::Halftone,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Theme::Halftone => "halftone",
            Theme::Pastel => "pastel",
            Theme::Neon => "neon",
            Theme::Sakura => "sakura",
        }
    }

    fn dot_palette(self) -> [(u8, u8, u8); 4] {
        match self {
            Theme::Halftone => [
                (255, 82, 118),
                (76, 245, 168),
                (82, 168, 255),
                (198, 112, 255),
            ],
            Theme::Pastel => [
                (255, 146, 178),
                (142, 242, 200),
                (140, 198, 255),
                (212, 162, 255),
            ],
            Theme::Neon => [
                (255, 48, 112),
                (40, 255, 175),
                (52, 152, 255),
                (186, 72, 255),
            ],
            Theme::Sakura => [
                (255, 148, 192),
                (255, 198, 172),
                (224, 168, 255),
                (255, 118, 168),
            ],
        }
    }

    fn accent(self) -> (u8, u8, u8) {
        match self {
            Theme::Halftone => (198, 132, 255),
            Theme::Pastel => (255, 156, 196),
            Theme::Neon => (72, 235, 255),
            Theme::Sakura => (255, 152, 194),
        }
    }

    fn paw_fur(self) -> (u8, u8, u8) {
        match self {
            Theme::Sakura => (255, 244, 249),
            Theme::Neon => (244, 248, 255),
            _ => (253, 248, 252),
        }
    }

    fn paw_shade(self) -> (u8, u8, u8) {
        match self {
            Theme::Sakura => (238, 212, 226),
            Theme::Neon => (208, 222, 245),
            _ => (232, 220, 236),
        }
    }

    fn toe_bean(self) -> (u8, u8, u8) {
        match self {
            Theme::Neon => (255, 112, 178),
            Theme::Sakura => (255, 132, 176),
            _ => (255, 146, 188),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PawMood {
    Active,
    Click,
    Type,
    Success,
    Error,
    Sleepy,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HitRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl HitRect {
    pub fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StatusBarHitRects {
    pub speed_btn: HitRect,
    pub pause_btn: HitRect,
    pub stop_btn: HitRect,
    pub allow_btn: HitRect,
    pub cancel_btn: HitRect,
    pub safety_gate_id: u64,
}

/// Cross-platform click-through HUD response card specification (`[W15-03]`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HudCardSpec {
    pub title: String,
    pub body: String,
    pub anchor: Option<(i32, i32)>,
    pub accent: Option<String>,
    pub ttl_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
}

/// Parses `#RRGGBB` or named colors into an `(r, g, b)` tuple (`[W17-02]`/`[W17-03]`).
pub fn parse_color_rgb(spec: &str) -> Option<(u8, u8, u8)> {
    let s = spec.trim().to_ascii_lowercase();
    match s.as_str() {
        "mint" | "green" | "success" => return Some((80, 230, 175)),
        "amber" | "warn" | "warning" | "yellow" => return Some((248, 190, 68)),
        "pink" | "red" | "error" => return Some((240, 88, 128)),
        "blue" | "cyan" | "info" => return Some((96, 178, 255)),
        "purple" | "violet" => return Some((178, 128, 255)),
        "white" => return Some((248, 248, 252)),
        "black" | "dark" => return Some((18, 16, 30)),
        _ => {}
    }
    let hex = s.strip_prefix('#').unwrap_or(&s);
    if hex.len() == 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub enum OverlayAnnotation {
    Rect { x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8), label: String },
    Circle { cx: i32, cy: i32, r: i32, color: (u8, u8, u8), label: String },
    Arrow { x1: i32, y1: i32, x2: i32, y2: i32, color: (u8, u8, u8), label: String },
    Callout { x: i32, y: i32, label: String, color: (u8, u8, u8) },
    Text { x: i32, y: i32, text: String, color: (u8, u8, u8) },
}

/// `[W21-01]` Translates annotation coordinates by `(dx, dy)` (e.g. `-mon_left, -mon_top` on secondary monitors).
pub fn translate_annotations(annotations: &[OverlayAnnotation], dx: i32, dy: i32) -> Vec<OverlayAnnotation> {
    if dx == 0 && dy == 0 {
        return annotations.to_vec();
    }
    annotations
        .iter()
        .map(|ann| match ann {
            OverlayAnnotation::Rect { x, y, w, h, color, label } => OverlayAnnotation::Rect {
                x: x.saturating_add(dx),
                y: y.saturating_add(dy),
                w: *w,
                h: *h,
                color: *color,
                label: label.clone(),
            },
            OverlayAnnotation::Circle { cx, cy, r, color, label } => OverlayAnnotation::Circle {
                cx: cx.saturating_add(dx),
                cy: cy.saturating_add(dy),
                r: *r,
                color: *color,
                label: label.clone(),
            },
            OverlayAnnotation::Arrow { x1, y1, x2, y2, color, label } => OverlayAnnotation::Arrow {
                x1: x1.saturating_add(dx),
                y1: y1.saturating_add(dy),
                x2: x2.saturating_add(dx),
                y2: y2.saturating_add(dy),
                color: *color,
                label: label.clone(),
            },
            OverlayAnnotation::Callout { x, y, label, color } => OverlayAnnotation::Callout {
                x: x.saturating_add(dx),
                y: y.saturating_add(dy),
                label: label.clone(),
                color: *color,
            },
            OverlayAnnotation::Text { x, y, text, color } => OverlayAnnotation::Text {
                x: x.saturating_add(dx),
                y: y.saturating_add(dy),
                text: text.clone(),
                color: *color,
            },
        })
        .collect()
}

/// Premultiplied BGRA pixel blending onto `buf` (stride = w * 4).
#[inline]
pub fn blend_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, r: u8, g: u8, b: u8, a: f32) {
    if x < 0 || y < 0 || x >= w || y >= h || a <= 0.002 {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    let idx = ((y * w + x) * 4) as usize;
    let inv = 1.0 - a;
    let sr = r as f32 * a;
    let sg = g as f32 * a;
    let sb = b as f32 * a;
    let sa = 255.0 * a;
    let db = buf[idx] as f32;
    let dg = buf[idx + 1] as f32;
    let dr = buf[idx + 2] as f32;
    let da = buf[idx + 3] as f32;
    buf[idx] = (sb + db * inv).min(255.0) as u8;
    buf[idx + 1] = (sg + dg * inv).min(255.0) as u8;
    buf[idx + 2] = (sr + dr * inv).min(255.0) as u8;
    buf[idx + 3] = (sa + da * inv).min(255.0) as u8;
}

fn fill_ellipse(buf: &mut [u8], w: i32, h: i32, cx: f32, cy: f32, rx: f32, ry: f32, r: u8, g: u8, b: u8, a: f32) {
    if rx <= 0.4 || ry <= 0.4 || a <= 0.002 {
        return;
    }
    let x0 = ((cx - rx - 1.5).floor() as i32).max(0);
    let x1 = ((cx + rx + 1.5).ceil() as i32).min(w - 1);
    let y0 = ((cy - ry - 1.5).floor() as i32).max(0);
    let y1 = ((cy + ry + 1.5).ceil() as i32).min(h - 1);
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    for y in y0..=y1 {
        let dy = (y as f32 - cy) * inv_ry;
        let dy2 = dy * dy;
        for x in x0..=x1 {
            let dx = (x as f32 - cx) * inv_rx;
            let d = (dx * dx + dy2).sqrt();
            if d <= 1.08 {
                let aa = ((1.06 - d) * 10.0).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, r, g, b, a * aa);
            }
        }
    }
}

fn fill_rounded_rect(buf: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, rw: i32, rh: i32, rad: f32, r: u8, g: u8, b: u8, a: f32) {
    if rw <= 0 || rh <= 0 || a <= 0.002 {
        return;
    }
    let rad = rad.min(rw as f32 * 0.5).min(rh as f32 * 0.5);
    let sx0 = x0.max(0);
    let sy0 = y0.max(0);
    let sx1 = (x0 + rw).min(w);
    let sy1 = (y0 + rh).min(h);
    for y in sy0..sy1 {
        let ly = (y - y0) as f32 + 0.5;
        let dy = if ly < rad { rad - ly } else if ly > rh as f32 - rad { ly - (rh as f32 - rad) } else { 0.0 };
        for x in sx0..sx1 {
            let lx = (x - x0) as f32 + 0.5;
            let dx = if lx < rad { rad - lx } else if lx > rw as f32 - rad { lx - (rw as f32 - rad) } else { 0.0 };
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= rad + 0.75 {
                let aa = ((rad + 0.5 - dist) * 1.4).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, r, g, b, a * aa);
            }
        }
    }
}

fn stroke_rounded_rect(
    buf: &mut [u8],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    rw: i32,
    rh: i32,
    rad: f32,
    thick: f32,
    r: u8,
    g: u8,
    b: u8,
    a: f32,
) {
    if rw <= 2 || rh <= 2 || a <= 0.002 {
        return;
    }
    let rad = rad.min(rw as f32 * 0.5).min(rh as f32 * 0.5);
    let pad = (thick + 2.0) as i32;
    let sx0 = (x0 - pad).max(0);
    let sy0 = (y0 - pad).max(0);
    let sx1 = (x0 + rw + pad).min(w);
    let sy1 = (y0 + rh + pad).min(h);
    let cx = x0 as f32 + rw as f32 * 0.5;
    let cy = y0 as f32 + rh as f32 * 0.5;
    let hx = rw as f32 * 0.5 - rad;
    let hy = rh as f32 * 0.5 - rad;
    for y in sy0..sy1 {
        let qy = (y as f32 + 0.5 - cy).abs() - hy;
        for x in sx0..sx1 {
            let qx = (x as f32 + 0.5 - cx).abs() - hx;
            let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
            let d = sdf.abs();
            if d < thick * 0.5 + 1.0 {
                let aa = ((thick * 0.5 + 0.6 - d) * 1.4).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, r, g, b, a * aa);
            }
        }
    }
}

/// Renders the refined, thinner RGB sub-pixel halftone dot-matrix border glow on the target window,
/// plus scanning light sweep, predictive element highlight box, and fading click-marker trail.
#[allow(clippy::too_many_arguments)]
pub fn draw_target_frame(
    buf: &mut [u8],
    w: i32,
    h: i32,
    t: f32,
    alpha: f32,
    theme: Theme,
    dpi_scale: f32,
    ui_scale: f32,
    scan_progress: Option<f32>,
    highlight_rect: Option<(i32, i32, i32, i32)>,
    typing_shimmer: bool,
    click_trail: &[(f32, f32, f32)], // (local_x, local_y, age_0_to_1)
) {
    buf.fill(0);
    if w <= 4 || h <= 4 || alpha <= 0.01 {
        return;
    }
    let pal = theme.dot_palette();
    let s = (dpi_scale * ui_scale).clamp(0.5, 3.2);
    let border = (22.0 * s).round().max(11.0) as i32;
    let pitch = (4.5 * s).round().max(3.0) as i32;
    let dot_r = (pitch as f32) * 0.38;
    let dot_r2 = dot_r * dot_r;
    let inner_left = border;
    let inner_right = (w - border).max(inner_left);
    let inner_top = border;
    let inner_bottom = (h - border).max(inner_top);
    let breathe = 0.86 + 0.14 * (t * 2.1).sin();

    for y in 0..h {
        let dy = y.min(h - 1 - y);
        let in_y_mid = y >= inner_top && y < inner_bottom;
        let gy = (y % pitch) as f32 - (pitch as f32 * 0.5);
        let row_cell = y / pitch;
        let x_ranges: [(i32, i32); 2] = if in_y_mid {
            [(0, inner_left.min(w)), (inner_right.max(0), w)]
        } else {
            [(0, w), (0, 0)]
        };
        for &(x0, x1) in &x_ranges {
            for x in x0..x1 {
                let dx = x.min(w - 1 - x);
                let edge_dist = dx.min(dy) as f32;
                let edge_t = (1.0 - edge_dist / border as f32).clamp(0.0, 1.0);
                let vig = edge_t * edge_t;
                if vig < 0.006 {
                    continue;
                }
                let base_a = vig * 0.36 * alpha;
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = (16.0 * base_a) as u8;
                buf[idx + 1] = (14.0 * base_a) as u8;
                buf[idx + 2] = (22.0 * base_a) as u8;
                buf[idx + 3] = (255.0 * base_a) as u8;

                let stag = if (row_cell & 1) == 1 { pitch / 2 } else { 0 };
                let sx = x + stag;
                let gx = (sx % pitch) as f32 - (pitch as f32 * 0.5);
                let d2 = gx * gx + gy * gy;
                if d2 <= dot_r2 {
                    let col_cell = sx / pitch;
                    let fx = x as f32 * 0.013;
                    let fy = y as f32 * 0.013;
                    let w1 = (fx + fy - t * 2.5).sin();
                    let w2 = (fx * 1.5 - fy * 1.25 + t * 1.7).cos();
                    let wave = 0.48 + 0.52 * ((w1 + w2) * 0.5);
                    let (cr, cg, cb) = pal[((col_cell.wrapping_add(row_cell * 2)) as usize) & 3];
                    let soft = (1.0 - (d2 / dot_r2).sqrt()).clamp(0.0, 1.0).powf(0.65);
                    let dot_a = (vig * (0.36 + 0.64 * wave) * breathe * soft * alpha).clamp(0.0, 0.94);
                    blend_px(buf, w, h, x, y, cr, cg, cb, dot_a);
                }

                if edge_dist < 1.8 * s {
                    let phase = ((x as f32 + y as f32) * 0.018 - t * 3.2).sin() * 0.5 + 0.5;
                    let (r0, g0, b0) = pal[0];
                    let (r2, g2, b2) = pal[2];
                    let rr = (r0 as f32 * phase + r2 as f32 * (1.0 - phase)) as u8;
                    let rg = (g0 as f32 * phase + g2 as f32 * (1.0 - phase)) as u8;
                    let rb = (b0 as f32 * phase + b2 as f32 * (1.0 - phase)) as u8;
                    blend_px(buf, w, h, x, y, rr, rg, rb, 0.62 * breathe * alpha);
                }
            }
        }
    }

    // Scanning light sweep
    if let Some(p) = scan_progress {
        let sy = (p.clamp(0.0, 1.0) * h as f32) as i32;
        let band = (20.0 * s) as i32;
        let (ar, ag, ab) = theme.accent();
        for y in (sy - band).max(0)..=(sy + band).min(h - 1) {
            let dist = ((y - sy).abs() as f32 / band.max(1) as f32).clamp(0.0, 1.0);
            let beam = (1.0 - dist).powf(2.2) * 0.30 * alpha;
            if beam < 0.01 {
                continue;
            }
            for x in 0..w {
                let x_mod = 0.75 + 0.25 * (x as f32 * 0.02 - t * 5.0).sin();
                blend_px(buf, w, h, x, y, ar, ag, ab, beam * x_mod);
            }
        }
    }

    // Persistent fading click-marker trail (shows where the last few clicks landed)
    for (idx, &(cx, cy, age)) in click_trail.iter().enumerate() {
        let fade = (1.0 - age).clamp(0.0, 1.0);
        if fade <= 0.02 {
            continue;
        }
        let col = pal[idx & 3];
        let r_outer = (5.5 * s) * (0.85 + 0.35 * age);
        draw_ring(buf, w, h, cx, cy, r_outer, 1.4 * s, col, 0.72 * fade * alpha);
        fill_ellipse(buf, w, h, cx, cy, 2.2 * s, 2.2 * s, 255, 255, 255, 0.80 * fade * alpha);
    }

    // Soft predictive highlight box around the target element
    if let Some((hx, hy, hw, hh)) = highlight_rect {
        if hw > 4 && hh > 4 {
            let (ar, ag, ab) = theme.accent();
            let pulse = 0.68 + 0.32 * (t * 4.8).sin();
            stroke_rounded_rect(buf, w, h, hx - 2, hy - 2, hw + 4, hh + 4, 6.0 * s, 2.4 * s, ar, ag, ab, 0.32 * pulse * alpha);
            stroke_rounded_rect(buf, w, h, hx, hy, hw, hh, 5.0 * s, 1.4 * s, 255, 255, 255, 0.78 * pulse * alpha);
            if typing_shimmer {
                let bar_y = (hy + hh - 2).clamp(0, h - 1);
                let phase = (t * 2.5).fract();
                let cx = hx as f32 + phase * hw as f32;
                let span = (hw as f32 * 0.35).max(20.0);
                for x in hx.max(0)..(hx + hw).min(w) {
                    let d = ((x as f32 - cx).abs() / span).clamp(0.0, 1.0);
                    let g = (1.0 - d).powf(2.0) * 0.88 * alpha;
                    if g > 0.02 {
                        blend_px(buf, w, h, x, bar_y, ar, ag, ab, g);
                        blend_px(buf, w, h, x, (bar_y - 1).max(0), 255, 240, 255, g * 0.8);
                    }
                }
            }
        }
    }
}

/// Renders the compact, precise-hotspot cat-paw cursor:
/// - Exact click hotspot crosshair + glowing dot sits at `(hot_x, hot_y)` (never covered by the paw!)
/// - Cat paw is drawn offset down-right so its upper-left pointing toe tip touches `(hot_x, hot_y)`
/// - Contracting lock-on ring + dual expanding ripples + 8 colorful click burst particles
/// - Compact, high-contrast action status pill with colored verb badge + dimmer `next:` line
#[allow(clippy::too_many_arguments)]
pub fn draw_paw_and_bubble(
    buf: &mut [u8],
    w: i32,
    h: i32,
    hot_x: f32,
    hot_y: f32,
    t: f32,
    alpha: f32,
    mood: PawMood,
    squish: f32,
    ripple_t: Option<f32>,
    lockon_t: Option<f32>,
    hop_z: f32,
    caption_revealed: &str,
    next_caption: Option<&str>,
    bubble_left: bool,
    theme: Theme,
    dpi_scale: f32,
    ui_scale: f32,
) {
    buf.fill(0);
    if alpha <= 0.01 {
        return;
    }
    let s = (dpi_scale * ui_scale).clamp(0.5, 3.2);
    let pal = theme.dot_palette();
    let (ar, ag, ab) = theme.accent();

    // 1. Contracting target lock-on ring right before/as click lands
    if let Some(lt) = lockon_t {
        if (0.0..=1.0).contains(&lt) {
            let r_lock = (18.0 - 13.5 * lt) * s;
            draw_ring(buf, w, h, hot_x, hot_y, r_lock, 1.5 * s, (255, 255, 255), (0.35 + 0.55 * lt) * alpha);
        }
    }

    // 2. Expanding dual-ring click ripple + 8 colorful spark particles flying outward
    if let Some(rt) = ripple_t {
        if (0.0..=1.0).contains(&rt) {
            let ease = 1.0 - (1.0 - rt).powi(3);
            let r1 = (4.0 + 26.0 * ease) * s;
            let r2 = (2.0 + 16.0 * ease) * s;
            let ra = (1.0 - rt).powf(1.25) * 0.90 * alpha;
            draw_ring(buf, w, h, hot_x, hot_y, r1, 2.0 * s, pal[0], ra);
            draw_ring(buf, w, h, hot_x, hot_y, r2, 1.4 * s, pal[2], ra * 0.85);

            // 8 burst particles radiating outward
            for i in 0..8 {
                let ang = (i as f32) * (std::f32::consts::TAU / 8.0) + 0.25;
                let dist = (4.0 + 24.0 * ease) * s;
                let px = hot_x + ang.cos() * dist;
                let py = hot_y + ang.sin() * dist;
                let pr = (2.2 * (1.0 - rt * 0.7)) * s;
                let col = pal[i & 3];
                fill_ellipse(buf, w, h, px, py, pr, pr, col.0, col.1, col.2, ra);
            }
        }
    }

    // 3. Crisp exact click hotspot crosshair + glowing dot at (hot_x, hot_y)
    let dot_r = 2.6 * s;
    let arm = (6.5 * s).round() as i32;
    let hx_i = hot_x.round() as i32;
    let hy_i = hot_y.round() as i32;
    for d in 3..=arm {
        blend_px(buf, w, h, hx_i + d, hy_i, ar, ag, ab, 0.85 * alpha);
        blend_px(buf, w, h, hx_i - d, hy_i, ar, ag, ab, 0.85 * alpha);
        blend_px(buf, w, h, hx_i, hy_i + d, ar, ag, ab, 0.85 * alpha);
        blend_px(buf, w, h, hx_i, hy_i - d, ar, ag, ab, 0.85 * alpha);
    }
    fill_ellipse(buf, w, h, hot_x, hot_y, dot_r + 1.1 * s, dot_r + 1.1 * s, 16, 14, 24, 0.85 * alpha);
    fill_ellipse(buf, w, h, hot_x, hot_y, dot_r, dot_r, 255, 255, 255, 0.98 * alpha);

    let s_ui = s;
    let s = s_ui * PAW_K;
    // 4. Compact expressive cat-paw offset down-and-right so its pointing toe tip touches (hot_x, hot_y)
    let (wiggle_x, wiggle_y, tilt) = match mood {
        PawMood::Type => ((t * 22.0).sin() * 2.2 * s, (t * 22.0).cos().abs() * -1.4 * s, (t * 18.0).sin() * 0.08),
        PawMood::Success => ((t * 16.0).sin() * 2.8 * s, -((t * 16.0).sin().abs()) * 3.2 * s, (t * 16.0).sin() * 0.14),
        PawMood::Error => ((t * 12.0).sin() * 1.2 * s, 0.0, -0.22),
        PawMood::Sleepy => (0.0, (t * 1.8).sin() * 1.3 * s, 0.18),
        _ => ((t * 2.8).sin() * 1.0 * s, (t * 3.4).cos() * 0.9 * s, 0.0),
    };
    // Offset paw center (+13.5*s, +15.0*s) so upper-left toe points right at (hot_x, hot_y)
    let cx = hot_x + 13.5 * s + wiggle_x;
    let cy = hot_y + 15.0 * s + wiggle_y - hop_z * 11.0 * s;
    let sx = 1.0 + squish * 0.22;
    let sy = 1.0 - squish * 0.20;

    let sh_scale = (1.0 - hop_z * 0.35).max(0.5);
    fill_ellipse(buf, w, h, cx + 1.5 * s, cy + 9.0 * s, 10.5 * s * sh_scale, 5.0 * s * sh_scale, 12, 8, 22, 0.24 * alpha * sh_scale);

    let (fr, fg, fb) = theme.paw_fur();
    let (sr, sg, sb) = theme.paw_shade();
    let (br, bg, bb) = theme.toe_bean();

    let rot = |dx: f32, dy: f32| -> (f32, f32) {
        // Slight -0.35 rad pointer angle so the paw naturally points up-left toward the hotspot
        let ang = -0.35 + tilt;
        let ct = ang.cos();
        let st = ang.sin();
        let rx = dx * sx;
        let ry = dy * sy;
        (cx + rx * ct - ry * st, cy + rx * st + ry * ct)
    };

    let (ox, oy) = rot(0.0, 1.5 * s);
    fill_ellipse(buf, w, h, ox, oy, 11.2 * s * sx, 9.6 * s * sy, sr, sg, sb, 0.72 * alpha);
    let (px, py) = rot(0.0, 0.8 * s);
    fill_ellipse(buf, w, h, px, py, 10.0 * s * sx, 8.6 * s * sy, fr, fg, fb, 0.97 * alpha);

    let toes = [
        (-7.6 * s, -5.6 * s, 3.8 * s, 4.6 * s),
        (-2.8 * s, -9.0 * s, 3.9 * s, 4.9 * s),
        (2.8 * s, -9.0 * s, 3.9 * s, 4.9 * s),
        (7.6 * s, -5.6 * s, 3.8 * s, 4.6 * s),
    ];
    for &(tx, ty, trx, try_) in &toes {
        let (x, y) = rot(tx, ty);
        fill_ellipse(buf, w, h, x, y + 0.8 * s, trx * sx, try_ * sy, sr, sg, sb, 0.58 * alpha);
        fill_ellipse(buf, w, h, x, y, trx * 0.92 * sx, try_ * 0.92 * sy, fr, fg, fb, 0.97 * alpha);
    }

    let (mx, my) = rot(0.0, 2.0 * s);
    fill_ellipse(buf, w, h, mx, my, 5.4 * s * sx, 4.2 * s * sy, br, bg, bb, 0.95 * alpha);
    let (hx, hy) = rot(-1.6 * s, 0.7 * s);
    fill_ellipse(buf, w, h, hx, hy, 1.6 * s * sx, 0.9 * s * sy, 255, 226, 238, 0.72 * alpha);

    for &(tx, ty, _, _) in &toes {
        let (x, y) = rot(tx, ty + 0.4 * s);
        fill_ellipse(buf, w, h, x, y, 2.2 * s * sx, 2.7 * s * sy, br, bg, bb, 0.96 * alpha);
        let (gx, gy) = rot(tx - 0.6 * s, ty - 0.6 * s);
        fill_ellipse(buf, w, h, gx, gy, 0.75 * s, 0.85 * s, 255, 235, 245, 0.75 * alpha);
    }

    match mood {
        PawMood::Success => {
            let sp_a = (0.55 + 0.45 * (t * 10.0).sin()) * alpha;
            draw_sparkle(buf, w, h, (cx - 13.0 * s) as i32, (cy - 12.0 * s) as i32, (4.0 * s) as i32, 255, 238, 148, sp_a);
            draw_sparkle(buf, w, h, (cx + 14.0 * s) as i32, (cy - 10.0 * s) as i32, (3.4 * s) as i32, 160, 255, 220, sp_a);
        }
        PawMood::Error => {
            let dy = (t * 6.0).fract() * 3.0 * s;
            let dx = cx + 12.0 * s;
            let dyy = cy - 9.0 * s + dy;
            fill_ellipse(buf, w, h, dx, dyy + 1.5 * s, 2.3 * s, 3.2 * s, 110, 198, 255, 0.94 * alpha);
            fill_ellipse(buf, w, h, dx - 0.6 * s, dyy + 0.4 * s, 0.8 * s, 1.0 * s, 235, 250, 255, 0.82 * alpha);
        }
        PawMood::Sleepy => {
            let drift = (t * 1.4).sin() * 2.0 * s;
            draw_text(buf, w, h, (cx + 12.0 * s) as i32, (cy - 14.0 * s + drift) as i32, "z", 210, 195, 255, 0.85 * alpha, s);
        }
        _ => {}
    }

    // 5. Compact, high-contrast caption bubble (never overlaps the click hotspot or the paw)
    let s = s_ui;
    if !caption_revealed.is_empty() {
        let ts = caption_text_scale(s);
        let char_w = 6.0 * ts;
        let line1 = truncate_ascii(caption_revealed, 36);
        let line2 = next_caption.map(|n| format!("next: {}", truncate_ascii(n, 30)));
        let max_chars = line1.len().max(line2.as_ref().map(|l| l.len()).unwrap_or(0));
        let pad_x = (10.0 * s) as i32;
        let pad_y = (7.0 * s) as i32;
        let dot_space = (13.0 * s) as i32;
        let bw = ((max_chars as f32 * char_w) as i32 + pad_x * 2 + dot_space).min(w - 12);
        let line_h = (9.0 * ts).round() as i32;
        let gap = (2.0 * ts) as i32;
        let bh = pad_y * 2 + line_h + if line2.is_some() { line_h + gap } else { 0 };

        // Position well clear of the click hotspot (hot_x, hot_y) and the paw (which sits down-right of it)
        let bx = if bubble_left {
            (hot_x as i32 - (18.0 * s) as i32 - bw).max(4)
        } else {
            (hot_x as i32 + (58.0 * s) as i32).min(w - bw - 4).max(4)
        };
        let by = (hot_y as i32 + (2.0 * s) as i32).clamp(4, (h - bh - 4).max(4));

        fill_rounded_rect(buf, w, h, bx, by, bw, bh, 9.0 * s, 16, 14, 26, 0.94 * alpha);
        stroke_rounded_rect(buf, w, h, bx, by, bw, bh, 9.0 * s, 1.3 * s, ar, ag, ab, 0.85 * alpha);

        // Colored action status dot on the left of line 1
        let (dr, dg, db) = match mood {
            PawMood::Click => pal[0],
            PawMood::Type => pal[2],
            PawMood::Success => pal[1],
            PawMood::Error => (255, 92, 118),
            _ => (ar, ag, ab),
        };
        fill_ellipse(buf, w, h, (bx + pad_x + (3.5 * s) as i32) as f32, (by + pad_y + line_h / 2) as f32, 3.6 * s, 3.6 * s, dr, dg, db, 0.96 * alpha);

        draw_text(buf, w, h, bx + pad_x + dot_space, by + pad_y, &line1, 252, 250, 255, alpha, ts);
        if let Some(l2) = &line2 {
            draw_text(buf, w, h, bx + pad_x + dot_space, by + pad_y + line_h + gap, l2, 178, 172, 210, 0.92 * alpha, ts);
        }
    }
}

/// Renders the sleek, scaled-down interactive top-center status bar.
#[allow(clippy::too_many_arguments)]
/// `[W24-02]` Parses a `#RRGGBB` hex string into `(r, g, b)`.
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let h = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    Some((r, g, b))
}

#[allow(clippy::too_many_arguments)]
pub fn draw_status_pill(
    buf: &mut [u8],
    w: i32,
    h: i32,
    t: f32,
    alpha: f32,
    step_text: &str,
    step_count: u64,
    elapsed_secs: u64,
    computer: &str,
    run_state: RunState,
    sparkline: &[f32; 24],
    theme: Theme,
    dpi_scale: f32,
    ui_scale: f32,
) -> StatusBarHitRects {
    draw_status_pill_with_style(
        buf, w, h, t, alpha, step_text, step_count, elapsed_secs, computer,
        run_state, sparkline, theme, dpi_scale, ui_scale, None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn draw_status_pill_with_style(
    buf: &mut [u8],
    w: i32,
    h: i32,
    t: f32,
    alpha: f32,
    step_text: &str,
    step_count: u64,
    elapsed_secs: u64,
    computer: &str,
    run_state: RunState,
    sparkline: &[f32; 24],
    theme: Theme,
    dpi_scale: f32,
    ui_scale: f32,
    caption_style: Option<&crate::control::CaptionStyle>,
) -> StatusBarHitRects {
    buf.fill(0);
    if w <= 8 || h <= 8 || alpha <= 0.01 {
        return StatusBarHitRects::default();
    }
    let s = (dpi_scale * ui_scale).clamp(0.5, 3.2);
    let pal = theme.dot_palette();
    let rad = (h as f32 * 0.44).min(18.0 * s);
    let (bg_r, bg_g, bg_b) = caption_style
        .and_then(|cs| parse_hex_rgb(&cs.bg_hex))
        .unwrap_or((16, 14, 26));

    fill_rounded_rect(buf, w, h, 2, 2, w - 4, h - 4, rad, bg_r, bg_g, bg_b, 0.92 * alpha);

    for x in (rad as i32)..(w - rad as i32) {
        let wave = 0.5 + 0.5 * (x as f32 * 0.035 - t * 3.2).sin();
        let (cr, cg, cb) = pal[((x / 5) as usize) & 3];
        blend_px(buf, w, h, x, 3, cr, cg, cb, (0.35 + 0.55 * wave) * alpha);
    }

    // v0.14.0: silky animated bottom progress shimmer bar while running
    if run_state == RunState::Running {
        let span = (w - 2 * (rad as i32)).max(1) as f32;
        let head = (t * 0.55).fract();
        for x in (rad as i32)..(w - rad as i32) {
            let u = (x - rad as i32) as f32 / span;
            let mut d = (u - head).abs();
            if d > 0.5 { d = 1.0 - d; }
            let glow = (1.0 - (d / 0.22).min(1.0)).powi(2);
            let (cr, cg, cb) = pal[((x / 6) as usize) & 3];
            let a_bar = (0.18 + 0.72 * glow) * alpha;
            blend_px(buf, w, h, x, h - 4, cr, cg, cb, a_bar);
            blend_px(buf, w, h, x, h - 5, cr, cg, cb, a_bar * 0.6);
        }
    }

    let (ar, ag, ab) = match run_state {
        RunState::Paused => (255, 206, 92),
        RunState::Stopped => (255, 102, 128),
        RunState::Running => theme.accent(),
    };
    let breathe = 0.72 + 0.28 * (t * 2.6).sin();
    stroke_rounded_rect(buf, w, h, 2, 2, w - 4, h - 4, rad, 1.3 * s, ar, ag, ab, 0.80 * breathe * alpha);

    let tp = bar_text_scale(s);
    let text_h = (7.0 * tp).round() as i32;

    // Mini cat-paw badge
    let bs = s * 1.45;
    let px = 18.0 * s;
    let py = h as f32 * 0.52;
    let (fr, fg, fb) = theme.paw_fur();
    let (br, bg, bb) = theme.toe_bean();
    fill_ellipse(buf, w, h, px, py + 1.2 * bs, 5.0 * bs, 4.0 * bs, fr, fg, fb, 0.95 * alpha);
    fill_ellipse(buf, w, h, px, py + 1.6 * bs, 2.6 * bs, 2.0 * bs, br, bg, bb, 0.95 * alpha);
    for &(dx, dy) in &[(-3.6, -2.8), (-1.3, -4.2), (1.3, -4.2), (3.6, -2.8)] {
        fill_ellipse(buf, w, h, px + dx * bs, py + dy * bs, 1.5 * bs, 1.8 * bs, br, bg, bb, 0.95 * alpha);
    }

    let text_x = (38.0 * s) as i32;
    let state_label = match run_state {
        RunState::Running => "Gemini bg",
        RunState::Paused => "PAUSED",
        RunState::Stopped => "STOPPED",
    };
    let mins = elapsed_secs / 60;
    let secs = elapsed_secs % 60;
    let header = format!("{state_label} #{step_count} {mins}:{secs:02} [{}]", truncate_ascii(computer, 14));
    let gap = (4.0 * s) as i32;
    let (fg_r, fg_g, fg_b) = caption_style
        .and_then(|cs| parse_hex_rgb(&cs.fg_hex))
        .unwrap_or((250, 247, 255));
    let y1 = (h - (2 * text_h + gap)) / 2;
    draw_text(buf, w, h, text_x, y1, &truncate_ascii(&header, 38), fg_r, fg_g, fg_b, alpha, tp);
    let sub = if step_text.is_empty() { "Standing by..." } else { step_text };
    draw_text(buf, w, h, text_x, y1 + text_h + gap, &truncate_ascii(sub, 38), ar, ag, ab, 0.95 * alpha, tp);

    let btn_h = text_h + (9.0 * s) as i32;
    let btn_y = (h - btn_h) / 2;
    let stop_w = (text_width(4, tp) + 14.0 * s) as i32;
    let pause_w = (text_width(5, tp) + 14.0 * s) as i32;
    let speed_w = (text_width(3, tp) + 12.0 * s) as i32;
    let stop_x = w - stop_w - (9.0 * s) as i32;
    let pause_x = stop_x - pause_w - (6.0 * s) as i32;
    let speed_x = pause_x - speed_w - (6.0 * s) as i32;

    // 24-bar compact sparkline
    let bar_step = (2.5 * s).round().max(2.0) as i32;
    let bar_w = (1.8 * s).round().max(1.0) as i32;
    let spark_w = 24 * bar_step;
    let spark_x = (speed_x - spark_w - (10.0 * s) as i32).max(text_x + text_width(30, tp) as i32);
    let spark_h = (16.0 * s) as i32;
    let spark_base_y = (h + spark_h) / 2;
    for (i, &val) in sparkline.iter().enumerate() {
        let bx = spark_x + i as i32 * bar_step;
        if bx + bar_w >= speed_x - (4.0 * s) as i32 {
            break;
        }
        let bh = ((val * spark_h as f32).round() as i32).max((2.0 * s) as i32);
        let (cr, cg, cb) = pal[i & 3];
        fill_rounded_rect(buf, w, h, bx, spark_base_y - bh, bar_w, bh, 1.0, cr, cg, cb, (0.35 + 0.60 * val) * alpha);
    }

    let tx_off = (7.0 * s) as i32;
    let ty_off = (btn_h - text_h) / 2;
    fill_rounded_rect(buf, w, h, speed_x, btn_y, speed_w, btn_h, 6.0 * s, 46, 52, 78, 0.94 * alpha);
    stroke_rounded_rect(buf, w, h, speed_x, btn_y, speed_w, btn_h, 6.0 * s, 1.0 * s, 150, 210, 255, 0.55 * alpha);
    draw_text(buf, w, h, speed_x + (6.0 * s) as i32, btn_y + ty_off, "Spd", 220, 240, 255, alpha, tp);

    let (p_r, p_g, p_b) = if run_state == RunState::Paused { (74, 212, 148) } else { (60, 54, 84) };
    fill_rounded_rect(buf, w, h, pause_x, btn_y, pause_w, btn_h, 6.0 * s, p_r, p_g, p_b, 0.94 * alpha);
    stroke_rounded_rect(buf, w, h, pause_x, btn_y, pause_w, btn_h, 6.0 * s, 1.0 * s, 220, 210, 245, 0.5 * alpha);
    let p_lbl = if run_state == RunState::Paused { "Go" } else { "Pause" };
    draw_text(buf, w, h, pause_x + tx_off, btn_y + ty_off, p_lbl, 252, 250, 255, alpha, tp);

    fill_rounded_rect(buf, w, h, stop_x, btn_y, stop_w, btn_h, 6.0 * s, 185, 52, 82, 0.92 * alpha);
    stroke_rounded_rect(buf, w, h, stop_x, btn_y, stop_w, btn_h, 6.0 * s, 1.0 * s, 255, 160, 180, 0.6 * alpha);
    draw_text(buf, w, h, stop_x + tx_off, btn_y + ty_off, "Stop", 255, 248, 250, alpha, tp);

    StatusBarHitRects {
        speed_btn: HitRect { x: speed_x, y: btn_y, w: speed_w, h: btn_h },
        pause_btn: HitRect { x: pause_x, y: btn_y, w: pause_w, h: btn_h },
        stop_btn: HitRect { x: stop_x, y: btn_y, w: stop_w, h: btn_h },
        allow_btn: HitRect::default(),
        cancel_btn: HitRect::default(),
        safety_gate_id: 0,
    }
}

fn draw_ring(buf: &mut [u8], w: i32, h: i32, cx: f32, cy: f32, radius: f32, thick: f32, col: (u8, u8, u8), a: f32) {
    let x0 = ((cx - radius - thick - 1.0).floor() as i32).max(0);
    let x1 = ((cx + radius + thick + 1.0).ceil() as i32).min(w - 1);
    let y0 = ((cy - radius - thick - 1.0).floor() as i32).max(0);
    let y1 = ((cy + radius + thick + 1.0).ceil() as i32).min(h - 1);
    for y in y0..=y1 {
        let dy = y as f32 - cy;
        for x in x0..=x1 {
            let dx = x as f32 - cx;
            let d = (dx * dx + dy * dy).sqrt();
            let err = (d - radius).abs();
            if err < thick {
                let aa = (1.0 - err / thick).clamp(0.0, 1.0);
                blend_px(buf, w, h, x, y, col.0, col.1, col.2, a * aa);
            }
        }
    }
}

fn draw_sparkle(buf: &mut [u8], w: i32, h: i32, cx: i32, cy: i32, r: i32, cr: u8, cg: u8, cb: u8, a: f32) {
    for d in -r..=r {
        let fall = (1.0 - (d.abs() as f32 / (r.max(1) as f32))).powf(1.5);
        blend_px(buf, w, h, cx + d, cy, cr, cg, cb, a * fall);
        blend_px(buf, w, h, cx, cy + d, cr, cg, cb, a * fall);
    }
    blend_px(buf, w, h, cx, cy, 255, 255, 255, a);
}

fn truncate_ascii(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c.is_ascii() && !c.is_control() { c } else { ' ' }).collect();
    if clean.len() <= max {
        clean
    } else {
        format!("{}...", &clean[..max.saturating_sub(3)])
    }
}

/// Overlay size factor from the display's shorter side: 1.0 at 1080p, up to 1.6 on a 2880x1800 panel.
/// The overlay then multiplies it by the user's `overlay_scale` (default 0.85).
pub fn screen_factor(w: i32, h: i32) -> f32 {
    (w.min(h) as f32 / 1080.0).clamp(0.9, 1.6)
}

/// Caption text scale (5x7 font cells, fractional): about 17px cap height at 2880x1800 with the default scale.
pub fn caption_text_scale(s: f32) -> f32 {
    (1.9 * s).max(1.5)
}

/// Status-bar text scale (about 14px cap height at 2880x1800 with the default scale).
pub fn bar_text_scale(s: f32) -> f32 {
    (1.5 * s).max(1.35)
}

/// Cat-paw size relative to the UI scale (paw is about 60px wide at 2880x1800 with the default scale).
pub const PAW_K: f32 = 1.85;

/// Size of the paw + caption window (hotspot column left_pad px in, 36-character caption maximum).
pub fn paw_window_size(s: f32) -> (i32, i32) {
    let ts = caption_text_scale(s);
    let w = 44.0 * s + 58.0 * s + 36.0 * 6.0 * ts + 32.0 * s + 12.0;
    (w.ceil() as i32, (170.0 * s).ceil() as i32)
}

/// Size of the top status bar.
pub fn pill_size(s: f32) -> (i32, i32) {
    let tp = bar_text_scale(s);
    ((720.0 * s).ceil() as i32, (14.0 * tp + 30.0 * s).ceil() as i32)
}

pub fn text_width(chars: usize, scale: f32) -> f32 {
    chars as f32 * 6.0 * scale
}

/// Draws the 5x7 font at any (fractional) scale with area-coverage anti-aliasing, so small text stays
/// crisp and round-number scales are not required. Glyph origins snap to whole pixels.
pub fn draw_text(buf: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, text: &str, r: u8, g: u8, b: u8, a: f32, scale: f32) {
    let sc = scale.max(1.0);
    let gw = (5.0 * sc).ceil() as i32 + 1;
    let gh = (7.0 * sc).ceil() as i32 + 1;
    let mut cx = x0 as f32;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        let ox = cx.round() as i32;
        for py in 0..gh {
            let fy0 = py as f32;
            let fy1 = fy0 + 1.0;
            for px in 0..gw {
                let fx0 = px as f32;
                let fx1 = fx0 + 1.0;
                let mut cov = 0.0f32;
                for (ry, &bits) in rows.iter().enumerate() {
                    let sy0 = ry as f32 * sc;
                    let oy = (fy1.min(sy0 + sc) - fy0.max(sy0)).max(0.0);
                    if oy <= 0.0 || bits == 0 {
                        continue;
                    }
                    for rx in 0..5 {
                        if (bits & (1 << (4 - rx))) == 0 {
                            continue;
                        }
                        let sx0 = rx as f32 * sc;
                        let ow = (fx1.min(sx0 + sc) - fx0.max(sx0)).max(0.0);
                        cov += ow * oy;
                    }
                }
                if cov > 0.01 {
                    // slight gamma lift keeps thin strokes readable on dark backgrounds
                    blend_px(buf, w, h, ox + px, y0 + py, r, g, b, a * cov.min(1.0).powf(0.8));
                }
            }
        }
        cx += 6.0 * sc;
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '>' => [0x10, 0x08, 0x04, 0x02, 0x04, 0x08, 0x10],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}



static PILL_CURSOR_SPEED_IDX: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Cycles cursor motion mode (`warp` -> `glide` -> `slow` -> `warp`) for Windows/cross-platform pill parity.
pub fn cycle_pill_cursor_mode() -> &'static str {
    let prev = PILL_CURSOR_SPEED_IDX.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let mode = match (prev + 1) % 3 {
        0 => "warp",
        1 => "glide",
        _ => "slow",
    };
    #[cfg(target_os = "macos")]
    crate::mac::input::set_cursor_mode(mode);
    mode
}

pub fn current_pill_cursor_mode() -> &'static str {
    match PILL_CURSOR_SPEED_IDX.load(std::sync::atomic::Ordering::Acquire) % 3 {
        0 => "warp",
        1 => "glide",
        _ => "slow",
    }
}

pub fn set_pill_cursor_mode(mode: &str) -> &'static str {
    let idx: u8 = match mode.trim().to_ascii_lowercase().as_str() {
        "warp" | "fastest" | "fast" => 0,
        "glide" | "normal" | "balanced" => 1,
        "slow" | "deliberate" => 2,
        _ => 0,
    };
    PILL_CURSOR_SPEED_IDX.store(idx, std::sync::atomic::Ordering::Release);
    let canonical = match idx {
        0 => "warp",
        1 => "glide",
        _ => "slow",
    };
    #[cfg(target_os = "macos")]
    crate::mac::input::set_cursor_mode(canonical);
    canonical
}

/// Non-focus-stealing co-control pill click dispatcher shared between Windows Win32 `wnd_proc`
/// and cross-platform tests (Pause/Resume, Stop/AbortFlag, and Speed cycling).
pub fn dispatch_pill_click(
    hits: StatusBarHitRects,
    lx: i32,
    ly: i32,
    control: &crate::control::AgentControl,
    abort_flag: &crate::interrupt::AbortFlag,
) -> Option<&'static str> {
    if hits.safety_gate_id > 0 {
        if hits.allow_btn.contains(lx, ly) {
            crate::safety_gate::global_gate().approve(Some(hits.safety_gate_id));
            return Some("safety_approve");
        }
        if hits.cancel_btn.contains(lx, ly) {
            crate::safety_gate::global_gate().cancel(Some(hits.safety_gate_id));
            return Some("safety_cancel");
        }
    }
    if hits.pause_btn.contains(lx, ly) {
        let next = control.toggle_pause();
        if next == RunState::Running {
            abort_flag.resume();
            return Some("resume");
        }
        return Some("pause");
    }
    if hits.stop_btn.contains(lx, ly) {
        if control.state() == RunState::Stopped {
            abort_flag.resume();
            control.set_state(RunState::Running);
            return Some("resume");
        } else {
            abort_flag.trigger_abort(crate::interrupt::AbortReason::Manual);
            control.set_state(RunState::Stopped);
            return Some("stop");
        }
    }
    if hits.speed_btn.contains(lx, ly) {
        let _mode = cycle_pill_cursor_mode();
        return Some("speed");
    }
    None
}

/// Renders an amber SafetyGate countdown approval bar with clickable `[Allow]` and `[Cancel]`
/// buttons directly into a layered BGRA status pill buffer (`[W15-02]`).
pub fn draw_safety_gate_bar(
    buf: &mut [u8],
    w: i32,
    h: i32,
    info: &crate::safety_gate::SafetyGateOverlayInfo,
    theme: Theme,
    dpi_scale: f32,
    ui_scale: f32,
) -> StatusBarHitRects {
    buf.fill(0);
    if w <= 0 || h <= 0 {
        return StatusBarHitRects::default();
    }
    let _ = theme;
    let eff = (dpi_scale * ui_scale).clamp(0.6, 3.0);
    let pad = (4.0 * eff) as i32;
    let rad = (h as f32 * 0.45).max(8.0);
    let is_countdown = info.mode.eq_ignore_ascii_case("countdown");
    if is_countdown {
        // `[W25-02]` Crimson/coral Brake-Before-Impact pill with bottom countdown progress bar
        fill_rounded_rect(buf, w, h, pad, pad, w - pad * 2, h - pad * 2, rad, 34, 14, 16, 0.95);
        stroke_rounded_rect(buf, w, h, pad, pad, w - pad * 2, h - pad * 2, rad, 2.0, 238, 92, 74, 0.98);
        let frac = if info.timeout_ms > 0 {
            (info.remaining_ms as f32 / info.timeout_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bar_h = (3.0 * eff).round().max(2.0) as i32;
        let bar_max_w = (w - pad * 6).max(8);
        let bar_w = ((bar_max_w as f32) * frac).round() as i32;
        if bar_w > 0 {
            fill_rounded_rect(buf, w, h, pad * 3, h - pad - bar_h - 1, bar_w, bar_h, 1.5, 245, 118, 72, 0.95);
        }
    } else {
        // Warm dark slate pill with amber review border
        fill_rounded_rect(buf, w, h, pad, pad, w - pad * 2, h - pad * 2, rad, 24, 18, 12, 0.94);
        stroke_rounded_rect(buf, w, h, pad, pad, w - pad * 2, h - pad * 2, rad, 2.0, 245, 175, 45, 0.98);
    }

    let btn_h = (h - pad * 4).max(18);
    let btn_y = (h - btn_h) / 2;
    let cancel_w = (72.0 * eff).round().clamp(52.0, (w / 4).max(52) as f32) as i32;
    let allow_w = (68.0 * eff).round().clamp(48.0, (w / 4).max(48) as f32) as i32;
    let gap = (6.0 * eff).round() as i32;
    let cancel_x = (w - pad * 2 - cancel_w).max(pad + 2);
    let allow_x = (cancel_x - gap - allow_w).max(pad + 2);

    // [Allow] / [Run] mint button
    fill_rounded_rect(buf, w, h, allow_x, btn_y, allow_w, btn_h, (btn_h as f32) * 0.4, 34, 170, 115, 0.95);
    // [Cancel] / [BRAKE] rose/crimson button
    let (cr, cg, cb) = if is_countdown { (225, 48, 68) } else { (210, 62, 92) };
    fill_rounded_rect(buf, w, h, cancel_x, btn_y, cancel_w, btn_h, (btn_h as f32) * 0.4, cr, cg, cb, 0.95);

    let ts = bar_text_scale(eff);
    let text_y = (h / 2) - (4.0 * ts) as i32;
    let allow_lbl = if is_countdown { "Run" } else { "Allow" };
    let cancel_lbl = if is_countdown { "BRAKE" } else { "Cancel" };
    draw_text(buf, w, h, allow_x + (10.0 * eff) as i32, text_y, allow_lbl, 255, 255, 255, 0.98, ts);
    draw_text(buf, w, h, cancel_x + (8.0 * eff) as i32, text_y, cancel_lbl, 255, 255, 255, 0.98, ts);

    let rem_s = (info.remaining_ms as f64) / 1000.0;
    // `[W27-02]` Dynamically bound drawn message width to `(allow_x - pad * 4)` so text
    // never overlaps the green `Run`/`Allow` button on compact pills or high `ui_scale`.
    let text_x = pad * 3;
    let avail_px = (allow_x - text_x - pad).max(0) as f32;
    let char_adv = (6.0 * ts).max(1.0);
    let max_chars = (avail_px / char_adv).floor().max(0.0) as usize;
    let raw_msg = if is_countdown {
        format!("BRAKE {:.1}s: {}", rem_s, info.label)
    } else {
        format!("REVIEW {:.1}s: {} '{}'", rem_s, info.action_kind, info.label)
    };
    let clipped_msg: String = raw_msg.chars().take(max_chars).collect();
    if !clipped_msg.is_empty() {
        if is_countdown {
            draw_text(buf, w, h, text_x, text_y, &clipped_msg, 255, 196, 176, 0.98, ts);
        } else {
            draw_text(buf, w, h, text_x, text_y, &clipped_msg, 255, 224, 140, 0.98, ts);
        }
    }

    StatusBarHitRects {
        speed_btn: HitRect::default(),
        pause_btn: HitRect::default(),
        stop_btn: HitRect::default(),
        allow_btn: HitRect { x: allow_x, y: btn_y, w: allow_w, h: btn_h },
        cancel_btn: HitRect { x: cancel_x, y: btn_y, w: cancel_w, h: btn_h },
        safety_gate_id: info.id,
    }
}

/// Renders a frosted-glass click-through floating HUD response card into a BGRA buffer (`[W15-03]`).
pub fn draw_hud_card(
    buf: &mut [u8],
    w: i32,
    h: i32,
    card: &HudCardSpec,
    theme: Theme,
    ui_scale: f32,
) -> HitRect {
    if w <= 0 || h <= 0 || buf.len() < (w as usize) * (h as usize) * 4 {
        return HitRect::default();
    }
    let dots = theme.dot_palette();
    let s = ui_scale.clamp(0.7, 2.5);
    let card_w = (360.0 * s).round().min((w - 24).max(120) as f32) as i32;
    let body_lines: Vec<&str> = card.body.lines().take(6).collect();
    let card_h = ((64.0 + (body_lines.len().max(1) as f32) * 18.0) * s)
        .round()
        .min((h - 24).max(72) as f32) as i32;
    let (cx, cy) = match card.anchor {
        Some((ax, ay)) => (
            ax.clamp(12, (w - card_w - 12).max(12)),
            ay.clamp(12, (h - card_h - 12).max(12)),
        ),
        None => ((w - card_w - 24).max(12), (56.0 * s) as i32),
    };
    let accent = match card.accent.as_deref().map(|a| a.to_ascii_lowercase()).as_deref() {
        Some("mint") | Some("green") | Some("success") => (80, 230, 175),
        Some("amber") | Some("warn") | Some("warning") => (248, 190, 68),
        Some("pink") | Some("red") | Some("error") => (240, 88, 128),
        _ => dots[0],
    };
    let bg = card.bg_color.as_deref().and_then(parse_color_rgb).unwrap_or((18, 16, 30));
    let fg = card.text_color.as_deref().and_then(parse_color_rgb).unwrap_or((242, 244, 250));
    fill_rounded_rect(buf, w, h, cx, cy, card_w, card_h, 14.0 * s, bg.0, bg.1, bg.2, 0.92);
    stroke_rounded_rect(buf, w, h, cx, cy, card_w, card_h, 14.0 * s, 1.8, accent.0, accent.1, accent.2, 0.95);
    let ts = bar_text_scale(s);
    let title_clip: String = card.title.chars().take(42).collect();
    draw_text(buf, w, h, cx + (14.0 * s) as i32, cy + (14.0 * s) as i32, &title_clip, accent.0, accent.1, accent.2, 0.98, ts * 1.05);
    for (idx, line) in body_lines.iter().enumerate() {
        let clipped: String = line.chars().take(52).collect();
        draw_text(
            buf,
            w,
            h,
            cx + (14.0 * s) as i32,
            cy + ((38.0 + (idx as f32) * 18.0) * s) as i32,
            &clipped,
            fg.0,
            fg.1,
            fg.2,
            0.94,
            ts,
        );
    }
    HitRect { x: cx, y: cy, w: card_w, h: card_h }
}

fn draw_line_aa(
    buf: &mut [u8],
    w: i32,
    h: i32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    thick: f32,
    col: (u8, u8, u8),
    a: f32,
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let r = (thick * 0.5).max(1.0);
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        fill_ellipse(buf, w, h, x1 + dx * u, y1 + dy * u, r, r, col.0, col.1, col.2, a);
    }
}

/// Renders Windows/cross-platform visual annotations (`draw_rect`, `draw_circle`, `draw_arrow`, `draw_text`)
/// matching macOS overlay annotation parity.
/// `[W28-03]` / `[W30-02]` Draws a single translucent full-screen dim backdrop with one or more
/// clear spotlight cutouts (`&[[x, y, w, h]]`) for `Batch(action="annotate", dim_background=true)`.
pub fn draw_spotlight_dim(
    buf: &mut [u8],
    w: i32,
    h: i32,
    cutouts: &[[i32; 4]],
    alpha: f32,
) {
    if alpha <= 0.01 || w <= 0 || h <= 0 || cutouts.is_empty() {
        return;
    }
    let padded: Vec<(i32, i32, i32, i32)> = cutouts
        .iter()
        .map(|c| {
            (
                (c[0] - 8).clamp(0, w),
                (c[1] - 8).clamp(0, h),
                (c[0] + c[2].max(16) + 8).clamp(0, w),
                (c[1] + c[3].max(16) + 8).clamp(0, h),
            )
        })
        .collect();
    let dim_a = (0.45 * alpha).clamp(0.0, 0.85);
    for py in 0..h {
        for px in 0..w {
            if padded
                .iter()
                .any(|&(hx0, hy0, hx1, hy1)| py >= hy0 && py < hy1 && px >= hx0 && px < hx1)
            {
                continue;
            }
            blend_px(buf, w, h, px, py, 6, 6, 14, dim_a);
        }
    }
}

/// `[W30-02]` Computes the spotlight cutout rect `[x, y, w, h]` for an `OverlayAnnotation`.
pub fn annotation_spotlight_rect(ann: &OverlayAnnotation) -> [i32; 4] {
    match ann {
        OverlayAnnotation::Rect { x, y, w, h, .. } => [*x, *y, (*w).max(16), (*h).max(16)],
        OverlayAnnotation::Circle { cx, cy, r, .. } => {
            let rr = (*r).max(16);
            [cx - rr, cy - rr, rr * 2, rr * 2]
        }
        OverlayAnnotation::Arrow { x2, y2, .. } => [x2 - 32, y2 - 32, 64, 64],
        OverlayAnnotation::Callout { x, y, .. } | OverlayAnnotation::Text { x, y, .. } => {
            [x - 40, y - 24, 80, 48]
        }
    }
}

pub fn draw_annotations(
    buf: &mut [u8],
    w: i32,
    h: i32,
    alpha: f32,
    scale: f32,
    annotations: &[OverlayAnnotation],
) {
    if alpha <= 0.01 || annotations.is_empty() {
        return;
    }
    let s = scale.clamp(0.6, 3.0);
    let ts = bar_text_scale(s);
    for ann in annotations {
        match ann {
            OverlayAnnotation::Rect { x, y, w: rw, h: rh, color, label } => {
                fill_rounded_rect(buf, w, h, *x, *y, *rw, *rh, 6.0 * s, color.0, color.1, color.2, 0.14 * alpha);
                stroke_rounded_rect(buf, w, h, *x, *y, *rw, *rh, 6.0 * s, 2.2 * s, color.0, color.1, color.2, 0.95 * alpha);
                if !label.is_empty() {
                    draw_text(buf, w, h, *x + 4, (*y - (12.0 * s) as i32).max(2), label, color.0, color.1, color.2, alpha, ts);
                }
            }
            OverlayAnnotation::Circle { cx, cy, r, color, label } => {
                draw_ring(buf, w, h, *cx as f32, *cy as f32, *r as f32, 2.4 * s, *color, 0.95 * alpha);
                if !label.is_empty() {
                    draw_text(buf, w, h, *cx - *r, (*cy - *r - (12.0 * s) as i32).max(2), label, color.0, color.1, color.2, alpha, ts);
                }
            }
            OverlayAnnotation::Arrow { x1, y1, x2, y2, color, label } => {
                draw_line_aa(buf, w, h, *x1 as f32, *y1 as f32, *x2 as f32, *y2 as f32, 2.4 * s, *color, 0.95 * alpha);
                let ang = ((*y2 - *y1) as f32).atan2((*x2 - *x1) as f32);
                let head = 11.0 * s;
                for &delta in &[2.55f32, -2.55f32] {
                    let hx = *x2 as f32 + (ang + delta).cos() * head;
                    let hy = *y2 as f32 + (ang + delta).sin() * head;
                    draw_line_aa(buf, w, h, *x2 as f32, *y2 as f32, hx, hy, 2.2 * s, *color, 0.95 * alpha);
                }
                if !label.is_empty() {
                    draw_text(buf, w, h, (*x1 + *x2) / 2, ((*y1 + *y2) / 2 - 12).max(2), label, color.0, color.1, color.2, alpha, ts);
                }
            }
            OverlayAnnotation::Callout { x, y, label, color } => {
                let bw = ((label.chars().count().min(48) as f32) * 7.2 * s + 22.0 * s).round() as i32;
                let bh = (26.0 * s).round() as i32;
                let bx = (*x).clamp(8, (w - bw - 8).max(8));
                let by = (*y - bh - 8).clamp(8, (h - bh - 8).max(8));
                fill_ellipse(buf, w, h, *x as f32, *y as f32, 5.0 * s, 5.0 * s, color.0, color.1, color.2, alpha * 0.95);
                fill_rounded_rect(buf, w, h, bx, by, bw, bh, 8.0 * s, 18, 16, 30, alpha * 0.92);
                stroke_rounded_rect(buf, w, h, bx, by, bw, bh, 8.0 * s, 1.5, color.0, color.1, color.2, alpha * 0.95);
                let clip: String = label.chars().take(48).collect();
                draw_text(buf, w, h, bx + (10.0 * s) as i32, by + (7.0 * s) as i32, &clip, 245, 245, 252, alpha * 0.96, s);
            }
            OverlayAnnotation::Text { x, y, text, color } => {
                draw_text(buf, w, h, *x, *y, text, color.0, color.1, color.2, alpha, ts);
            }
        }
    }
}


// ------------------------------------------------------------------ Wave 10 [W10-02]: Interactive Non-Clicking Visual Teaching Mode

/// A single visual coaching highlight target (zero clicking, zero focus stealing).
pub fn default_teach_anchor_state() -> String {
    "tracked".to_string()
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TeachStep {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub label: String,
    pub step_num: usize,
    pub total_steps: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_window_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_win_origin: Option<(i32, i32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_snapshot_gen: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_ax_name: Option<String>,
    #[serde(default = "default_teach_anchor_state")]
    pub anchor_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coach_hint: Option<String>,
}

impl TeachStep {
    /// Bounding-box hit-test with a small `pad_px` tolerance so clicks on the border
    /// of a highlighted control reliably auto-advance to the next coaching step.
    pub fn contains_point(&self, px: i32, py: i32, pad_px: i32) -> bool {
        let rw = self.w.max(1);
        let rh = self.h.max(1);
        px >= self.x.saturating_sub(pad_px)
            && px <= self.x.saturating_add(rw).saturating_add(pad_px)
            && py >= self.y.saturating_sub(pad_px)
            && py <= self.y.saturating_add(rh).saturating_add(pad_px)
    }
}

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct TeachStatus {
    pub enabled: bool,
    pub active: bool,
    pub current_index: usize,
    pub total_steps: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_step: Option<TeachStep>,
    pub auto_advance_count: u64,
    pub coach_auto_advance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TeachClickOutcome {
    Advanced(TeachStep),
    Completed,
}

#[derive(Default)]
struct TeachInner {
    steps: Vec<TeachStep>,
    current_index: usize,
    last_verified_vision_seq: u64,
    coach_demand: Option<crate::vision_ring::VisionDemandGuard<'static>>,
}

/// Cross-platform state machine for Interactive Non-Clicking Visual Teaching Mode.
pub struct TeachController {
    enabled: std::sync::atomic::AtomicBool,
    coach_auto_advance: std::sync::atomic::AtomicBool,
    auto_advance_count: std::sync::atomic::AtomicU64,
    inner: std::sync::Mutex<TeachInner>,
}

impl TeachController {
    pub fn new() -> Self {
        Self {
            enabled: std::sync::atomic::AtomicBool::new(false),
            coach_auto_advance: std::sync::atomic::AtomicBool::new(true),
            auto_advance_count: std::sync::atomic::AtomicU64::new(0),
            inner: std::sync::Mutex::new(TeachInner::default()),
        }
    }

    pub fn set_coach_auto_advance(&self, enabled: bool) -> bool {
        self.coach_auto_advance
            .store(enabled, std::sync::atomic::Ordering::Release);
        if std::ptr::eq(self, global_teach()) {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if enabled && self.is_enabled() && !g.steps.is_empty() {
                if g.coach_demand.is_none() {
                    g.coach_demand = Some(crate::vision_ring::global_ring().acquire_demand());
                }
            } else {
                g.coach_demand = None;
            }
        }
        enabled
    }

    pub fn is_coach_auto_advance(&self) -> bool {
        self.coach_auto_advance
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) -> bool {
        self.enabled.store(enabled, std::sync::atomic::Ordering::Release);
        if !enabled {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.steps.clear();
            g.current_index = 0;
        }
        enabled
    }

    pub fn toggle(&self) -> bool {
        let next = !self.is_enabled();
        self.set_enabled(next)
    }

    pub fn start_steps(&self, mut steps: Vec<TeachStep>) -> TeachStatus {
        let total = steps.len();
        for (i, s) in steps.iter_mut().enumerate() {
            if s.step_num == 0 {
                s.step_num = i + 1;
            }
            s.total_steps = total;
            if s.w < 16 {
                s.w = 16;
            }
            if s.h < 16 {
                s.h = 16;
            }
        }
        self.enabled.store(total > 0, std::sync::atomic::Ordering::Release);
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.steps = steps;
            g.current_index = 0;
            g.last_verified_vision_seq = 0;
            if std::ptr::eq(self, global_teach()) && self.is_coach_auto_advance() && !g.steps.is_empty() {
                if g.coach_demand.is_none() {
                    g.coach_demand = Some(crate::vision_ring::global_ring().acquire_demand());
                }
            } else {
                g.coach_demand = None;
            }
        }
        self.status()
    }

    pub fn next_step(&self) -> TeachStatus {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.current_index + 1 < g.steps.len() {
                g.current_index += 1;
            } else {
                g.steps.clear();
                g.current_index = 0;
                self.enabled.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        self.status()
    }

    pub fn prev_step(&self) -> TeachStatus {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.current_index > 0 {
                g.current_index -= 1;
            }
        }
        self.status()
    }

    pub fn clear(&self) -> TeachStatus {
        self.enabled.store(false, std::sync::atomic::Ordering::Release);
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.steps.clear();
            g.current_index = 0;
            g.last_verified_vision_seq = 0;
            g.coach_demand = None;
        }
        self.status()
    }

    pub fn current_step(&self) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.steps.get(g.current_index).cloned()
    }

    pub fn steps_snapshot(&self) -> Vec<TeachStep> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.steps.clone()
    }

    /// `[W14-02]` Marks the active teach step as `anchor_lost` when its anchored window closes
    /// or minimizes, returning `Some(step)` on the transition so callers hide the ghost highlight
    /// and fail closed on `execute_teach_step_now`.
    pub fn mark_active_anchor_lost(&self) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let cur = g.steps.get_mut(cur_idx)?;
        if cur.anchor_state == "anchor_lost" {
            return None;
        }
        cur.anchor_state = "anchor_lost".to_string();
        Some(cur.clone())
    }

    /// `[W16-02]` Self-healing recovery when a previously minimized/hidden/off-Space anchored
    /// window returns: transitions `"anchor_lost"` -> `"tracked"` and returns `Some(step)` even
    /// when the window reappears at its original `(ox, oy)` with zero origin delta.
    pub fn restore_active_anchor_tracked(&self) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let cur = g.steps.get_mut(cur_idx)?;
        if cur.anchor_state != "anchor_lost" {
            return None;
        }
        cur.anchor_state = "tracked".to_string();
        Some(cur.clone())
    }

    /// `[W16-02]` / `[W18-02]` Updates the active teach step's target_ref (`#id` or `ocr:<text>`),
    /// snapshot generation, optional bounding box, and optional window anchor metadata
    /// `(anchor_pid, anchor_window_id, anchor_win_origin)` so drag-tracking stays live.
    pub fn rebind_active_target(
        &self,
        new_target_ref: String,
        new_snapshot_gen: u64,
        new_rect: Option<(i32, i32, i32, i32)>,
    ) -> Option<TeachStep> {
        self.rebind_active_target_with_window(new_target_ref, new_snapshot_gen, new_rect, None, None, None)
    }

    pub fn rebind_active_target_with_window(
        &self,
        new_target_ref: String,
        new_snapshot_gen: u64,
        new_rect: Option<(i32, i32, i32, i32)>,
        anchor_pid: Option<i32>,
        anchor_window_id: Option<u32>,
        anchor_win_origin: Option<(i32, i32)>,
    ) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let cur = g.steps.get_mut(cur_idx)?;
        cur.target_ref = Some(new_target_ref);
        cur.anchor_snapshot_gen = Some(new_snapshot_gen);
        if let Some(pid) = anchor_pid {
            cur.anchor_pid = Some(pid);
        }
        if let Some(wid) = anchor_window_id {
            cur.anchor_window_id = Some(wid);
        }
        if let Some(orig) = anchor_win_origin {
            cur.anchor_win_origin = Some(orig);
        }
        if let Some((x, y, w, h)) = new_rect {
            cur.x = x;
            cur.y = y;
            cur.w = w.max(16);
            cur.h = h.max(16);
        }
        cur.anchor_state = "tracked".to_string();
        Some(cur.clone())
    }

    /// [W12-02] Shifts the active teach step (and sibling steps anchored to the same window)
    /// when its anchored window moves by `>= 2 px`, returning `Some(updated_step)` if changed.
    pub fn update_active_anchor_origin(&self, new_origin: (i32, i32)) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let (dx, dy, win_id) = {
            let cur = g.steps.get(cur_idx)?;
            let (ox, oy) = cur.anchor_win_origin?;
            let dx = new_origin.0 - ox;
            let dy = new_origin.1 - oy;
            if dx.abs() < 2 && dy.abs() < 2 {
                return None;
            }
            (dx, dy, cur.anchor_window_id)
        };
        for (i, step) in g.steps.iter_mut().enumerate() {
            let same_win = i == cur_idx
                || (win_id.is_some() && step.anchor_window_id == win_id);
            if same_win && step.anchor_win_origin.is_some() {
                step.x += dx;
                step.y += dy;
                step.anchor_win_origin = Some(new_origin);
                step.anchor_state = "tracked".to_string();
            }
        }
        g.steps.get(cur_idx).cloned()
    }

    /// [W12-02] Updates the active teach step's bounding box directly from refreshed AXFrame
    /// geometry when shifted/resized by `>= 2 px`.
    pub fn update_active_step_rect(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        new_origin: Option<(i32, i32)>,
    ) -> Option<TeachStep> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let cur = g.steps.get_mut(cur_idx)?;
        let nw = w.max(16);
        let nh = h.max(16);
        let changed = (cur.x - x).abs() >= 2
            || (cur.y - y).abs() >= 2
            || (cur.w - nw).abs() >= 2
            || (cur.h - nh).abs() >= 2;
        if !changed {
            return None;
        }
        cur.x = x;
        cur.y = y;
        cur.w = nw;
        cur.h = nh;
        if let Some(orig) = new_origin {
            cur.anchor_win_origin = Some(orig);
        }
        cur.anchor_state = "tracked".to_string();
        Some(cur.clone())
    }

    pub fn status(&self) -> TeachStatus {
        let enabled = self.is_enabled();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let current_step = if enabled {
            g.steps.get(g.current_index).cloned()
        } else {
            None
        };
        TeachStatus {
            enabled,
            active: current_step.is_some(),
            current_index: g.current_index,
            total_steps: g.steps.len(),
            current_step,
            auto_advance_count: self.auto_advance_count.load(std::sync::atomic::Ordering::Relaxed),
            coach_auto_advance: self.is_coach_auto_advance(),
        }
    }

    /// Passive human-click observer (called from `CGEventTapCreate` / `WH_MOUSE_LL` without
    /// intercepting clicks): if `(px, py)` hits the active teach step's bounding box, advances
    /// automatically to the next step (or completes when on the last step).
    pub fn on_human_click(&self, px: i32, py: i32) -> Option<TeachClickOutcome> {
        if !self.is_enabled() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur = g.steps.get(g.current_index)?;
        if !cur.contains_point(px, py, 8) {
            return None;
        }
        self.auto_advance_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if g.current_index + 1 < g.steps.len() {
            g.current_index += 1;
            let next = g.steps[g.current_index].clone();
            Some(TeachClickOutcome::Advanced(next))
        } else {
            g.steps.clear();
            g.current_index = 0;
            self.enabled.store(false, std::sync::atomic::Ordering::Release);
            Some(TeachClickOutcome::Completed)
        }
    }

    /// `[W22-03]` Coach Auto-Advance on click: optionally re-anchors the active step's bounding box
    /// (adapting to window move/scroll), verifies `expected_app` if set, and advances automatically
    /// when the human clicks inside the live target bounding box.
    pub fn verify_and_auto_advance_on_click(
        &self,
        px: i32,
        py: i32,
        active_app: Option<&str>,
        rebind_box: Option<[i32; 4]>,
    ) -> Option<TeachClickOutcome> {
        if !self.is_enabled() || !self.is_coach_auto_advance() {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur_idx = g.current_index;
        let cur = g.steps.get_mut(cur_idx)?;
        if let Some([rx, ry, rw, rh]) = rebind_box {
            cur.x = rx;
            cur.y = ry;
            cur.w = rw.max(16);
            cur.h = rh.max(16);
            cur.anchor_state = "tracked".to_string();
        }
        if let (Some(exp), Some(act)) = (cur.expected_app.as_deref(), active_app) {
            if !crate::voice_intent::expected_app_matches(exp, act) {
                return None;
            }
        }
        if !cur.contains_point(px, py, 14) {
            return None;
        }
        self.auto_advance_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if g.current_index + 1 < g.steps.len() {
            g.current_index += 1;
            Some(TeachClickOutcome::Advanced(g.steps[g.current_index].clone()))
        } else {
            g.steps.clear();
            g.current_index = 0;
            g.last_verified_vision_seq = 0;
            g.coach_demand = None;
            self.enabled
                .store(false, std::sync::atomic::Ordering::Release);
            Some(TeachClickOutcome::Completed)
        }
    }

    /// `[W22-03]` / `[W24-02]` Coach Auto-Advance on `VisionRing` dirty-tile delta in `expected_app`:
    /// deduplicates by `frame_seq <= last_verified_vision_seq` so stale frames never double-advance.
    pub fn verify_and_auto_advance_on_vision_delta(
        &self,
        frame_seq: u64,
        dirty_tiles: u32,
        active_app: Option<&str>,
    ) -> Option<TeachClickOutcome> {
        if !self.is_enabled() || !self.is_coach_auto_advance() || frame_seq == 0 || dirty_tiles < 2 {
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if frame_seq <= g.last_verified_vision_seq {
            return None;
        }
        let cur = g.steps.get(g.current_index)?;
        let exp = cur.expected_app.as_deref()?.trim();
        let act = active_app?.trim();
        if exp.is_empty() || !crate::voice_intent::expected_app_matches(exp, act) {
            return None;
        }
        g.last_verified_vision_seq = frame_seq;
        self.auto_advance_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if g.current_index + 1 < g.steps.len() {
            g.current_index += 1;
            Some(TeachClickOutcome::Advanced(g.steps[g.current_index].clone()))
        } else {
            g.steps.clear();
            g.current_index = 0;
            g.last_verified_vision_seq = 0;
            g.coach_demand = None;
            self.enabled
                .store(false, std::sync::atomic::Ordering::Release);
            Some(TeachClickOutcome::Completed)
        }
    }
}

pub fn global_teach() -> &'static TeachController {
    static TEACH: std::sync::OnceLock<TeachController> = std::sync::OnceLock::new();
    TEACH.get_or_init(TeachController::new)
}

pub const MAX_RECORDED_TEACH_STEPS: usize = 25;

#[derive(Default)]
struct TeachRecorderInner {
    name: String,
    steps: Vec<TeachStep>,
    paused_for_privacy: bool,
}

/// `[W16-03]` RAM-only Teach Playbook Auto-Recorder: captures human left-clicks into semantic
/// portable `TeachStep` sequences (capped at 25 steps) with automatic `PrivacyGuard` pause.
pub struct TeachRecorder {
    recording: std::sync::atomic::AtomicBool,
    inner: std::sync::Mutex<TeachRecorderInner>,
}

impl TeachRecorder {
    pub fn new() -> Self {
        Self {
            recording: std::sync::atomic::AtomicBool::new(false),
            inner: std::sync::Mutex::new(TeachRecorderInner::default()),
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn start(&self, name: Option<&str>) -> String {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.steps.clear();
        g.paused_for_privacy = false;
        let clean = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("recorded-playbook");
        g.name = clean.to_string();
        self.recording.store(true, std::sync::atomic::Ordering::Release);
        g.name.clone()
    }

    pub fn stop_and_take(&self) -> (String, Vec<TeachStep>) {
        self.recording.store(false, std::sync::atomic::Ordering::Release);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.paused_for_privacy = false;
        let name = if g.name.is_empty() {
            "recorded-playbook".to_string()
        } else {
            std::mem::take(&mut g.name)
        };
        let mut steps = std::mem::take(&mut g.steps);
        let total = steps.len();
        for (i, st) in steps.iter_mut().enumerate() {
            st.step_num = i + 1;
            st.total_steps = total;
        }
        (name, steps)
    }

    pub fn step_count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).steps.len()
    }

    pub fn is_paused_for_privacy(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).paused_for_privacy
    }

    /// Records a single human click as a portable semantic `TeachStep`.
    /// Automatically pauses and returns `None` whenever `PrivacyGuard` detects a sensitive app.
    pub fn record_click_step(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        label: String,
        target_ref: Option<String>,
        anchor_ax_name: Option<String>,
    ) -> Option<TeachStep> {
        self.record_click_step_with_app(x, y, w, h, label, target_ref, anchor_ax_name, None)
    }

    pub fn record_click_step_with_app(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        label: String,
        target_ref: Option<String>,
        anchor_ax_name: Option<String>,
        expected_app: Option<String>,
    ) -> Option<TeachStep> {
        if !self.is_recording() {
            return None;
        }
        if crate::privacy::global().check_frontmost_sensitive().is_some() {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.paused_for_privacy = true;
            return None;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.paused_for_privacy = false;
        if g.steps.len() >= MAX_RECORDED_TEACH_STEPS {
            return None;
        }
        let step_num = g.steps.len() + 1;
        let step = TeachStep {
            x,
            y,
            w: w.max(16),
            h: h.max(16),
            label,
            step_num,
            total_steps: step_num,
            target_ref,
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name,
            anchor_state: "tracked".to_string(),
            expected_app: expected_app.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            coach_hint: None,
        };
        g.steps.push(step.clone());
        Some(step)
    }

    pub fn steps_snapshot(&self) -> (String, Vec<TeachStep>) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.name.clone(), g.steps.clone())
    }

    /// `[W18-01]` Stops recording and securely zeroizes all recorded step strings (`label`,
    /// `target_ref`, `anchor_ax_name`, `expected_app`) and playbook name before clearing.
    pub fn wipe(&self) -> usize {
        self.recording.store(false, std::sync::atomic::Ordering::Release);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = g.steps.len();
        let mut name_bytes = std::mem::take(&mut g.name).into_bytes();
        crate::vision_ring::zeroize_slice(&mut name_bytes);
        for st in g.steps.iter_mut() {
            let mut lb = std::mem::take(&mut st.label).into_bytes();
            crate::vision_ring::zeroize_slice(&mut lb);
            if let Some(ref mut tr) = st.target_ref {
                let mut tb = std::mem::take(tr).into_bytes();
                crate::vision_ring::zeroize_slice(&mut tb);
            }
            if let Some(ref mut ax) = st.anchor_ax_name {
                let mut ab = std::mem::take(ax).into_bytes();
                crate::vision_ring::zeroize_slice(&mut ab);
            }
            if let Some(ref mut ea) = st.expected_app {
                let mut eb = std::mem::take(ea).into_bytes();
                crate::vision_ring::zeroize_slice(&mut eb);
            }
        }
        g.steps.clear();
        g.paused_for_privacy = false;
        count
    }
}

pub fn global_teach_recorder() -> &'static TeachRecorder {
    static REC: std::sync::OnceLock<TeachRecorder> = std::sync::OnceLock::new();
    REC.get_or_init(TeachRecorder::new)
}

/// Renders an animated pulsing Visual Teaching Mode highlight (rounded-rect, numbered step badge,
/// directional pointer arrow, and instruction banner) into a premultiplied BGRA buffer (Windows Direct2D/layered parity).
pub fn draw_teach_highlight(
    buf: &mut [u8],
    w: i32,
    h: i32,
    t: f32,
    step: &TeachStep,
    theme: Theme,
    dpi_scale: f32,
) {
    if w <= 8 || h <= 8 {
        return;
    }
    let s = dpi_scale.clamp(0.75, 2.5);
    let pulse = 0.72 + 0.28 * (t * 4.2).sin();
    let (ar, ag, ab) = theme.accent();
    let pal = theme.dot_palette();
    let (mr, mg, mb) = pal[1];

    // 1. Pulsing highlight rounded-rect + outer halo
    fill_rounded_rect(buf, w, h, step.x, step.y, step.w, step.h, 8.0 * s, mr, mg, mb, 0.14 * pulse);
    stroke_rounded_rect(
        buf,
        w,
        h,
        step.x - 3,
        step.y - 3,
        step.w + 6,
        step.h + 6,
        10.0 * s,
        2.6 * s,
        ar,
        ag,
        ab,
        0.72 * pulse,
    );
    stroke_rounded_rect(
        buf,
        w,
        h,
        step.x,
        step.y,
        step.w,
        step.h,
        8.0 * s,
        2.4 * s,
        mr,
        mg,
        mb,
        0.95,
    );

    // 2. Numbered step badge circle at top-left corner
    let badge_r = (11.0 * s).round();
    let bx = (step.x - 4).max(badge_r as i32 + 2) as f32;
    let by = (step.y - 4).max(badge_r as i32 + 2) as f32;
    fill_ellipse(buf, w, h, bx, by, badge_r, badge_r, mr, mg, mb, 0.96);
    let num_txt = step.step_num.to_string();
    draw_text(
        buf,
        w,
        h,
        (bx - 3.0 * s) as i32,
        (by - 3.5 * s) as i32,
        &num_txt,
        14,
        12,
        24,
        1.0,
        (1.0 * s).max(1.0),
    );

    // 3. Directional arrow pointing into the target box
    let arrow_x = step.x + step.w / 2;
    let from_y = (step.y - (28.0 * s) as i32).max(6);
    let to_y = (step.y - 4).max(from_y + 6);
    let anns = [OverlayAnnotation::Arrow {
        x1: arrow_x,
        y1: from_y,
        x2: arrow_x,
        y2: to_y,
        color: (mr, mg, mb),
        label: String::new(),
    }];
    draw_annotations(buf, w, h, 1.0, s, &anns);

    // 4. Instruction banner pill (+ optional `[W24-02]` coach_hint subtitle)
    let banner = format!("Step {}/{}: {}", step.step_num, step.total_steps.max(1), step.label);
    let hint = step.coach_hint.as_deref().map(str::trim).filter(|h| !h.is_empty());
    let ts = (1.1 * s).max(1.0);
    let sub_ts = (0.95 * s).max(1.0);
    let max_chars = banner.len().max(hint.map(|h| h.len()).unwrap_or(0)).min(52);
    let bw = (text_width(max_chars, ts) + 18.0 * s) as i32;
    let bh = if hint.is_some() {
        (7.0 * ts + 7.0 * sub_ts + 18.0 * s) as i32
    } else {
        (7.0 * ts + 12.0 * s) as i32
    };
    let ban_x = (step.x + step.w / 2 - bw / 2).clamp(6, (w - bw - 6).max(6));
    let ban_y = if step.y > bh + 34 {
        step.y - bh - 30
    } else {
        (step.y + step.h + 10).min((h - bh - 6).max(6))
    };
    fill_rounded_rect(buf, w, h, ban_x, ban_y, bw, bh, 8.0 * s, 16, 14, 28, 0.94);
    stroke_rounded_rect(buf, w, h, ban_x, ban_y, bw, bh, 8.0 * s, 1.5 * s, mr, mg, mb, 0.92);
    draw_text(
        buf,
        w,
        h,
        ban_x + (9.0 * s) as i32,
        ban_y + (6.0 * s) as i32,
        &truncate_ascii(&banner, 52),
        250,
        248,
        255,
        1.0,
        ts,
    );
    if let Some(h_txt) = hint {
        draw_text(
            buf,
            w,
            h,
            ban_x + (9.0 * s) as i32,
            ban_y + (7.0 * ts + 10.0 * s) as i32,
            &truncate_ascii(h_txt, 52),
            195,
            238,
            220,
            0.95,
            sub_ts,
        );
    }
}


/// `[W34-02]` Shared 32-cutout spotlight cap matching macOS `maxDimCutouts = 32` and Windows `MAX_WIN_DIM_CUTOUTS = 32`.
pub const MAX_SPOTLIGHT_CUTOUTS: usize = 32;

/// `[W34-02]` Computes the bounding monitor/union rectangle `[left, top, width, height]` covering
/// all active annotations across monitors, clamped to `virtual_bounds` (`[vx, vy, vw, vh]`).
pub fn compute_annotation_union_rect(
    mon_rects: &[[i32; 4]],
    virtual_bounds: [i32; 4],
) -> [i32; 4] {
    if mon_rects.is_empty() {
        return [
            virtual_bounds[0],
            virtual_bounds[1],
            virtual_bounds[2].max(640),
            virtual_bounds[3].max(480),
        ];
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for &[x, y, w, h] in mon_rects {
        let rw = w.max(1);
        let rh = h.max(1);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x.saturating_add(rw));
        max_y = max_y.max(y.saturating_add(rh));
    }
    let vx0 = virtual_bounds[0];
    let vy0 = virtual_bounds[1];
    let vx1 = virtual_bounds[0].saturating_add(virtual_bounds[2].max(640));
    let vy1 = virtual_bounds[1].saturating_add(virtual_bounds[3].max(480));
    let cx0 = min_x.clamp(vx0, vx1.saturating_sub(1));
    let cy0 = min_y.clamp(vy0, vy1.saturating_sub(1));
    let cx1 = max_x.clamp(cx0.saturating_add(1), vx1);
    let cy1 = max_y.clamp(cy0.saturating_add(1), vy1);
    [cx0, cy0, (cx1 - cx0).max(640), (cy1 - cy0).max(480)]
}

/// `[W33-02]` / `[W35-01]` Formats a status badge caption without double-bracketing captions that already start with `[`.
#[allow(dead_code)]
pub(crate) fn format_status_badge_caption(caption: &str, badge: &str) -> String {
    let b = badge.trim();
    if b.is_empty() || caption.trim_start().starts_with('[') {
        caption.to_string()
    } else {
        format!("[{b}] {caption}")
    }
}

#[cfg(test)]
mod overlay_parity_tests {
    use super::*;

    #[test]
    fn test_windows_co_control_pill_dispatch_and_annotations_parity() {
        let (pw, ph) = pill_size(1.0);
        let mut pill_buf = vec![0u8; (pw * ph * 4) as usize];
        let spark = [0.2f32; 24];
        let hits = draw_status_pill(
            &mut pill_buf,
            pw,
            ph,
            0.5,
            1.0,
            "Running step",
            3,
            12,
            "Windows",
            RunState::Running,
            &spark,
            Theme::Halftone,
            1.0,
            1.0,
        );
        assert!(hits.pause_btn.w > 10 && hits.stop_btn.w > 10 && hits.speed_btn.w > 10);

        let ctrl = crate::control::AgentControl::new("halftone");
        let flag = crate::interrupt::AbortFlag::new();

        let px = hits.pause_btn.x + hits.pause_btn.w / 2;
        let py = hits.pause_btn.y + hits.pause_btn.h / 2;
        assert_eq!(dispatch_pill_click(hits, px, py, &ctrl, &flag), Some("pause"));
        assert_eq!(ctrl.state(), RunState::Paused);
        assert_eq!(dispatch_pill_click(hits, px, py, &ctrl, &flag), Some("resume"));
        assert_eq!(ctrl.state(), RunState::Running);

        let sx = hits.stop_btn.x + hits.stop_btn.w / 2;
        let sy = hits.stop_btn.y + hits.stop_btn.h / 2;
        assert_eq!(dispatch_pill_click(hits, sx, sy, &ctrl, &flag), Some("stop"));
        assert!(flag.is_aborted());
        assert_eq!(ctrl.state(), RunState::Stopped);
        assert_eq!(dispatch_pill_click(hits, sx, sy, &ctrl, &flag), Some("resume"));
        assert!(!flag.is_aborted());
        assert_eq!(ctrl.state(), RunState::Running);

        let spx = hits.speed_btn.x + hits.speed_btn.w / 2;
        let spy = hits.speed_btn.y + hits.speed_btn.h / 2;
        let before_mode = current_pill_cursor_mode();
        assert_eq!(dispatch_pill_click(hits, spx, spy, &ctrl, &flag), Some("speed"));
        let after_mode = current_pill_cursor_mode();
        assert_ne!(before_mode, after_mode);

        let (aw, ah) = (240i32, 160i32);
        let mut abuf = vec![0u8; (aw * ah * 4) as usize];
        let anns = vec![
            OverlayAnnotation::Rect { x: 10, y: 20, w: 60, h: 40, color: (80, 240, 160), label: "Box".into() },
            OverlayAnnotation::Circle { cx: 120, cy: 80, r: 24, color: (255, 110, 140), label: "Dot".into() },
            OverlayAnnotation::Arrow { x1: 150, y1: 30, x2: 210, y2: 100, color: (90, 180, 255), label: "Go".into() },
            OverlayAnnotation::Text { x: 20, y: 130, text: "Hello".into(), color: (255, 255, 255) },
        ];
        draw_annotations(&mut abuf, aw, ah, 1.0, 1.0, &anns);
        assert!(abuf.iter().any(|&b| b != 0), "annotations must render non-zero BGRA pixels");
    }

    #[test]
    fn test_teach_mode_progression_hit_test_auto_advance_and_render() {
        let tc = TeachController::new();
        assert!(!tc.is_enabled());
        assert!(tc.current_step().is_none());

        let steps = vec![
            TeachStep {
                x: 100,
                y: 200,
                w: 120,
                h: 40,
                label: "Click File".into(),
                step_num: 1,
                total_steps: 2,
                target_ref: Some("#1".into()),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
                coach_hint: None,
            },
            TeachStep {
                x: 300,
                y: 260,
                w: 140,
                h: 44,
                label: "Click Export".into(),
                step_num: 2,
                total_steps: 2,
                target_ref: Some("ocr:Export".into()),
                            anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
                coach_hint: None,
            },
        ];

        let st = tc.start_steps(steps);
        assert!(st.enabled && st.active);
        assert_eq!(st.current_index, 0);
        assert_eq!(st.total_steps, 2);
        assert_eq!(st.current_step.as_ref().unwrap().label, "Click File");

        // Click outside step 1 bounding box must NOT advance
        assert_eq!(tc.on_human_click(10, 10), None);
        assert_eq!(tc.status().current_index, 0);

        // Click inside step 1 bounding box auto-advances passively to step 2
        let adv = tc.on_human_click(150, 220);
        match adv {
            Some(TeachClickOutcome::Advanced(next)) => {
                assert_eq!(next.step_num, 2);
                assert_eq!(next.label, "Click Export");
            }
            other => panic!("expected Advanced(step 2), got {:?}", other),
        }
        assert_eq!(tc.status().auto_advance_count, 1);

        // Prev/Next navigation
        assert_eq!(tc.prev_step().current_index, 0);
        assert_eq!(tc.next_step().current_index, 1);

        // Click inside final step completes & clears cleanly
        assert_eq!(tc.on_human_click(360, 280), Some(TeachClickOutcome::Completed));
        let final_st = tc.status();
        assert!(!final_st.active);
        assert!(!final_st.enabled);
        assert_eq!(final_st.auto_advance_count, 2);

        // Windows Direct2D/layered parity renderer produces non-zero pixels
        let mut buf = vec![0u8; 640 * 480 * 4];
        draw_teach_highlight(
            &mut buf,
            640,
            480,
            0.5,
            &TeachStep {
                x: 120,
                y: 120,
                w: 100,
                h: 36,
                label: "Click Submit".into(),
                step_num: 1,
                total_steps: 1,
                target_ref: None,
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
                coach_hint: None,
            },
            Theme::Halftone,
            1.0,
        );
        assert!(buf.iter().any(|&b| b != 0));
    }

    #[test]
    fn test_teach_step_live_anchor_shift_updates_box_and_hit_test() {
        let tc = TeachController::new();
        let _ = tc.start_steps(vec![TeachStep {
            x: 200,
            y: 300,
            w: 100,
            h: 40,
            label: "Dark Mode".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("#5".into()),
            anchor_pid: Some(1234),
            anchor_window_id: Some(77),
            anchor_win_origin: Some((100, 100)),
            anchor_snapshot_gen: None,
            anchor_ax_name: None,
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        }]);
        let shifted = tc
            .update_active_anchor_origin((220, 60))
            .expect("shift >= 2px must update step");
        assert_eq!((shifted.x, shifted.y), (320, 260));
        assert_eq!(shifted.anchor_win_origin, Some((220, 60)));
        assert!(tc.on_human_click(250, 320).is_none());
        assert_eq!(tc.on_human_click(370, 280), Some(TeachClickOutcome::Completed));
    }

    #[test]
    fn test_w15_windows_safety_gate_bar_hit_rects() {
        let (w, h) = (560i32, 46i32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let info = crate::safety_gate::SafetyGateOverlayInfo {
            id: 42,
            action_kind: "Browser.click".into(),
            label: "Delete Repository".into(),
            reason: "destructive:delete".into(),
            timeout_ms: 3500,
            remaining_ms: 2800,
            created_at_ms: 0,
            mode: "confirm".into(),
        };
        let hits = draw_safety_gate_bar(&mut buf, w, h, &info, Theme::Pastel, 1.0, 1.0);
        assert_eq!(hits.safety_gate_id, 42);
        assert!(hits.allow_btn.w > 0 && hits.allow_btn.h > 0);
        assert!(hits.cancel_btn.w > 0 && hits.cancel_btn.h > 0);
        assert!(hits.allow_btn.x >= 0 && hits.allow_btn.x + hits.allow_btn.w <= w);
        assert!(hits.cancel_btn.x >= 0 && hits.cancel_btn.x + hits.cancel_btn.w <= w);
        assert!(hits.allow_btn.x + hits.allow_btn.w <= hits.cancel_btn.x);
        assert!(buf.chunks_exact(4).any(|px| px[3] > 0), "safety gate bar must render non-empty pixels");
    }

    #[test]
    fn test_w15_hud_card_render_non_empty_pixels() {
        let (w, h) = (800i32, 480i32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let card = HudCardSpec {
            title: "Build Status".into(),
            body: "All 142 tests passed.\nReady to deploy v0.39.0.".into(),
            anchor: Some((120, 80)),
            accent: Some("mint".into()),
            ttl_ms: 6000,
            bg_color: None,
            text_color: None,
        };
        let rect = draw_hud_card(&mut buf, w, h, &card, Theme::Pastel, 1.0);
        assert!(rect.w >= 200 && rect.h >= 64);
        assert!(buf.chunks_exact(4).any(|px| px[3] > 0), "HUD card must render non-empty BGRA alpha pixels");
    }

    #[test]
    fn test_w16_02_restore_active_anchor_tracked_even_with_zero_delta() {
        let ctrl = TeachController::new();
        let step = TeachStep {
            x: 200,
            y: 300,
            w: 100,
            h: 40,
            label: "Submit".into(),
            step_num: 1,
            total_steps: 1,
            target_ref: Some("#4".into()),
            anchor_pid: Some(777),
            anchor_window_id: Some(888),
            anchor_win_origin: Some((100, 100)),
            anchor_snapshot_gen: Some(5),
            anchor_ax_name: Some("Submit".into()),
            anchor_state: "tracked".into(),
            expected_app: None,
            coach_hint: None,
        };
        let _ = ctrl.start_steps(vec![step]);
        let lost = ctrl.mark_active_anchor_lost().expect("transition to anchor_lost");
        assert_eq!(lost.anchor_state, "anchor_lost");
        // Zero origin delta still fails update_active_anchor_origin, so restore_active_anchor_tracked must recover
        assert!(ctrl.update_active_anchor_origin((100, 100)).is_none());
        let restored = ctrl.restore_active_anchor_tracked().expect("must recover to tracked");
        assert_eq!(restored.anchor_state, "tracked");
        assert!(ctrl.restore_active_anchor_tracked().is_none(), "already tracked");
    }

    #[test]
    fn test_w16_03_teach_recorder_captures_and_respects_privacy_guard() {
        let rec = TeachRecorder::new();
        let name = rec.start(Some("demo-flow"));
        assert_eq!(name, "demo-flow");
        assert!(rec.is_recording());

        // Sensitive app active -> auto-pauses and refuses recording
        crate::privacy::global().set_test_frontmost_override(Some("1Password"));
        let blocked = rec.record_click_step(10, 20, 40, 20, "Vault".into(), None, None);
        assert!(blocked.is_none());
        assert!(rec.is_paused_for_privacy());
        assert_eq!(rec.step_count(), 0);

        // Non-sensitive app -> records portable step
        crate::privacy::global().set_test_frontmost_override(None);
        let s1 = rec
            .record_click_step(100, 150, 90, 32, "Export".into(), Some("#12".into()), Some("Export".into()))
            .expect("should record step");
        assert_eq!(s1.step_num, 1);
        assert_eq!(s1.anchor_pid, None);

        let (stopped_name, steps) = rec.stop_and_take();
        assert!(!rec.is_recording());
        assert_eq!(stopped_name, "demo-flow");
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].label, "Export");
    }

    #[test]
    fn test_w17_vector_annotations_circle_arrow_callout_rasterize() {
        let (w, h) = (400i32, 300i32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let anns = vec![
            OverlayAnnotation::Circle { cx: 100, cy: 100, r: 30, color: (80, 230, 175), label: "Target".into() },
            OverlayAnnotation::Arrow { x1: 40, y1: 40, x2: 180, y2: 140, color: (248, 190, 68), label: "Flow".into() },
            OverlayAnnotation::Callout { x: 220, y: 180, label: "Click Save".into(), color: (240, 88, 128) },
        ];
        draw_annotations(&mut buf, w, h, 1.0, 1.0, &anns);
        let lit = buf.chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(lit > 500, "expected >500 non-empty BGRA pixels from vector annotations, got {lit}");
        assert_eq!(parse_color_rgb("#1a2b3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_color_rgb("mint"), Some((80, 230, 175)));
    }


    #[test]
    fn test_w21_translate_annotations_offsets_all_variants() {
        let anns = vec![
            OverlayAnnotation::Rect { x: 100, y: 200, w: 50, h: 30, color: (1, 2, 3), label: "R".into() },
            OverlayAnnotation::Circle { cx: 300, cy: 400, r: 15, color: (4, 5, 6), label: "C".into() },
            OverlayAnnotation::Arrow { x1: 10, y1: 20, x2: 30, y2: 40, color: (7, 8, 9), label: "A".into() },
            OverlayAnnotation::Callout { x: 50, y: 60, label: "K".into(), color: (10, 11, 12) },
            OverlayAnnotation::Text { x: 70, y: 80, text: "T".into(), color: (13, 14, 15) },
        ];
        let shifted = translate_annotations(&anns, -100, -50);
        assert_eq!(shifted[0], OverlayAnnotation::Rect { x: 0, y: 150, w: 50, h: 30, color: (1, 2, 3), label: "R".into() });
        assert_eq!(shifted[1], OverlayAnnotation::Circle { cx: 200, cy: 350, r: 15, color: (4, 5, 6), label: "C".into() });
        assert_eq!(shifted[2], OverlayAnnotation::Arrow { x1: -90, y1: -30, x2: -70, y2: -10, color: (7, 8, 9), label: "A".into() });
        assert_eq!(shifted[3], OverlayAnnotation::Callout { x: -50, y: 10, label: "K".into(), color: (10, 11, 12) });
        assert_eq!(shifted[4], OverlayAnnotation::Text { x: -30, y: 30, text: "T".into(), color: (13, 14, 15) });
    }

    #[test]
    fn test_w22_03_coach_mode_reanchor_click_and_vision_delta_auto_advance() {
        let tc = TeachController::new();
        tc.set_coach_auto_advance(true);
        let s1 = TeachStep {
            x: 100,
            y: 100,
            w: 80,
            h: 32,
            label: "Export".into(),
            step_num: 1,
            total_steps: 2,
            target_ref: Some("ocr:Export".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: Some("Export".into()),
            anchor_state: "tracked".into(),
            expected_app: Some("Figma".into()),
            coach_hint: Some("Click Export in top right".into()),
        };
        let s2 = TeachStep {
            x: 200,
            y: 220,
            w: 90,
            h: 32,
            label: "Save PNG".into(),
            step_num: 2,
            total_steps: 2,
            target_ref: Some("ocr:Save PNG".into()),
            anchor_pid: None,
            anchor_window_id: None,
            anchor_win_origin: None,
            anchor_snapshot_gen: None,
            anchor_ax_name: Some("Save PNG".into()),
            anchor_state: "tracked".into(),
            expected_app: Some("Figma".into()),
            coach_hint: Some("Confirm PNG export".into()),
        };
        tc.start_steps(vec![s1, s2]);

        // Wrong app must not auto-advance
        assert!(tc
            .verify_and_auto_advance_on_click(140, 116, Some("Safari"), None)
            .is_none());

        // Window moved -> re-anchored box [300, 150, 80, 32] + click inside advances to step 2
        let adv = tc.verify_and_auto_advance_on_click(340, 166, Some("Figma"), Some([300, 150, 80, 32]));
        match adv {
            Some(TeachClickOutcome::Advanced(next)) => assert_eq!(next.step_num, 2),
            other => panic!("expected Advanced(2), got {other:?}"),
        }

        // VisionRing dirty-tile delta >= 2 in expected_app completes coaching session
        let done = tc.verify_and_auto_advance_on_vision_delta(42, 3, Some("Figma"));
        assert_eq!(done, Some(TeachClickOutcome::Completed));
        assert!(!tc.is_enabled());
    }

    #[test]
    fn test_w24_02_coach_vision_delta_dedups_frame_seq_and_hex_rgb() {
        let tc = TeachController::new();
        let mk = |n: usize, lbl: &str| TeachStep {
            x: 10, y: 10, w: 60, h: 30, label: lbl.into(), step_num: n, total_steps: 2,
            target_ref: None, anchor_pid: None, anchor_window_id: None, anchor_win_origin: None,
            anchor_snapshot_gen: None, anchor_ax_name: None, anchor_state: "tracked".into(),
            expected_app: Some("Safari".into()), coach_hint: Some("Check toolbar".into()),
        };
        tc.start_steps(vec![mk(1, "Step 1"), mk(2, "Step 2")]);
        // First vision delta on seq=10 advances to step 2
        let adv = tc.verify_and_auto_advance_on_vision_delta(10, 4, Some("Safari"));
        assert!(matches!(adv, Some(TeachClickOutcome::Advanced(s)) if s.step_num == 2));
        // Re-checking on same or older seq must NOT double-advance
        assert!(tc.verify_and_auto_advance_on_vision_delta(10, 4, Some("Safari")).is_none());
        assert!(tc.verify_and_auto_advance_on_vision_delta(9, 4, Some("Safari")).is_none());
        // Newer seq=11 completes
        assert_eq!(tc.verify_and_auto_advance_on_vision_delta(11, 4, Some("Safari")), Some(TeachClickOutcome::Completed));
        // Hex RGB parser
        assert_eq!(parse_hex_rgb("#1A2B3C"), Some((0x1A, 0x2B, 0x3C)));
        assert_eq!(parse_hex_rgb("bad"), None);
    }

#[test]
    fn test_w25_draw_safety_gate_bar_countdown_mode() {
        let w = 480i32;
        let h = 44i32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let info = crate::safety_gate::SafetyGateOverlayInfo {
            id: 42,
            action_kind: "Click".into(),
            label: "Send Email".into(),
            reason: "send".into(),
            mode: "countdown".into(),
            timeout_ms: 2500,
            remaining_ms: 1200,
            created_at_ms: 0,
        };
        let hits = draw_safety_gate_bar(&mut buf, w, h, &info, Theme::Halftone, 1.0, 1.0);
        assert_eq!(hits.safety_gate_id, 42);
        assert!(hits.allow_btn.w > 0 && hits.cancel_btn.w > 0);
        assert!(buf.iter().any(|&b| b > 0));
    }

#[test]
    fn test_w26_status_pill_renders_custom_fg_hex() {
        let (w, h) = (360i32, 54i32);
        let mut buf_custom = vec![0u8; (w * h * 4) as usize];
        let style = crate::control::CaptionStyle {
            preset: "custom".into(),
            bg_hex: "#101018".into(),
            fg_hex: "#FF00AA".into(),
        };
        let spark = [0.2f32; 24];
        let _ = draw_status_pill_with_style(
            &mut buf_custom,
            w,
            h,
            0.0,
            1.0,
            "MacMini",
            5,
            1,
            "Testing custom fg",
            RunState::Running,
            &spark,
            Theme::Halftone,
            1.0,
            1.0,
            Some(&style),
        );
        // Verify at least some pixels carry the custom magenta fg hue (high R, low G, high B)
        let has_custom_fg = buf_custom.chunks_exact(4).any(|px| {
            // BGRA premultiplied
            px[2] > 180 && px[1] < 40 && px[0] > 120 && px[3] > 200
        });
        assert!(has_custom_fg, "draw_status_pill_with_style must render custom fg_hex pixels");
    }
}

#[cfg(test)]
mod w27_safety_bar_clip_tests {
    use super::*;

    #[test]
    fn test_w27_draw_safety_gate_bar_clips_before_allow_button() {
        let w = 300i32;
        let h = 44i32;
        let mut buf_short = vec![0u8; (w * h * 4) as usize];
        let mut buf_long = vec![0u8; (w * h * 4) as usize];
        let info_short = crate::safety_gate::SafetyGateOverlayInfo {
            id: 1,
            action_kind: "Click".into(),
            label: "Del".into(),
            reason: "destructive".into(),
            timeout_ms: 3500,
            remaining_ms: 2500,
            created_at_ms: 0,
            mode: "countdown".into(),
        };
        let mut info_long = info_short.clone();
        info_long.label = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into();

        let rects_short = draw_safety_gate_bar(&mut buf_short, w, h, &info_short, Theme::Halftone, 1.0, 1.25);
        let rects_long = draw_safety_gate_bar(&mut buf_long, w, h, &info_long, Theme::Halftone, 1.0, 1.25);
        let ab = rects_short.allow_btn;
        assert_eq!(ab.x, rects_long.allow_btn.x);
        // Every pixel inside the Allow/Run button must be identical between short and very long labels!
        for y in ab.y..(ab.y + ab.h) {
            for x in ab.x..(ab.x + ab.w) {
                let idx = ((y * w + x) * 4) as usize;
                assert_eq!(
                    &buf_short[idx..idx + 4],
                    &buf_long[idx..idx + 4],
                    "long label corrupted Allow/Run button at ({x},{y})"
                );
            }
        }
    }

#[test]
    fn test_w30_02_draw_spotlight_dim_multi_cutout_slice() {
        let (w, h) = (120, 80);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let cutouts = [[10, 10, 20, 20], [70, 40, 20, 20]];
        draw_spotlight_dim(&mut buf, w, h, &cutouts, 1.0);
        let px_alpha = |x: i32, y: i32| buf[((y * w + x) * 4 + 3) as usize];
        // Both cutout centers stay completely clear (alpha == 0)
        assert_eq!(px_alpha(20, 20), 0);
        assert_eq!(px_alpha(80, 50), 0);
        // Outside pixel gets dimmed in a single pass
        assert!(px_alpha(0, 79) > 50);
    }

    #[test]
    fn test_w34_02_windows_multi_monitor_annotation_union_and_32_cutout_cap() {
        assert_eq!(MAX_SPOTLIGHT_CUTOUTS, 32);
        let union = compute_annotation_union_rect(
            &[[-1920, 0, 1920, 1080], [0, 0, 2560, 1440]],
            [-1920, 0, 4480, 1440],
        );
        assert_eq!(union, [-1920, 0, 4480, 1440]);
        let win_ov = include_str!("overlay.rs");
        assert!(win_ov.contains("enforce_win_dim_cutout_cap"));
        assert!(win_ov.contains("compute_annotation_union_rect"));
    }

    #[test]
    fn test_w35_01_overlay_handle_clone_and_format_status_badge_caption_cross_os() {
        assert_eq!(
            format_status_badge_caption("Batch 1/3: Click", "STEP 1/3"),
            "[STEP 1/3] Batch 1/3: Click"
        );
        assert_eq!(
            format_status_badge_caption("[STEP 1/3] Already bracketed", "STEP 1/3"),
            "[STEP 1/3] Already bracketed"
        );
        assert_eq!(
            format_status_badge_caption("Plain caption", ""),
            "Plain caption"
        );
        // A Windows checkout may use CRLF line endings.
        let win_ov = include_str!("overlay.rs").replace("\r\n", "\n");
        assert!(win_ov.contains("#[derive(Clone)]\npub struct OverlayHandle {"));
    }

}
