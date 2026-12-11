//! Windows tool implementations (names and input schemas identical to stock windows-mcp).

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use windows::Win32::Foundation::{HWND, RECT};

use crate::capture::{self, Canvas};
use crate::desktop::{self, Win};
use crate::input;
use crate::tools::{blocking, filesystem, fmt_num, human, parse_list, Out, R};
use crate::uia::{self, Node, WalkOpts};
use crate::util::*;
use crate::worker::Ctx;
use crate::AppState;

pub async fn dispatch(st: &Arc<AppState>, name: &str, a: &Value) -> R<Out> {
    let a = a.clone();
    let max_w = st.cfg.max_image_width;
    let q = st.cfg.jpeg_quality;
    match name {
        "Snapshot" => {
            let mut o = SnapOpts::from(&a, max_w, q, true);
            if !st.cfg.images {
                o.text_only = o.use_vision;
                o.use_vision = false;
            }
            let full = arg_bool(&a, "full_values", false);
            st.worker
                .run(move |c| {
                    crate::util::FULL_VALUES.store(full, std::sync::atomic::Ordering::Relaxed);
                    let r = snapshot(c, &o);
                    crate::util::FULL_VALUES.store(false, std::sync::atomic::Ordering::Relaxed);
                    r
                })
                .await
                .map(Out::Content)
        }
        "Screenshot" => {
            let mut o = SnapOpts::from(&a, max_w, q, false);
            o.use_vision = true;
            o.use_ui_tree = false;
            o.use_dom = false;
            if !st.cfg.images {
                // The Gemini app drops MCP image blocks, so a picture would never reach the model.
                // Send the full on-screen element list instead: it is what the model can act on.
                o.use_vision = false;
                o.use_ui_tree = true;
                o.text_only = true;
            }
            st.worker.run(move |c| snapshot(c, &o)).await.map(Out::Content)
        }
        "DisplayInventory" => Ok(Out::Json(display_inventory())),
        "Click" => { let bg = bg_mode(st, &a); st.worker.run(move |c| click(c, &a, bg)).await.map(Out::Text) }
        "Type" => { let bg = bg_mode(st, &a); st.worker.run(move |c| type_tool(c, &a, bg)).await.map(Out::Text) }
        "Scroll" => { let bg = bg_mode(st, &a); st.worker.run(move |c| scroll(c, &a, bg)).await.map(Out::Text) }
        "Move" => st.worker.run(move |c| move_tool(c, &a)).await.map(Out::Text),
        "Shortcut" => {
            let s = arg_str(&a, "shortcut").ok_or("shortcut is required")?;
            let s2 = s.clone();
            blocking(move || input::shortcut(&s2)).await?;
            Ok(Out::Text(format!("Pressed {s}.")))
        }
        "Wait" => {
            let d = arg_f64(&a, "duration").ok_or("duration is required")?;
            if d > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(d)).await;
            }
            Ok(Out::Text(format!("Waited for {} seconds.", fmt_num(d))))
        }
        "WaitFor" => wait_for(st, &a).await.map(Out::Text),
        "MultiSelect" => st.worker.run(move |c| multi_select(c, &a)).await.map(Out::Text),
        "MultiEdit" => { let bg = bg_mode(st, &a); st.worker.run(move |c| multi_edit(c, &a, bg)).await.map(Out::Text) }
        "Clipboard" => blocking(move || clipboard(&a)).await.map(Out::Text),
        "App" => app(st, &a).await.map(Out::Text),
        "PowerShell" => {
            let cmd = arg_str(&a, "command").ok_or("command is required")?;
            let to = arg_f64(&a, "timeout").unwrap_or(30.0);
            let (out, code) = powershell(&cmd, to, &[]).await?;
            Ok(Out::Text(format!("Response: {out}\nStatus Code: {code}")))
        }
        "FileSystem" => blocking(move || filesystem(&a)).await.map(Out::Text),
        "Process" => blocking(move || process(&a)).await.map(Out::Text),
        "Registry" => registry(&a).await.map(Out::Text),
        "Notification" => notification(&a).await.map(Out::Text),
        "Scrape" => scrape(st, &a).await.map(Out::Text),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

// ---------------------------------------------------------------- Snapshot / Screenshot

struct SnapOpts {
    use_vision: bool,
    use_dom: bool,
    use_annotation: bool,
    use_ui_tree: bool,
    wref: Option<i64>,
    href: Option<i64>,
    display: Option<Vec<usize>>,
    max_w: u32,
    q: u8,
    text_only: bool,
}

impl SnapOpts {
    fn from(a: &Value, max_w: u32, q: u8, snapshot: bool) -> SnapOpts {
        let display = a.get("display").and_then(|d| d.as_array()).map(|v| v.iter().filter_map(|x| x.as_u64().map(|n| n as usize)).collect());
        SnapOpts {
            use_vision: arg_bool(a, "use_vision", false),
            use_dom: arg_bool(a, "use_dom", false),
            use_annotation: arg_bool(a, "use_annotation", snapshot),
            use_ui_tree: arg_bool(a, "use_ui_tree", true),
            wref: arg_i64(a, "width_reference_line").or_else(|| arg_i64(a, "width_reference_lines")),
            href: arg_i64(a, "height_reference_line").or_else(|| arg_i64(a, "height_reference_lines")),
            display,
            max_w,
            q,
            text_only: false,
        }
    }
}

fn win_rows(ws: &[&Win]) -> Vec<Vec<String>> {
    ws.iter()
        .map(|w| {
            let (wd, ht) = if w.status == "Minimized" { (0, 0) } else { (w.rect.right - w.rect.left, w.rect.bottom - w.rect.top) };
            vec![w.title.clone(), w.depth.to_string(), w.status.to_string(), wd.to_string(), ht.to_string(), w.hwnd.to_string()]
        })
        .collect()
}

fn snapshot(ctx: &mut Ctx, o: &SnapOpts) -> R<Vec<Value>> {
    if o.use_dom && !o.use_ui_tree {
        return Err("use_dom=True requires use_ui_tree=True".into());
    }
    let ds = desktop::displays();
    let sel: Vec<&desktop::Display> = match &o.display {
        Some(idx) if !idx.is_empty() => {
            let mut v = Vec::new();
            for i in idx {
                v.push(ds.get(*i).ok_or_else(|| format!("display index {i} out of range (0..{})", ds.len()))?);
            }
            v
        }
        _ => ds.iter().collect(),
    };
    let region = RECT {
        left: sel.iter().map(|d| d.left).min().unwrap_or(0),
        top: sel.iter().map(|d| d.top).min().unwrap_or(0),
        right: sel.iter().map(|d| d.right).max().unwrap_or(0),
        bottom: sel.iter().map(|d| d.bottom).max().unwrap_or(0),
    };
    let sel_owned: Vec<desktop::Display> = sel.iter().map(|d| (*d).clone()).collect();
    let wins: Vec<Win> = desktop::windows()
        .into_iter()
        .filter(|w| w.status == "Minimized" || uia::intersect(w.frame, region).right > uia::intersect(w.frame, region).left)
        .collect();
    let fg = desktop::foreground();
    let focused: Vec<&Win> = wins.iter().filter(|w| Some(w.hwnd) == fg).collect();
    let opened: Vec<&Win> = wins.iter().filter(|w| Some(w.hwnd) != fg).collect();
    let cur = desktop::cursor();
    let (active, all) = desktop::virtual_desktops();

    // ---- UI tree
    let mut tree_txt = String::new();
    let mut boxes: Vec<RECT> = Vec::new();
    if o.use_ui_tree {
        let mut labels = Vec::new();
        let budget_lines = 1500usize;
        let mut root = Node {
            kind: "desktop".into(),
            name: String::new(),
            rect: region,
            center: (0, 0),
            action: None,
            value: None,
            shortcut: None,
            scroll: None,
            focused: false,
            text_only: false,
            weak: false,
            label: None,
            children: vec![],
        };
        if o.use_dom {
            let fw = focused.first().ok_or("No focused window for use_dom")?;
            if !desktop::is_browser(fw) {
                return Err(format!("use_dom=True requires a focused browser window (focused: {})", fw.title));
            }
            let mut win_node = Node { kind: "window".into(), name: fw.title.clone(), children: vec![], ..root.clone() };
            let opts = WalkOpts { dom: true, max_depth: 200, clip: uia::intersect(fw.frame, region) };
            let mut via_cdp = false;
            if let Some(page) = crate::cdp::read_page(&fw.title) {
                if let Some((_, doc_rect, _)) = ctx.uia.dom_tree_rect(fw.h()) {
                    let sc = (doc_rect.right - doc_rect.left) as f64 / page.inner_w.max(1.0);
                    let mut doc = Node { kind: "document".into(), name: String::new(), rect: doc_rect, center: ((doc_rect.left + doc_rect.right) / 2, (doc_rect.top + doc_rect.bottom) / 2), action: Some("scroll"), value: Some(page.url.clone()), ..root.clone() };
                    for e in &page.els {
                        let r = RECT { left: doc_rect.left + (e.x * sc) as i32, top: doc_rect.top + (e.y * sc) as i32, right: doc_rect.left + ((e.x + e.w) * sc) as i32, bottom: doc_rect.top + ((e.y + e.h) * sc) as i32 };
                        let r = uia::intersect(r, doc_rect);
                        if r.right <= r.left || r.bottom <= r.top {
                            continue;
                        }
                        doc.children.push(Node { kind: e.kind.clone(), name: clean_name(&e.name), rect: r, center: ((r.left + r.right) / 2, (r.top + r.bottom) / 2), action: e.action, value: None, text_only: e.action.is_none(), children: vec![], ..root.clone() });
                    }
                    win_node.children.push(doc);
                    via_cdp = true;
                }
            }
            if !via_cdp {
                let (doc, _, url) = ctx.uia.dom_tree(fw.h(), &opts).ok_or("No browser document (RootWebArea) found in the focused window")?;
                let mut d = doc;
                d.kind = "document".into();
                if d.value.is_none() && !url.is_empty() {
                    d.value = Some(url);
                }
                d.action = Some("scroll");
                win_node.children.push(d);
            }
            uia::assign_labels(&mut win_node, &mut labels, &mut boxes);
            let doc = &win_node.children[0];
            let mut flat = vec![doc];
            uia::flatten(doc, &mut flat);
            tree_txt.push_str("desktop\n");
            tree_txt.push_str(&format!("└── window \"{}\"{}\n", fw.title.replace('"', "'"), if via_cdp { "  [source: devtools]" } else { "" }));
            tree_txt.push_str(&uia::render_flat(&flat, "    ", budget_lines));
            if flat.len() > budget_lines {
                tree_txt.push_str(&format!("\n... [truncated: {} more elements]\n", flat.len() - budget_lines));
            }
        } else {
            let vis = desktop::visible_windows(&wins);
            let mut handles: Vec<(isize, String)> = vis.iter().map(|w| (w.hwnd, w.title.clone())).collect();
            // Taskbar(s)
            for cls in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
                let c = wide(cls);
                let h = unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowW(windows::core::PCWSTR(c.as_ptr()), windows::core::PCWSTR::null()) };
                if let Ok(h) = h {
                    if !h.is_invalid() {
                        handles.push((h.0 as isize, "Taskbar".into()));
                    }
                }
            }
            for (h, title) in handles {
                let hw = HWND(h as *mut _);
                let frame = desktop::frame_rect(hw);
                let opts = WalkOpts { dom: false, max_depth: 60, clip: uia::intersect(frame, region) };
                if opts.clip.right <= opts.clip.left || opts.clip.bottom <= opts.clip.top {
                    continue;
                }
                if let Some(mut n) = ctx.uia.window_tree(hw, &opts) {
                    n.kind = "window".into();
                    n.name = title;
                    n.action = None;
                    n.value = None;
                    root.children.push(n);
                }
            }
            uia::assign_labels(&mut root, &mut labels, &mut boxes);
            let mut budget = budget_lines;
            uia::render(&root, "", true, true, &mut tree_txt, &mut budget);
            if budget == 0 {
                tree_txt.push_str(&format!("\n... [truncated: reached the {budget_lines}-line output limit. Narrow the view with display=[..] or use_dom=True for a browser page]\n"));
            }
        }
        ctx.labels = labels;
    }

    // ---- Image
    let mut image: Option<Value> = None;
    let mut img_lines = String::new();
    if o.use_vision {
        let f = ctx.cap.capture(region);
        let (mut px, w, h) = capture::downscale(&f, o.max_w);
        let scale = f.w as f64 / w as f64;
        {
            let mut cv = Canvas { d: &mut px, w: w as i32, h: h as i32 };
            let tx = |x: i32| ((x - region.left) as f64 / scale) as i32;
            let ty = |y: i32| ((y - region.top) as f64 / scale) as i32;
            if o.use_annotation && o.use_ui_tree {
                for (i, b) in boxes.iter().enumerate() {
                    let c = capture::color(i);
                    cv.rect(tx(b.left), ty(b.top), tx(b.right), ty(b.bottom), c, 2);
                    cv.label(tx(b.left), ty(b.top), i, c);
                }
            }
            if let Some(n) = o.wref.filter(|n| *n > 0) {
                for k in 1..n {
                    cv.vline((w as i64 * k / n) as i32, (128, 128, 128));
                }
            }
            if let Some(n) = o.href.filter(|n| *n > 0) {
                for k in 1..n {
                    cv.hline((h as i64 * k / n) as i32, (128, 128, 128));
                }
            }
            cv.cursor(tx(cur.0), ty(cur.1));
        }
        let jpg = capture::encode_jpeg(&px, w, h, o.q);
        img_lines.push_str(&format!("Screenshot Original Size: ({},{})\n", f.w, f.h));
        if (scale - 1.0).abs() > 1e-6 {
            img_lines.push_str(&format!(
                "Screenshot Coordinate Scale: {:.6} — image pixels are downscaled; multiply every image pixel coordinate by {:.6}{} before passing to Click, Move, Scroll, or any loc= argument (e.g. image pixel (200, 150) → screen coordinate ({}, {}))\n",
                scale,
                scale,
                if region.left != 0 || region.top != 0 { format!(" and add the display origin ({},{})", region.left, region.top) } else { String::new() },
                (200.0 * scale).round() as i32 + region.left,
                (150.0 * scale).round() as i32 + region.top
            ));
        } else {
            img_lines.push_str("Screenshot Coordinate Scale: 1.0 — image pixels equal screen coordinates\n");
        }
        img_lines.push_str(&format!("Screenshot Backend: {}\n", ctx.cap.backend));
        image = Some(json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&jpg), "mimeType": "image/jpeg"}));
    }

    // ---- Text
    let mut t = String::new();
    t.push_str(&format!("Cursor Position: ({}, {})\n", cur.0, cur.1));
    t.push_str(&img_lines);
    if o.text_only {
        t.push_str("Screenshot: text mode (this client cannot see images). Every visible control and text is listed in the UI Tree below; pass an [id:N] as label= or its (x,y) as loc= to Click/Type/Scroll/Move. For a web page, call Snapshot with use_dom=true.\n");
    }
    t.push_str(&format!("Visible Displays: {}\n", desktop::displays_line(&sel_owned)));
    t.push_str(&format!("System Language: {}\n", desktop::language()));
    if !o.use_ui_tree {
        t.push_str("UI Tree: Skipped for fast screenshot-only capture. Call Snapshot when you need interactive or scrollable elements.\n");
    }
    t.push_str("\nActive Desktop:\n");
    t.push_str(&table(&["Name"], &[vec![active]]));
    t.push_str("\nAll Desktops:\n");
    t.push_str(&table(&["Name"], &all.into_iter().map(|n| vec![n]).collect::<Vec<_>>()));
    let hdr = ["Name", "Depth", "Status", "Width", "Height", "Handle"];
    t.push_str("\nFocused Window:\n");
    if focused.is_empty() {
        t.push_str("No active window found\n");
    } else {
        t.push_str(&table(&hdr, &win_rows(&focused)));
    }
    t.push_str("\nOpened Windows:\n");
    if opened.is_empty() {
        t.push_str("No windows found\n");
    } else {
        t.push_str(&table(&hdr, &win_rows(&opened)));
    }
    if o.use_ui_tree {
        t.push_str("\nUI Tree:\n");
        t.push_str(&tree_txt);
        t.push_str("\nUse [id:N] with the label= argument of Click/Type/Scroll/Move, or the (x,y) coordinates with loc=.\n");
    }
    let mut content = vec![json!({"type": "text", "text": t})];
    if let Some(i) = image {
        content.push(i);
    }
    Ok(content)
}

impl uia::Uia {
    /// Just the document rectangle (used to map DevTools CSS pixels to screen pixels).
    pub fn dom_tree_rect(&self, hwnd: HWND) -> Option<((), RECT, ())> {
        let opts = WalkOpts { dom: true, max_depth: 0, clip: RECT { left: i32::MIN / 2, top: i32::MIN / 2, right: i32::MAX / 2, bottom: i32::MAX / 2 } };
        self.dom_tree(hwnd, &opts).map(|(_, r, _)| ((), r, ()))
    }
}

fn display_inventory() -> Value {
    let ds = desktop::displays();
    Value::Array(
        ds.iter()
            .map(|d| {
                let (w, h) = (d.right - d.left, d.bottom - d.top);
                json!({
                    "index": d.index,
                    "device": d.device,
                    "primary": d.primary,
                    "bounds": {"left": d.left, "top": d.top, "right": d.right, "bottom": d.bottom, "width": w, "height": h},
                    "work_area": {"left": d.work.0, "top": d.work.1, "right": d.work.2, "bottom": d.work.3, "width": d.work.2 - d.work.0, "height": d.work.3 - d.work.1},
                    "resolution": format!("{w}x{h}"),
                    "orientation": if w >= h { "landscape" } else { "portrait" },
                    "effective_dpi": d.dpi,
                    "scale": d.dpi as f64 / 96.0,
                })
            })
            .collect(),
    )
}

// ---------------------------------------------------------------- Input tools

fn resolve(ctx: &Ctx, a: &Value, loc_key: &str, label_key: &str) -> R<(i32, i32)> {
    if let Some(l) = arg_i64(a, label_key) {
        return ctx
            .labels
            .get(l as usize)
            .copied()
            .ok_or_else(|| format!("Failed to find element with label {l}: run Snapshot first (known labels: 0..{})", ctx.labels.len()));
    }
    if let Some(p) = parse_point(a.get(loc_key)) {
        return Ok(p);
    }
    Err(format!("Either {loc_key} or {label_key} must be provided."))
}

fn bg_mode(st: &Arc<AppState>, a: &Value) -> bool {
    arg_bool(a, "background", st.cfg.background)
}

struct ClickState {
    fg: isize,
    title: String,
    nwin: usize,
    focus: Option<windows::Win32::UI::Accessibility::IUIAutomationElement>,
    toggle: Option<String>,
}

fn click_state(ctx: &Ctx, x: i32, y: i32) -> ClickState {
    let fg = desktop::foreground().unwrap_or(0);
    ClickState {
        fg,
        title: if fg != 0 { desktop::window_text(HWND(fg as *mut _)) } else { String::new() },
        nwin: desktop::visible_windows(&desktop::windows()).len(),
        focus: ctx.uia.focused(),
        toggle: ctx.uia.toggle_at(x, y).map(|t| t.0),
    }
}

fn click_changes(ctx: &Ctx, b: &ClickState, x: i32, y: i32) -> String {
    std::thread::sleep(Duration::from_millis(150));
    let a = click_state(ctx, x, y);
    let mut out = Vec::new();
    if a.fg != b.fg && a.fg != 0 {
        out.push(format!("Window in front is now {:?}.", a.title));
    } else if a.title != b.title {
        out.push(format!("Window title changed: {:?} -> {:?}.", b.title, a.title));
    }
    if a.nwin > b.nwin {
        out.push(format!("{} new window(s) appeared.", a.nwin - b.nwin));
    } else if a.nwin < b.nwin {
        out.push(format!("{} window(s) closed.", b.nwin - a.nwin));
    }
    if a.toggle != b.toggle {
        if let Some(t) = &a.toggle {
            out.push(format!("The control is now {t}."));
        }
    }
    match (&b.focus, &a.focus) {
        (Some(p), Some(q)) if ctx.uia.same(p, q) => {}
        (_, Some(q)) => out.push(format!("Focus moved to {}.", ctx.uia.describe(q))),
        _ => {}
    }
    if out.is_empty() {
        "No window, focus or control-state change detected (take a Snapshot if you expected the page to change).".into()
    } else {
        format!("After the click: {}", out.join(" "))
    }
}

fn click(ctx: &mut Ctx, a: &Value, bg: bool) -> R<String> {
    let (x, y) = resolve(ctx, a, "loc", "label")?;
    let button = arg_str(a, "button").unwrap_or_else(|| "left".into());
    if !matches!(button.as_str(), "left" | "right" | "middle") {
        return Err(format!("Invalid button '{button}'"));
    }
    let clicks = arg_i64(a, "clicks").unwrap_or(1).clamp(0, 3) as u32;
    if clicks == 0 {
        input::move_to(x, y);
        return Ok(format!("Moved the mouse pointer to ({x},{y})."));
    }
    let before = click_state(ctx, x, y);
    if bg && button == "left" && clicks == 1 {
        if let Ok(how) = ctx.uia.background(x, y, &uia::BgAct::Click) {
            let ch = click_changes(ctx, &before, x, y);
            return Ok(format!("Single left clicked at ({x},{y}) in the background ({how}; mouse and focus untouched).\n{ch}"));
        }
    }
    input::click(x, y, &button, clicks);
    let word = match clicks { 1 => "Single", 2 => "Double", _ => "Triple" };
    let ch = click_changes(ctx, &before, x, y);
    Ok(format!("{word} {button} clicked at ({x},{y}).\n{ch}"))
}

fn is_chromium_fg() -> bool {
    desktop::foreground().map(|h| desktop::class_name(HWND(h as *mut _)).starts_with("Chrome_WidgetWin")).unwrap_or(false)
}

/// Types into the field at (x, y), reads it back and retries once (slower) if it did not stick.
fn type_into(ctx: &mut Ctx, (x, y): (i32, i32), text: &str, clear: bool, caret: &str, enter: bool, bg: bool) -> R<String> {
    use crate::tools::{readback_line, Expect};
    let exp = Expect::new(text, clear, caret);
    let field = ctx.uia.field_at(x, y);
    let before = field.as_ref().and_then(|f| ctx.uia.field_state(f)).map(|f| f.value);
    let desired = match (&before, clear, caret) {
        (_, true, _) | (None, _, _) => text.to_string(),
        (Some(b), false, "start") => format!("{text}{b}"),
        (Some(b), false, _) => format!("{b}{text}"),
    };
    let read = |ctx: &Ctx| field.as_ref().and_then(|f| ctx.uia.field_state(f)).or_else(|| ctx.uia.focused().and_then(|g| ctx.uia.field_state(&g)));
    let mut notes = Vec::new();
    let mut dirty = false;
    if bg && !enter {
        let act = uia::BgAct::SetText { text, clear, at_start: caret == "start" };
        match ctx.uia.background(x, y, &act) {
            Ok(how) => {
                std::thread::sleep(Duration::from_millis(80));
                let f = read(ctx);
                if f.as_ref().map(|f| exp.ok_field(f)).unwrap_or(true) {
                    let (line, _) = readback_line(f.as_ref(), &exp);
                    return Ok(format!("{line}\n(typed in the background with {how}; keyboard and focus untouched)"));
                }
                dirty = true;
                notes.push(format!("background {how} did not stick (field showed {:?})", f.map(|f| f.value).unwrap_or_default()));
            }
            Err(e) => notes.push(format!("background typing unavailable: {e}")),
        }
    }
    let mut last = None;
    for attempt in 0..2 {
        input::click(x, y, "left", 1);
        if let Some(f) = &field {
            let t0 = Instant::now();
            while !ctx.uia.has_focus(f) && t0.elapsed() < Duration::from_millis(700) {
                std::thread::sleep(Duration::from_millis(30));
            }
            if !ctx.uia.has_focus(f) {
                return Err(format!("the field at ({x},{y}) did not take keyboard focus, so nothing was typed (is another window in front?)"));
            }
        } else {
            std::thread::sleep(Duration::from_millis(40));
        }
        let retype = attempt > 0 || dirty;
        let (tx, cl) = if retype { (desired.as_str(), true) } else { (text, clear) };
        if cl {
            input::select_all_delete();
        } else {
            match caret {
                "start" => input::ctrl_key(windows::Win32::UI::Input::KeyboardAndMouse::VK_HOME),
                "end" => input::ctrl_key(windows::Win32::UI::Input::KeyboardAndMouse::VK_END),
                _ => {}
            }
        }
        if attempt == 0 && !is_chromium_fg() {
            input::type_text(tx);
        } else {
            // web pages (and retries): one character at a time
            let pause = if attempt == 0 { 4 } else { 15 };
            for ch in tx.chars() {
                input::type_text(&ch.to_string());
                std::thread::sleep(Duration::from_millis(pause));
            }
        }
        std::thread::sleep(Duration::from_millis(if is_chromium_fg() { 150 } else { 50 }));
        let f = read(ctx);
        let ok = f.as_ref().map(|f| exp.ok_field(f)).unwrap_or(true);
        let unreadable = f.is_none();
        if !ok && attempt == 0 && !unreadable {
            notes.push(format!("keyboard attempt left {:?}; retyped once, slower", f.as_ref().map(|f| f.value.clone()).unwrap_or_default()));
        }
        last = f;
        if ok || unreadable {
            break;
        }
    }
    if enter {
        input::press(windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN);
    }
    let (line, _) = readback_line(last.as_ref(), &exp);
    Ok(format!("{line}\n(typed with the keyboard at ({x},{y}){})", if notes.is_empty() { String::new() } else { format!("; {}", notes.join("; ")) }))
}

fn type_tool(ctx: &mut Ctx, a: &Value, bg: bool) -> R<String> {
    let text = arg_str(a, "text").ok_or("text is required")?;
    let p = resolve(ctx, a, "loc", "label")?;
    let caret = arg_str(a, "caret_position").unwrap_or_else(|| "idle".into());
    type_into(ctx, p, &text, arg_bool(a, "clear", false), &caret, arg_bool(a, "press_enter", false), bg)
}

fn scroll(ctx: &mut Ctx, a: &Value, bg: bool) -> R<String> {
    let at = if a.get("loc").map(|v| !v.is_null()).unwrap_or(false) || arg_i64(a, "label").is_some() {
        Some(resolve(ctx, a, "loc", "label")?)
    } else {
        None
    };
    let ty = arg_str(a, "type").unwrap_or_else(|| "vertical".into());
    let dir = arg_str(a, "direction").unwrap_or_else(|| "down".into());
    let n = arg_i64(a, "wheel_times").unwrap_or(1).max(1) as i32;
    let (horiz, amt) = match (ty.as_str(), dir.as_str()) {
        ("vertical", "up") => (false, n),
        ("vertical", "down") => (false, -n),
        ("horizontal", "left") => (true, -n),
        ("horizontal", "right") => (true, n),
        _ => return Err(format!("Invalid direction '{dir}' for {ty} scroll")),
    };
    if let (true, Some((x, y))) = (bg, at) {
        if let Ok(how) = ctx.uia.background(x, y, &uia::BgAct::Scroll { horiz, amount: amt }) {
            return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y}) in the background ({how}; mouse untouched)."));
        }
    }
    if let Some((x, y)) = at {
        input::move_to(x, y);
    }
    input::scroll(horiz, amt);
    let (x, y) = at.unwrap_or_else(desktop::cursor);
    Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y})."))
}

fn move_tool(ctx: &mut Ctx, a: &Value) -> R<String> {
    let (x, y) = resolve(ctx, a, "loc", "label")?;
    let dur = arg_f64(a, "duration").unwrap_or(0.0).clamp(0.0, 10.0);
    let from = parse_point(a.get("from_loc"));
    if arg_bool(a, "drag", false) || from.is_some() {
        let start = from.unwrap_or_else(desktop::cursor);
        input::drag(start, (x, y), dur);
        return Ok(format!("Dragged from ({},{}) to ({x},{y}).", start.0, start.1));
    }
    if dur > 0.0 {
        input::smooth_move((x, y), dur);
    } else {
        input::move_to(x, y);
    }
    Ok(format!("Moved the mouse pointer to ({x},{y})."))
}

fn multi_select(ctx: &mut Ctx, a: &Value) -> R<String> {
    let ctrl = arg_bool(a, "press_ctrl", true);
    let mut pts = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let i = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).ok_or("labels must be integers")?;
            pts.push(*ctx.labels.get(i as usize).ok_or_else(|| format!("Failed to find element with label {i}"))?);
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            pts.push(parse_point(Some(&v)).ok_or("each loc must be [x, y]")?);
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    for (x, y) in &pts {
        input::click_with_modifier(*x, *y, if ctrl { Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL) } else { None });
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(format!("Multi-selected elements at:\n{}", pts.iter().map(|(x, y)| format!("({x},{y})")).collect::<Vec<_>>().join("\n")))
}

fn multi_edit(ctx: &mut Ctx, a: &Value, bg: bool) -> R<String> {
    let mut items: Vec<((i32, i32), String)> = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let arr = v.as_array().ok_or("labels must be [[label, text], ...]")?;
            let i = arr.first().and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).ok_or("bad label")?;
            let text = arr.get(1).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            items.push((*ctx.labels.get(i as usize).ok_or_else(|| format!("Failed to find element with label {i}"))?, text));
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            let arr = v.as_array().ok_or("locs must be [[x, y, text], ...]")?;
            let x = arr.first().and_then(|x| x.as_f64()).ok_or("bad x")? as i32;
            let y = arr.get(1).and_then(|x| x.as_f64()).ok_or("bad y")? as i32;
            let text = arr.get(2).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            items.push(((x, y), text));
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    let mut out = Vec::new();
    let mut warn = 0;
    for (i, (p, t)) in items.iter().enumerate() {
        let r = type_into(ctx, *p, t, true, "idle", false, bg).unwrap_or_else(|e| format!("WARNING: nothing typed: {e}"));
        if r.contains("WARNING") {
            warn += 1;
        }
        out.push(format!("{}. ({},{}) {}", i + 1, p.0, p.1, r.replace('\n', "\n   ")));
    }
    let head = if warn > 0 { format!("Multi-edited {} fields; {warn} need attention (see WARNING).", items.len()) } else { format!("Multi-edited {} fields; every field verified.", items.len()) };
    Ok(format!("{head}\n{}", out.join("\n")))
}

// ---------------------------------------------------------------- WaitFor

async fn wait_for(st: &Arc<AppState>, a: &Value) -> R<String> {
    let cond = arg_str(a, "condition").ok_or("condition is required")?;
    let text = arg_str(a, "text");
    let wname = arg_str(a, "window_name");
    let timeout = arg_f64(a, "timeout").unwrap_or(10.0).clamp(0.0, 300.0);
    let interval = arg_f64(a, "interval").unwrap_or(0.25).clamp(0.05, 10.0);
    let use_dom = arg_bool(a, "use_dom", false);
    let valid = ["text_exists", "active_window", "element_exists", "element_enabled", "focused_element"];
    if !valid.contains(&cond.as_str()) {
        return Err(format!("Unknown condition '{cond}'. Use one of: {}", valid.join(", ")));
    }
    let start = Instant::now();
    loop {
        let (c, t, w) = (cond.clone(), text.clone(), wname.clone());
        let ok = st.worker.run(move |ctx| check_condition(ctx, &c, t.as_deref(), w.as_deref(), use_dom)).await?;
        if ok {
            return Ok(format!("Condition '{cond}' satisfied after {:.2}s.", start.elapsed().as_secs_f64()));
        }
        if start.elapsed().as_secs_f64() >= timeout {
            return Err(format!("Timed out after {timeout}s waiting for condition '{cond}'"));
        }
        tokio::time::sleep(Duration::from_secs_f64(interval)).await;
    }
}

fn check_condition(ctx: &mut Ctx, cond: &str, text: Option<&str>, wname: Option<&str>, use_dom: bool) -> R<bool> {
    let wins = desktop::windows();
    let fg = desktop::foreground();
    let target: Option<Win> = match wname {
        Some(n) => desktop::find_window(&wins, n),
        None => wins.iter().find(|w| Some(w.hwnd) == fg).cloned(),
    };
    match cond {
        "active_window" => {
            let n = wname.or(text).ok_or("window_name is required for active_window")?;
            Ok(wins.iter().any(|w| Some(w.hwnd) == fg && fuzzy_score(&w.title, n) >= 600))
        }
        "focused_element" => {
            let n = text.ok_or("text is required for focused_element")?.to_lowercase();
            Ok(ctx.uia.focused_name().map(|(name, _)| name.to_lowercase().contains(&n)).unwrap_or(false))
        }
        _ => {
            let n = text.ok_or("text is required for this condition")?;
            let Some(w) = target else { return Ok(false) };
            let tree = if use_dom {
                ctx.uia.dom_tree(w.h(), &WalkOpts { dom: true, max_depth: 200, clip: w.frame }).map(|t| t.0)
            } else {
                ctx.uia.window_tree(w.h(), &WalkOpts { dom: false, max_depth: 60, clip: w.frame })
            };
            let Some(tree) = tree else { return Ok(false) };
            match cond {
                "text_exists" => {
                    let mut s = String::new();
                    uia::all_text(&tree, &mut s);
                    Ok(s.to_lowercase().contains(&n.to_lowercase()))
                }
                "element_exists" => Ok(uia::find_by_name(&tree, n).is_some()),
                "element_enabled" => Ok(uia::find_by_name(&tree, n).map(|e| e.action.is_some()).unwrap_or(false)),
                _ => Ok(false),
            }
        }
    }
}

// ---------------------------------------------------------------- Clipboard

fn clipboard(a: &Value) -> R<String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    const CF_UNICODETEXT: u32 = 13;
    let mode = arg_str(a, "mode").unwrap_or_default();
    let open = || {
        for _ in 0..20 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    match mode.as_str() {
        "get" => unsafe {
            if !open() {
                return Err("Clipboard is busy".into());
            }
            let r = (|| {
                let h = GetClipboardData(CF_UNICODETEXT).ok()?;
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if p.is_null() {
                    return None;
                }
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                let _ = GlobalUnlock(g);
                Some(s)
            })();
            let _ = CloseClipboard();
            Ok(match r {
                Some(s) if !s.is_empty() => format!("Clipboard content:\n{s}"),
                _ => "Clipboard is empty or contains non-text data.".into(),
            })
        },
        "set" => unsafe {
            let Some(text) = arg_str(a, "text") else { return Ok("Error: text parameter required for set mode.".into()) };
            if !open() {
                return Err("Clipboard is busy".into());
            }
            let w = wide(&text);
            let res = (|| -> windows::core::Result<()> {
                EmptyClipboard()?;
                let g = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)?;
                let p = GlobalLock(g) as *mut u16;
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                let _ = GlobalUnlock(g);
                SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0)))?;
                Ok(())
            })();
            let _ = CloseClipboard();
            res.map_err(|e| e.to_string())?;
            let short: String = text.chars().take(100).collect();
            Ok(format!("Clipboard set to: {short}{}", if text.chars().count() > 100 { "..." } else { "" }))
        },
        _ => Ok("Error: mode must be either \"get\" or \"set\".".into()),
    }
}

// ---------------------------------------------------------------- App

static START_APPS: tokio::sync::OnceCell<Vec<(String, String)>> = tokio::sync::OnceCell::const_new();

async fn start_apps() -> &'static Vec<(String, String)> {
    START_APPS
        .get_or_init(|| async {
            let out = powershell("[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + \"`t\" + $_.AppID }", 30.0, &[]).await;
            out.map(|(s, _)| s.lines().filter_map(|l| l.split_once('\t').map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))).collect()).unwrap_or_default()
        })
        .await
}

async fn app(st: &Arc<AppState>, a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_else(|| "launch".into());
    let name = arg_str(a, "name");
    match mode.as_str() {
        "launch" => {
            let n = name.ok_or("name is required for launch mode")?;
            let apps = start_apps().await;
            let best = apps.iter().map(|(nm, id)| (fuzzy_score(nm, &n), nm, id)).filter(|x| x.0 >= 300).max_by_key(|x| x.0);
            if let Some((_, nm, id)) = best {
                std::process::Command::new("explorer.exe").arg(format!("shell:AppsFolder\\{id}")).spawn().map_err(|e| e.to_string())?;
                // Wait (briefly) for its window so the caller can act on it immediately.
                let nm2 = nm.clone();
                for _ in 0..40 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let n3 = nm2.clone();
                    if st.worker.run(move |_| desktop::find_window(&desktop::windows(), &n3).is_some()).await {
                        break;
                    }
                }
                return Ok(format!("Launched {nm}."));
            }
            // Fall back to the shell (App Paths / PATH), like Win+R.
            let w = wide(&n);
            let r = unsafe {
                windows::Win32::UI::Shell::ShellExecuteW(None, windows::core::w!("open"), windows::core::PCWSTR(w.as_ptr()), None, None, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL)
            };
            if r.0 as isize > 32 {
                Ok(format!("Launched {n}."))
            } else {
                Err(format!("Application '{n}' not found in the Start Menu"))
            }
        }
        "launch_executable" => {
            let exe = arg_str(a, "executable").ok_or("executable is required for launch_executable mode")?;
            let args: Vec<String> = match a.get("args") {
                Some(Value::Array(v)) => v.iter().map(|x| x.as_str().map(|s| s.to_string()).unwrap_or_else(|| x.to_string())).collect(),
                Some(Value::String(s)) => serde_json::from_str::<Vec<String>>(s).unwrap_or_else(|_| s.split_whitespace().map(|x| x.to_string()).collect()),
                _ => vec![],
            };
            let mut c = std::process::Command::new(&exe);
            c.args(&args);
            if let Some(cwd) = arg_str(a, "cwd") {
                c.current_dir(cwd);
            }
            let child = c.spawn().map_err(|e| format!("Failed to launch {exe}: {e}"))?;
            Ok(format!("Launched {exe} (pid {}) with args {:?}.", child.id(), args))
        }
        "switch" => {
            let n = name.ok_or("name is required for switch mode")?;
            st.worker
                .run(move |_| {
                    let w = desktop::find_window(&desktop::windows(), &n).ok_or_else(|| format!("Application {n} not found."))?;
                    if desktop::focus_window(w.h()) {
                        Ok(format!("Switched to {} window.", w.title))
                    } else {
                        Err(format!("Failed to switch to {} window.", w.title))
                    }
                })
                .await
        }
        "resize" => {
            let loc = a.get("window_loc").and_then(|v| v.as_array()).map(|v| (v[0].as_i64().unwrap_or(0) as i32, v.get(1).and_then(|x| x.as_i64()).unwrap_or(0) as i32));
            let size = a.get("window_size").and_then(|v| v.as_array()).map(|v| (v[0].as_i64().unwrap_or(0) as i32, v.get(1).and_then(|x| x.as_i64()).unwrap_or(0) as i32));
            if loc.is_none() && size.is_none() {
                return Err("window_loc or window_size is required for resize mode".into());
            }
            st.worker
                .run(move |_| {
                    use windows::Win32::UI::WindowsAndMessaging::*;
                    let wins = desktop::windows();
                    let w = match &name {
                        Some(n) => desktop::find_window(&wins, n).ok_or_else(|| format!("Application {n} not found."))?,
                        None => {
                            let fg = desktop::foreground();
                            wins.into_iter().find(|w| Some(w.hwnd) == fg).ok_or("No active window found")?
                        }
                    };
                    unsafe {
                        if w.status != "Normal" {
                            let _ = ShowWindow(w.h(), SW_RESTORE);
                        }
                        let mut r = RECT::default();
                        let _ = GetWindowRect(w.h(), &mut r);
                        let (x, y) = loc.unwrap_or((r.left, r.top));
                        let (cx, cy) = size.unwrap_or((r.right - r.left, r.bottom - r.top));
                        SetWindowPos(w.h(), None, x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE).map_err(|e| e.to_string())?;
                        Ok(format!("{} resized to {}x{} at ({},{}).", w.title, cx, cy, x, y))
                    }
                })
                .await
        }
        _ => Err(format!("Unknown mode '{mode}'")),
    }
}

// ---------------------------------------------------------------- PowerShell helpers

pub async fn powershell(cmd: &str, timeout_s: f64, env: &[(&str, String)]) -> R<(String, i32)> {
    let prefixed = format!("$ProgressPreference='SilentlyContinue'; [Console]::OutputEncoding=[Text.Encoding]::UTF8;\n{cmd}");
    let enc: Vec<u8> = prefixed.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let b64 = base64::engine::general_purpose::STANDARD.encode(enc);
    let mut c = tokio::process::Command::new("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-OutputFormat", "Text", "-EncodedCommand", &b64]);
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true);
    for (k, v) in env {
        c.env(k, v);
    }
    let child = c.spawn().map_err(|e| e.to_string())?;
    match tokio::time::timeout(Duration::from_secs_f64(timeout_s.max(1.0)), child.wait_with_output()).await {
        Ok(Ok(o)) => {
            let mut s = String::from_utf8_lossy(&o.stdout).trim_end().to_string();
            let e = String::from_utf8_lossy(&o.stderr).trim_end().to_string();
            if !e.is_empty() {
                if !s.is_empty() {
                    s.push('\n');
                }
                s.push_str(&e);
            }
            Ok((s, o.status.code().unwrap_or(-1)))
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Ok((format!("Command timed out after {timeout_s} seconds"), 1)),
    }
}

async fn registry(a: &Value) -> R<String> {
    let mode = arg_str(a, "mode").unwrap_or_default();
    let path = arg_str(a, "path").ok_or("path is required")?;
    let name = arg_str(a, "name");
    let value = arg_str(a, "value");
    let ty = arg_str(a, "type").unwrap_or_else(|| "String".into());
    let mut env = vec![("WMCP_P", path.clone()), ("WMCP_T", ty.clone())];
    if let Some(n) = &name {
        env.push(("WMCP_N", n.clone()));
    }
    if let Some(v) = &value {
        env.push(("WMCP_V", v.clone()));
    }
    let script = match mode.as_str() {
        "get" => {
            if name.is_none() {
                return Ok("Error: name parameter is required for get mode.".into());
            }
            "$v = (Get-ItemProperty -LiteralPath $env:WMCP_P -Name $env:WMCP_N -ErrorAction Stop).($env:WMCP_N); \"Registry value [$env:WMCP_P] $env:WMCP_N = $v\""
        }
        "set" => {
            if name.is_none() {
                return Ok("Error: name parameter is required for set mode.".into());
            }
            if value.is_none() {
                return Ok("Error: value parameter is required for set mode.".into());
            }
            "if (-not (Test-Path -LiteralPath $env:WMCP_P)) { New-Item -Path $env:WMCP_P -Force | Out-Null }
             $v = $env:WMCP_V
             switch ($env:WMCP_T) { 'DWord' { $v = [int]$v } 'QWord' { $v = [long]$v } 'MultiString' { $v = $v -split \"`n\" } 'Binary' { $v = [byte[]]($v -split '[ ,]+' | Where-Object { $_ } | ForEach-Object { [Convert]::ToByte($_, 16) }) } }
             New-ItemProperty -LiteralPath $env:WMCP_P -Name $env:WMCP_N -Value $v -PropertyType $env:WMCP_T -Force -ErrorAction Stop | Out-Null
             \"Registry value [$env:WMCP_P] $env:WMCP_N set to $env:WMCP_V ($env:WMCP_T)\""
        }
        "delete" => {
            if name.is_some() {
                "Remove-ItemProperty -LiteralPath $env:WMCP_P -Name $env:WMCP_N -ErrorAction Stop; \"Registry value [$env:WMCP_P] $env:WMCP_N deleted\""
            } else {
                "Remove-Item -LiteralPath $env:WMCP_P -Recurse -Force -ErrorAction Stop; \"Registry key [$env:WMCP_P] deleted\""
            }
        }
        "list" => {
            "$k = Get-Item -LiteralPath $env:WMCP_P -ErrorAction Stop
             \"Registry key: $env:WMCP_P\"
             \"Values:\"
             foreach ($n in $k.GetValueNames()) { \"  $(if ($n) { $n } else { '(Default)' }) [$($k.GetValueKind($n))] = $($k.GetValue($n))\" }
             \"Sub-keys:\"
             foreach ($s in $k.GetSubKeyNames()) { \"  $s\" }"
        }
        _ => return Ok("Error: mode must be \"get\", \"set\", \"delete\", or \"list\".".into()),
    };
    let (out, code) = powershell(script, 30.0, &env).await?;
    if code != 0 {
        return Err(out);
    }
    Ok(out)
}

async fn notification(a: &Value) -> R<String> {
    let title = arg_str(a, "title").ok_or("title is required")?;
    let msg = arg_str(a, "message").ok_or("message is required")?;
    let app_id = arg_str(a, "app_id").ok_or("app_id is required")?;
    let script = "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$t = $x.GetElementsByTagName('text'); $t.Item(0).AppendChild($x.CreateTextNode($env:WMCP_TITLE)) | Out-Null; $t.Item(1).AppendChild($x.CreateTextNode($env:WMCP_MSG)) | Out-Null
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:WMCP_APPID).Show([Windows.UI.Notifications.ToastNotification]::new($x))";
    let (out, code) = powershell(script, 30.0, &[("WMCP_TITLE", title.clone()), ("WMCP_MSG", msg.clone()), ("WMCP_APPID", app_id)]).await?;
    if code != 0 {
        return Err(out);
    }
    Ok(format!("Notification sent: \"{title}\" - {msg}"))
}

// ---------------------------------------------------------------- Scrape

async fn scrape(st: &Arc<AppState>, a: &Value) -> R<String> {
    let url = arg_str(a, "url").ok_or("url is required")?;
    if arg_bool(a, "use_dom", false) {
        let txt = st
            .worker
            .run(|ctx| {
                let wins = desktop::windows();
                let fg = desktop::foreground();
                let w = wins.into_iter().find(|w| Some(w.hwnd) == fg && desktop::is_browser(w))?;
                let (tree, _, _) = ctx.uia.dom_tree(w.h(), &WalkOpts { dom: true, max_depth: 200, clip: w.frame })?;
                let mut s = String::new();
                uia::all_text(&tree, &mut s);
                Some(s)
            })
            .await;
        return match txt {
            Some(t) if !t.trim().is_empty() => Ok(format!("URL: {url}\nContent:\n{t}")),
            _ => Ok(format!("No DOM information found. Please open {url} in browser first.")),
        };
    }
    let u = url::Url::parse(&url).map_err(|e| format!("Invalid URL: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err("Only http(s) URLs are supported".into());
    }
    let out = tokio::process::Command::new("curl.exe")
        .args(["-sSL", "--compressed", "--max-time", "25", "--max-filesize", "20000000", "-A", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36", "--", u.as_str()])
        .creation_flags(0x0800_0000)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("HTTP request failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let md = html2text::from_read(&out.stdout[..], 120);
    let md = truncate_chars(md.trim(), 60_000);
    let q = arg_str(a, "query").map(|q| format!("Query: {q}\n")).unwrap_or_default();
    Ok(format!("URL: {url}\n{q}Content:\n{md}"))
}

// ---------------------------------------------------------------- Process

fn process(a: &Value) -> R<String> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::*;
    let mode = arg_str(a, "mode").unwrap_or_default();
    let name = arg_str(a, "name").map(|s| s.to_lowercase());
    let pid = arg_i64(a, "pid").map(|p| p as u32);
    let snapshot = || -> Vec<(u32, String)> {
        let mut v = Vec::new();
        unsafe {
            let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return v };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            if Process32FirstW(s, &mut e).is_ok() {
                loop {
                    v.push((e.th32ProcessID, from_wide(&e.szExeFile)));
                    if Process32NextW(s, &mut e).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(s);
        }
        v
    };
    match mode.as_str() {
        "list" => {
            let procs: Vec<(u32, String)> = snapshot()
                .into_iter()
                .filter(|(p, n)| name.as_ref().map(|f| n.to_lowercase().contains(f)).unwrap_or(true) && pid.map(|x| x == *p).unwrap_or(true))
                .collect();
            let sort_by = arg_str(a, "sort_by").unwrap_or_else(|| "memory".into());
            let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
            let times = |p: u32| -> Option<u64> {
                unsafe {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p).ok()?;
                    let (mut c, mut x, mut k, mut u) = Default::default();
                    let r = GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u);
                    let _ = CloseHandle(h);
                    r.ok()?;
                    Some(ft(k) + ft(u))
                }
            };
            let t0: Vec<Option<u64>> = procs.iter().map(|(p, _)| times(*p)).collect();
            let start = Instant::now();
            std::thread::sleep(Duration::from_millis(if sort_by == "cpu" { 250 } else { 100 }));
            let el = start.elapsed().as_nanos() as f64 / 100.0;
            let ncpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
            let mut rows: Vec<(u32, String, f64, u64)> = procs
                .iter()
                .zip(t0)
                .map(|((p, n), a0)| {
                    let cpu = match (a0, times(*p)) {
                        (Some(a), Some(b)) => (b.saturating_sub(a)) as f64 / el / ncpu * 100.0,
                        _ => 0.0,
                    };
                    let mem = unsafe {
                        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, *p)
                            .ok()
                            .map(|h| {
                                let mut pm = PROCESS_MEMORY_COUNTERS::default();
                                let ok = K32GetProcessMemoryInfo(h, &mut pm, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32).as_bool();
                                let _ = CloseHandle(h);
                                if ok { pm.WorkingSetSize as u64 } else { 0 }
                            })
                            .unwrap_or(0)
                    };
                    (*p, n.clone(), cpu, mem)
                })
                .collect();
            match sort_by.as_str() {
                "cpu" => rows.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap()),
                "name" => rows.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
                _ => rows.sort_by(|a, b| b.3.cmp(&a.3)),
            }
            let limit = arg_i64(a, "limit").unwrap_or(20).max(1) as usize;
            let total = rows.len();
            let t = table(
                &["PID", "Name", "CPU%", "Memory"],
                &rows.iter().take(limit).map(|r| vec![r.0.to_string(), r.1.clone(), format!("{:.1}", r.2), human(r.3)]).collect::<Vec<_>>(),
            );
            Ok(format!("Processes ({} of {total}, sorted by {sort_by}):\n{t}", total.min(limit)))
        }
        "kill" => {
            let force = arg_bool(a, "force", false);
            let targets: Vec<(u32, String)> = snapshot()
                .into_iter()
                .filter(|(p, n)| pid.map(|x| x == *p).unwrap_or(false) || name.as_ref().map(|f| n.to_lowercase() == *f || n.to_lowercase() == format!("{f}.exe")).unwrap_or(false))
                .collect();
            if targets.is_empty() {
                return Err("No matching process found (provide pid or exact name)".into());
            }
            let mut done = Vec::new();
            for (p, n) in &targets {
                let ok = if force {
                    unsafe {
                        OpenProcess(PROCESS_TERMINATE, false, *p).map(|h| {
                            let r = TerminateProcess(h, 1).is_ok();
                            let _ = CloseHandle(h);
                            r
                        }).unwrap_or(false)
                    }
                } else {
                    std::process::Command::new("taskkill.exe").args(["/PID", &p.to_string()]).creation_flags(0x0800_0000).output().map(|o| o.status.success()).unwrap_or(false)
                };
                done.push(format!("{} {n} (PID {p})", if ok { "Terminated" } else { "Failed to terminate" }));
            }
            Ok(done.join("\n"))
        }
        _ => Ok("Error: mode must be either \"list\" or \"kill\".".into()),
    }
}

use std::os::windows::process::CommandExt;