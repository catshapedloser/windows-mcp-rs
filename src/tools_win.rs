//! Windows tool implementations (names and input schemas identical to stock windows-mcp).

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use windows::Win32::Foundation::{HWND, RECT};

use crate::capture::{self, Canvas};
use crate::desktop::{self, Win};
use crate::input;
use crate::tools::{blocking, filesystem, fmt_num, human, parse_list, resolve_path, Out, R};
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
            let diff_mode = arg_bool(&a, "diff", false);
            let mut o = SnapOpts::from(&a, max_w, q, true);
            if !st.cfg.images {
                o.text_only = o.use_vision;
                o.use_vision = false;
            }
            let full = arg_bool(&a, "full_values", false);
            let mut blocks = st
                .worker
                .run(move |c| {
                    crate::util::FULL_VALUES.store(full, std::sync::atomic::Ordering::Relaxed);
                    let r = snapshot(c, &o);
                    crate::util::FULL_VALUES.store(false, std::sync::atomic::Ordering::Relaxed);
                    r
                })
                .await?;
            if let Some(first) = blocks.first_mut() {
                if let Some(txt) = first.get("text").and_then(|v| v.as_str()).map(String::from) {
                    let app_hint = crate::agent::extract_focused_app_from_snapshot(&txt);
                    let mut final_txt = st.snap_diff.update_and_diff(&txt, diff_mode);
                    if let Some(recall) = crate::agent::maybe_inject_recall(&st.cfg.dir, app_hint.as_deref(), None) {
                        final_txt.push_str(&recall);
                    }
                    first["text"] = json!(final_txt);
                }
            }
            Ok(Out::Content(blocks))
        }
        "Screenshot" => {
            if let Some(act) = arg_str(&a, "action").filter(|x| matches!(x.as_str(), "record_start" | "record_stop" | "record_status" | "frames_list" | "analyze_frames" | "watch")) {
                return crate::frames::handle_frame_action(st, &act, &a).await.map(Out::Text);
            }
            if arg_str(&a, "action").as_deref() == Some("stream_diff") {
                let images_ok = st.cfg.images;
                let a_c = a.clone();
                let ctrl_sd = st.control.clone();
                return st.worker.run(move |_c| screenshot_stream_diff_win(&a_c, max_w, images_ok, Some(&ctrl_sd))).await.map(Out::Content);
            }
            if let Some(question) = arg_str(&a, "question").filter(|q| !q.trim().is_empty()) {
                let mut la = a.clone();
                la["question"] = json!(question);
                la["screen"] = json!(true);
                return look_tool(st, &la).await.map(Out::Text);
            }
            let mut o = SnapOpts::from(&a, max_w, q, false);
            o.use_vision = true;
            o.use_ui_tree = false;
            o.use_dom = false;
            if !st.cfg.images {
                // The Gemini app drops MCP image blocks, so a picture would never reach the model.
                // Send the full on-screen element list plus OCR text with screen coordinates instead.
                o.use_vision = false;
                o.use_ui_tree = true;
                o.text_only = true;
                o.use_ocr = arg_bool(&a, "use_ocr", true);
            }
            st.worker.run(move |c| snapshot(c, &o)).await.map(Out::Content)
        }
        "Look" => {
            if let Some(act) = arg_str(&a, "action").filter(|x| matches!(x.as_str(), "analyze_frames" | "watch" | "record_start" | "record_stop" | "record_status" | "frames_list")) {
                return crate::frames::handle_frame_action(st, &act, &a).await.map(Out::Text);
            }
            look_tool(st, &a).await.map(Out::Text)
        },
        "Browser" => crate::browser::run(st, &a).await.map(Out::Text),
        "Batch" => crate::agent::run_batch(st, &a).await.map(Out::Text),
        "SiteMemory" => crate::agent::run_site_memory_async(st, &a).await.map(Out::Text),
        "MediaProbe" => {
            if !st.cfg.media_probe {
                return Err("MediaProbe is disabled (set [rust] media_probe = true in config.toml)".into());
            }
            let shape = arg_str(&a, "shape").ok_or("shape is required")?;
            crate::media::probe(st, &shape).map(Out::Content)
        }
        "DisplayInventory" => Ok(Out::Json(display_inventory())),
        "Click" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            let since_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq).unwrap_or(0);
            let t0 = Instant::now();
            let mut out = st.worker.run(move |c| click(c, &a, bg, &ov)).await?;
            let _ = tokio::task::spawn_blocking(move || {
                crate::vision_ring::global_ring().wait_for_seq_after_blocking(since_seq, 35)
            })
            .await;
            if let Some(rcpt) = crate::action_receipt::collect_simple_vision_receipt(
                crate::vision_ring::global_ring(),
                since_seq,
                "win+vision",
                t0.elapsed().as_millis() as u64,
            ) {
                out.push_str(&rcpt);
            }
            Ok(Out::Text(out))
        }
        "Type" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            let press_enter = arg_bool(&a, "press_enter", false);
            let front_app = {
                let wins = desktop::windows();
                let fg = desktop::foreground();
                wins.into_iter().find(|w| Some(w.hwnd) == fg).map(|w| w.name).unwrap_or_default()
            };
            if press_enter {
                let lbl = arg_str(&a, "label").or_else(|| arg_str(&a, "text")).unwrap_or_default();
                if let Some(reason) = crate::safety_gate::classify_type_enter_action(&lbl, &front_app) {
                    let ov_sg = ov.clone();
                    crate::safety_gate::global_gate()
                        .check_async("Type", &lbl, reason, crate::interrupt::global(), move |info| {
                            ov_sg.notify_safety_gate(info);
                        })
                        .await?;
                }
            }
            let typed_text = arg_str(&a, "text").unwrap_or_default();
            let since_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq).unwrap_or(0);
            let t0 = Instant::now();
            let mut out = st.worker.run(move |c| type_tool(c, &a, bg, &ov)).await?;
            if !typed_text.is_empty() {
                crate::action_journal::global_journal().record(
                    "Type",
                    &front_app,
                    crate::action_journal::ReversibleOp::TextReplace {
                        before: String::new(),
                        after: typed_text,
                    },
                );
            }
            let _ = tokio::task::spawn_blocking(move || {
                crate::vision_ring::global_ring().wait_for_seq_after_blocking(since_seq, 35)
            })
            .await;
            if let Some(rcpt) = crate::action_receipt::collect_simple_vision_receipt(
                crate::vision_ring::global_ring(),
                since_seq,
                "win+vision",
                t0.elapsed().as_millis() as u64,
            ) {
                out.push_str(&rcpt);
            }
            Ok(Out::Text(out))
        }
        "Scroll" => { let bg = bg_mode(st, &a); let ov = overlay_for(st, &a); st.worker.run(move |c| scroll(c, &a, bg, &ov)).await.map(Out::Text) }
        "Move" => st.worker.run(move |c| move_tool(c, &a)).await.map(Out::Text),
        "Shortcut" => {
            let bg = bg_mode(st, &a);
            let ov = overlay_for(st, &a);
            if let Some(sc) = crate::safety_gate::extract_shortcut_string(&a) {
                let front_app = {
                    let wins = desktop::windows();
                    let fg = desktop::foreground();
                    wins.into_iter().find(|w| Some(w.hwnd) == fg).map(|w| w.name).unwrap_or_default()
                };
                if let Some(reason) = crate::safety_gate::classify_shortcut_action(&sc, &front_app) {
                    let ov_sg = ov.clone();
                    crate::safety_gate::global_gate()
                        .check_async("Shortcut", &sc, reason, crate::interrupt::global(), move |info| {
                            ov_sg.notify_safety_gate(info);
                        })
                        .await?;
                }
            }
            let since_seq = crate::vision_ring::global_ring().latest_meta().map(|m| m.seq).unwrap_or(0);
            let t0 = Instant::now();
            let mut out = st.worker.run(move |c| shortcut_tool(c, &a, bg, &ov)).await?;
            let _ = tokio::task::spawn_blocking(move || {
                crate::vision_ring::global_ring().wait_for_seq_after_blocking(since_seq, 35)
            })
            .await;
            if let Some(rcpt) = crate::action_receipt::collect_simple_vision_receipt(
                crate::vision_ring::global_ring(),
                since_seq,
                "win+vision",
                t0.elapsed().as_millis() as u64,
            ) {
                out.push_str(&rcpt);
            }
            Ok(Out::Text(out))
        }
        "Wait" => {
            let d = arg_f64(&a, "duration").ok_or("duration is required")?;
            if d > 0.0 {
                tokio::time::sleep(Duration::from_secs_f64(d)).await;
            }
            Ok(Out::Text(format!("Waited for {} seconds.", fmt_num(d))))
        }
        "WaitFor" => wait_for(st, &a).await.map(Out::Text),
        "MultiSelect" => { let bg = bg_mode(st, &a); let ov = overlay_for(st, &a); st.worker.run(move |c| multi_select(c, &a, bg, &ov)).await.map(Out::Text) }
        "MultiEdit" => { let bg = bg_mode(st, &a); let ov = overlay_for(st, &a); st.worker.run(move |c| multi_edit(c, &a, bg, &ov)).await.map(Out::Text) }
        "Clipboard" => blocking(move || clipboard(&a)).await.map(Out::Text),
        "App" => app(st, &a).await.map(Out::Text),
        "PowerShell" => crate::terminal::run_terminal_with_overlay(&a, Some(&st.overlay)).await.map(Out::Text),
        "FileSystem" => blocking(move || filesystem(&a)).await.map(Out::Text),
        "Process" => match arg_str(&a, "mode").as_deref() {
            Some("sysinfo") => crate::sysinfo::run_sysinfo(st, &a).await.map(Out::Text),
            Some("netprobe") => crate::sysinfo::run_netprobe(&a).await.map(Out::Text),
            Some("ports") => crate::sysinfo::run_ports().await.map(Out::Text),
            Some("top") => crate::sysinfo::run_top().await.map(Out::Text),
            _ => blocking(move || process(&a)).await.map(Out::Text),
        },
        "Registry" => registry(&a).await.map(Out::Text),
        "Notification" => { let ov = overlay_for(st, &a); notification(&a, &ov).await.map(Out::Text) }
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
    region: Option<[i32; 4]>,
    max_w: u32,
    q: u8,
    text_only: bool,
    use_ocr: bool,
    window_handle: Option<isize>,
}

impl SnapOpts {
    fn from(a: &Value, max_w: u32, q: u8, snapshot: bool) -> SnapOpts {
        let display = a.get("display").and_then(|d| d.as_array()).map(|v| v.iter().filter_map(|x| x.as_u64().map(|n| n as usize)).collect());
        let region = a.get("region").and_then(|r| r.as_array()).and_then(|arr| {
            if arr.len() >= 4 {
                let rx = arr[0].as_i64()? as i32;
                let ry = arr[1].as_i64()? as i32;
                let rw = arr[2].as_i64()? as i32;
                let rh = arr[3].as_i64()? as i32;
                if rw > 0 && rh > 0 {
                    Some([rx, ry, rw, rh])
                } else {
                    None
                }
            } else {
                None
            }
        });
        SnapOpts {
            use_vision: arg_bool(a, "use_vision", false),
            use_dom: arg_bool(a, "use_dom", false),
            use_annotation: arg_bool(a, "use_annotation", snapshot),
            use_ui_tree: arg_bool(a, "use_ui_tree", true),
            wref: arg_i64(a, "width_reference_line").or_else(|| arg_i64(a, "width_reference_lines")),
            href: arg_i64(a, "height_reference_line").or_else(|| arg_i64(a, "height_reference_lines")),
            display,
            region,
            max_w,
            q,
            text_only: false,
            use_ocr: arg_bool(a, "use_ocr", false),
            window_handle: arg_i64(a, "window_handle").or_else(|| arg_i64(a, "hwnd")).map(|h| h as isize),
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
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        ctx.labels.clear();
        ctx.label_names.clear();
        ctx.label_els.clear();
        return Ok(vec![json!({
            "type": "text",
            "text": crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "Screenshot/Snapshot pixel capture and UIA tree scraping"
            )
        })]);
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
    let base_region = RECT {
        left: sel.iter().map(|d| d.left).min().unwrap_or(0),
        top: sel.iter().map(|d| d.top).min().unwrap_or(0),
        right: sel.iter().map(|d| d.right).max().unwrap_or(0),
        bottom: sel.iter().map(|d| d.bottom).max().unwrap_or(0),
    };
    let region = if let Some([rx, ry, rw, rh]) = o.region {
        let req = RECT {
            left: rx,
            top: ry,
            right: rx.saturating_add(rw),
            bottom: ry.saturating_add(rh),
        };
        let clipped = uia::intersect(base_region, req);
        if clipped.right > clipped.left && clipped.bottom > clipped.top {
            clipped
        } else {
            return Err(format!(
                "Requested region [{rx},{ry},{rw},{rh}] does not intersect display bounds [{},{},{},{}]",
                base_region.left,
                base_region.top,
                base_region.right - base_region.left,
                base_region.bottom - base_region.top
            ));
        }
    } else {
        base_region
    };
    let sel_owned: Vec<desktop::Display> = sel.iter().map(|d| (*d).clone()).collect();
    let priv_guard = crate::privacy::global();
    let wins: Vec<Win> = desktop::windows()
        .into_iter()
        .filter(|w| w.status == "Minimized" || uia::intersect(w.frame, region).right > uia::intersect(w.frame, region).left)
        .filter(|w| {
            let proc_stem = crate::voice_intent::process_stem_for_pid(w.pid).unwrap_or_default();
            priv_guard.match_sensitive_name(&proc_stem).is_none()
                && priv_guard.match_sensitive_name(&w.title).is_none()
        })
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
        let mut label_els = Vec::new();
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
            live: None,
            children: vec![],
        };
        if let Some(target_hwnd) = o.window_handle {
            let hw = HWND(target_hwnd as *mut _);
            let valid = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hw)).as_bool() };
            if !valid {
                return Err(format!("Window handle {target_hwnd} is not a valid window"));
            }
            let title = desktop::window_text(hw);
            let mut target_pid: u32 = 0;
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                    hw,
                    Some(&mut target_pid),
                );
            }
            let target_proc = if target_pid > 0 {
                crate::voice_intent::process_stem_for_pid(target_pid).unwrap_or_default()
            } else {
                String::new()
            };
            if let Some(sensitive) = priv_guard
                .match_sensitive_name(&target_proc)
                .or_else(|| priv_guard.match_sensitive_name(&title))
            {
                return Err(crate::privacy::PrivacyGuard::redact_message(
                    &sensitive,
                    "UI tree snapshot (window_handle)",
                ));
            }
            let frame = desktop::frame_rect(hw);
            let clip = if frame.right > frame.left && frame.bottom > frame.top { frame } else { region };
            let opts = WalkOpts { dom: false, max_depth: 60, clip };
            let mut n = ctx
                .uia
                .window_tree_live(hw, &opts)
                .ok_or_else(|| format!("Failed to read UI tree for window handle {target_hwnd} ({title})"))?;
            n.kind = "window".into();
            n.name = if title.is_empty() { format!("hwnd:{target_hwnd}") } else { title };
            n.action = None;
            n.value = None;
            root.children.push(n);
            uia::assign_labels(&mut root, &mut labels, &mut boxes, &mut label_els);
            let mut budget = budget_lines;
            uia::render(&root, "", true, true, &mut tree_txt, &mut budget);
            if budget == 0 {
                tree_txt.push_str(&format!("\n... [truncated: reached the {budget_lines}-line output limit]\n"));
            }
        } else if o.use_dom {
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
            uia::assign_labels(&mut win_node, &mut labels, &mut boxes, &mut label_els);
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
            uia::assign_labels(&mut root, &mut labels, &mut boxes, &mut label_els);
            let mut budget = budget_lines;
            uia::render(&root, "", true, true, &mut tree_txt, &mut budget);
            if budget == 0 {
                tree_txt.push_str(&format!("\n... [truncated: reached the {budget_lines}-line output limit. Narrow the view with display=[..] or use_dom=True for a browser page]\n"));
            }
        }
        let mut label_names: Vec<String> = Vec::with_capacity(labels.len());
        fn collect_names(n: &Node, out: &mut Vec<String>) {
            if n.action.is_some() {
                out.push(n.name.clone());
            }
            for c in &n.children {
                collect_names(c, out);
            }
        }
        collect_names(&root, &mut label_names);
        ctx.labels = labels;
        ctx.label_names = label_names;
        ctx.last_hwnd = o.window_handle.or(fg);
        ctx.label_els = label_els;
        crate::worker::save_persisted_labels(&ctx.labels, &ctx.label_names, ctx.last_hwnd);
    }

    // ---- Image / OCR
    let mut image: Option<Value> = None;
    let mut img_lines = String::new();
    let mut ocr_section = String::new();
    let mut redacted_windows: usize = 0;
    let captured_frame = if o.use_vision || o.use_ocr {
        let mut f = ctx.cap.capture(region);
        let sens_rects = crate::privacy::global().visible_sensitive_window_rects();
        if !sens_rects.is_empty() {
            let rw = (region.right - region.left).max(1) as f64;
            let scale = (f.w as f64 / rw).clamp(0.25, 8.0);
            redacted_windows = crate::privacy::redact_bgra_rects(
                &mut f.data,
                f.w,
                f.h,
                region.left,
                region.top,
                scale,
                &sens_rects,
            );
        }
        Some(f)
    } else {
        None
    };
    if redacted_windows > 0 {
        img_lines.push_str(&format!(
            "Privacy Shield: [redacted_windows: {redacted_windows}]\n"
        ));
    }
    if o.use_ocr {
        if let Some(f) = captured_frame.as_ref() {
            let t0 = Instant::now();
            match ctx.ocr.recognize(f) {
                Ok(lines) => {
                    let ms = t0.elapsed().as_millis();
                    let max_lines = 400usize;
                    let total = lines.len();
                    ocr_section.push_str(&format!("\nOCR Text ({total} lines, {ms}ms, backend: {}):\n", ctx.cap.backend));
                    for item in lines.iter().take(max_lines) {
                        ocr_section.push_str(&format!("({},{}) \"{}\"\n", item.cx, item.cy, item.text.replace('"', "'")));
                    }
                    if total > max_lines {
                        ocr_section.push_str(&format!("... [truncated: {} more OCR lines]\n", total - max_lines));
                    }
                }
                Err(e) => {
                    ocr_section.push_str(&format!("\nOCR Text: unavailable ({e})\n"));
                }
            }
        }
    }
    if o.use_vision {
        let f = captured_frame.as_ref().unwrap();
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
        t.push_str("Screenshot: text mode (this client cannot see images). Visible controls are listed in the UI Tree below, and recognized screen text with (x,y) coordinates is listed in OCR Text when available; pass an [id:N] as label= or any (x,y) as loc= to Click/Type/Scroll/Move. For a web page, call Snapshot with use_dom=true.\n");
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
    if !ocr_section.is_empty() {
        t.push_str(&ocr_section);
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
        self.dom_rect_fast(hwnd).map(|r| ((), r, ()))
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

type El = windows::Win32::UI::Accessibility::IUIAutomationElement;

/// The live UIA element behind `label=` (kept when the last Snapshot was taken of a specific window_handle).
fn label_el(ctx: &Ctx, a: &Value) -> Option<El> {
    let l = arg_i64(a, "label")?;
    ctx.label_els.get(l as usize)?.clone()
}

fn overlay_for(st: &Arc<AppState>, a: &Value) -> crate::overlay::OverlayHandle {
    if arg_bool(a, "overlay", st.cfg.overlay) {
        st.overlay.clone()
    } else {
        crate::overlay::OverlayHandle::disabled()
    }
}

fn target_hwnd_for(ctx: &Ctx, a: &Value, pt: Option<(i32, i32)>) -> Option<isize> {
    if let Some(h) = arg_i64(a, "window_handle").or_else(|| arg_i64(a, "hwnd")) {
        return Some(h as isize);
    }
    if let Some(el) = label_el(ctx, a) {
        if let Ok(h) = unsafe { el.CurrentNativeWindowHandle() } {
            if !h.is_invalid() {
                let root = unsafe { windows::Win32::UI::WindowsAndMessaging::GetAncestor(h, windows::Win32::UI::WindowsAndMessaging::GA_ROOT) };
                return Some(if root.is_invalid() { h.0 as isize } else { root.0 as isize });
            }
        }
    }
    if let Some((x, y)) = pt {
        let root = unsafe {
            let h = windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(windows::Win32::Foundation::POINT { x, y });
            if h.is_invalid() {
                return None;
            }
            let r = windows::Win32::UI::WindowsAndMessaging::GetAncestor(h, windows::Win32::UI::WindowsAndMessaging::GA_ROOT);
            if r.is_invalid() { h } else { r }
        };
        return Some(root.0 as isize);
    }
    None
}

/// If (x, y) is inside a Chromium page with an open DevTools port: (window title, page rect).
fn cdp_target_at(ctx: &Ctx, x: i32, y: i32) -> Option<(String, RECT)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetWindowThreadProcessId, WindowFromPoint, GA_ROOT};
    let root = unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_invalid() {
            return None;
        }
        let r = GetAncestor(h, GA_ROOT);
        if r.is_invalid() { h } else { r }
    };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(root, Some(&mut pid));
    }
    let proc = desktop::process_name(pid);
    if !matches!(proc.as_str(), "chrome.exe" | "msedge.exe" | "brave.exe" | "chromium.exe" | "vivaldi.exe" | "opera.exe" | "arc.exe") {
        return None;
    }
    let (_, doc_rect, _) = ctx.uia.dom_tree_rect(root)?;
    if x < doc_rect.left || x >= doc_rect.right || y < doc_rect.top || y >= doc_rect.bottom {
        return None;
    }
    let title = desktop::window_text(root);
    if title.is_empty() {
        return None;
    }
    Some((title, doc_rect))
}

fn ov_event(ov: &crate::overlay::OverlayHandle, kind: crate::overlay::ActionKind, target_hwnd: Option<isize>, point: Option<(i32, i32)>, caption: String, step: String) {
    ov.notify(crate::overlay::OverlayEvent { kind, target_hwnd, point, caption, step, next_step: None, highlight_rect: None, theme_override: None });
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

fn refresh_labels_for(ctx: &mut Ctx, target_hwnd: Option<isize>) {
    let hwnd = target_hwnd.or(ctx.last_hwnd).or_else(desktop::foreground);
    let Some(h) = hwnd else { return; };
    let hw = HWND(h as *mut _);
    if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hw)).as_bool() } {
        return;
    }
    let frame = desktop::frame_rect(hw);
    if frame.right <= frame.left || frame.bottom <= frame.top {
        return;
    }
    let opts = WalkOpts { dom: false, max_depth: 60, clip: frame };
    if let Some(mut n) = ctx.uia.window_tree_live(hw, &opts) {
        let mut labels = Vec::new();
        let mut boxes = Vec::new();
        let mut label_els = Vec::new();
        uia::assign_labels(&mut n, &mut labels, &mut boxes, &mut label_els);
        let mut label_names = Vec::with_capacity(labels.len());
        fn collect_n(node: &Node, out: &mut Vec<String>) {
            if node.action.is_some() { out.push(node.name.clone()); }
            for c in &node.children { collect_n(c, out); }
        }
        collect_n(&n, &mut label_names);
        if !labels.is_empty() {
            ctx.labels = labels;
            ctx.label_names = label_names;
            ctx.last_hwnd = Some(h);
            ctx.label_els = label_els;
            crate::worker::save_persisted_labels(&ctx.labels, &ctx.label_names, ctx.last_hwnd);
        }
    }
}


/// True zero-focus background click via Win32 PostMessageW (never moves mouse or steals focus).
fn post_bg_click(target: Option<isize>, x: i32, y: i32, button: &str, clicks: u32) -> Result<&'static str, ()> {
    use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, WindowFromPoint, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };
    let hwnd = match target {
        Some(h) if h != 0 => HWND(h as *mut _),
        _ => {
            let h = unsafe { WindowFromPoint(POINT { x, y }) };
            if h.is_invalid() { return Err(()); }
            h
        }
    };
    let mut pt = POINT { x, y };
    let ok_client = unsafe { ScreenToClient(hwnd, &mut pt).as_bool() };
    if !ok_client {
        return Err(());
    }
    let lparam = LPARAM(((pt.y & 0xFFFF) << 16 | (pt.x & 0xFFFF)) as isize);
    let (down, up, dbl, wflag) = match button {
        "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_RBUTTONDOWN, 0x0002usize),
        "middle" => (WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MBUTTONDOWN, 0x0010usize),
        _ => (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, 0x0001usize),
    };
    unsafe {
        for c in 0..clicks.max(1) {
            let msg_d = if c == 1 && button == "left" { dbl } else { down };
            PostMessageW(Some(hwnd), msg_d, WPARAM(wflag), lparam).map_err(|_| ())?;
            PostMessageW(Some(hwnd), up, WPARAM(0), lparam).map_err(|_| ())?;
        }
    }
    Ok("Win32 PostMessageW")
}

/// True zero-focus background scroll via Win32 PostMessageW WM_MOUSEWHEEL / WM_MOUSEHWHEEL.
fn post_bg_scroll(target: Option<isize>, x: i32, y: i32, horiz: bool, amount: i32) -> Result<&'static str, ()> {
    use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WindowFromPoint, WM_MOUSEHWHEEL, WM_MOUSEWHEEL};
    let hwnd = match target {
        Some(h) if h != 0 => HWND(h as *mut _),
        _ => {
            let h = unsafe { WindowFromPoint(POINT { x, y }) };
            if h.is_invalid() { return Err(()); }
            h
        }
    };
    let delta = (amount.clamp(-20, 20) * 120) as i16 as u16 as usize;
    let wparam = WPARAM(delta << 16);
    let lparam = LPARAM(((y & 0xFFFF) << 16 | (x & 0xFFFF)) as isize);
    let msg = if horiz { WM_MOUSEHWHEEL } else { WM_MOUSEWHEEL };
    unsafe {
        PostMessageW(Some(hwnd), msg, wparam, lparam).map_err(|_| ())?;
    }
    Ok("Win32 PostMessageW")
}

/// True zero-focus background typing via Win32 PostMessageW WM_CHAR (never touches keyboard or steals focus).
fn post_bg_type(target: Option<isize>, x: i32, y: i32, text: &str, enter: bool) -> Result<&'static str, ()> {
    use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, WindowFromPoint, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    };
    let hwnd = match target {
        Some(h) if h != 0 => HWND(h as *mut _),
        _ => {
            let h = unsafe { WindowFromPoint(POINT { x, y }) };
            if h.0.is_null() { return Err(()); }
            h
        }
    };
    unsafe {
        for unit in text.encode_utf16() {
            PostMessageW(Some(hwnd), WM_CHAR, WPARAM(unit as usize), LPARAM(1)).map_err(|_| ())?;
        }
        if enter {
            let vk = WPARAM(VK_RETURN.0 as usize);
            PostMessageW(Some(hwnd), WM_KEYDOWN, vk, LPARAM(1)).map_err(|_| ())?;
            PostMessageW(Some(hwnd), WM_KEYUP, vk, LPARAM(0xC0000001u32 as isize)).map_err(|_| ())?;
        }
    }
    Ok("Win32 PostMessageW WM_CHAR")
}

/// Simultaneous-first guard: NEVER stops or pauses work because the user is busy.
/// Only refuses real hardware fallback if the caller explicitly passes strict_background=true.
fn refuse_focus_steal(a: &Value, _target_hwnd: Option<isize>) -> Option<String> {
    if arg_bool(a, "strict_background", false) || crate::presence::is_quiet_mode() {
        return Some(
            "Strict background / Quiet Mode guard: all background layers (CDP/UIA/PostMessageW) did not match; refusing hardware fallback.".into()
        );
    }
    None
}

/// Cross-platform `Screenshot(action="stream_diff")` on Windows using shared `vision_ring::build_stream_diff_image_with_encoder`.
fn screenshot_stream_diff_win(
    a: &Value,
    max_w: u32,
    images_enabled: bool,
    control: Option<&crate::control::AgentControl>,
) -> R<Vec<Value>> {
    if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
        return Err(crate::privacy::PrivacyGuard::redact_message(
            &sensitive_app,
            "screen capture (stream_diff)",
        ));
    }
    let cursor_id = arg_str(a, "cursor_id").unwrap_or_else(|| "default".into());
    let mut since_seq = arg_i64(a, "since_seq")
        .map(|v| v.max(0) as u64)
        .unwrap_or_else(|| crate::vision_ring::global_stream_diff_cursors().get(&cursor_id));
    let watch_ms = arg_i64(a, "watch_ms").map(|v| v.clamp(100, 15_000) as u64);
    let min_dirty_tiles = arg_i64(a, "min_dirty_tiles")
        .map(|v| v.clamp(1, 256) as u32)
        .unwrap_or(1);
    let ring = crate::vision_ring::global_ring();
    if let Some(w_ms) = watch_ms {
        let watch_since = if since_seq > 0 {
            since_seq
        } else {
            ring.latest_meta().map(|m| m.seq).unwrap_or(0)
        };
        since_seq = watch_since;
        match ring.wait_for_change_blocking(
            watch_since,
            min_dirty_tiles,
            w_ms,
            crate::interrupt::global(),
            control,
        ) {
            Err(reason) => {
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!("Screenshot Stream Diff (watch_ms={w_ms}): interrupted ({reason}). 0 image tokens sent.")
                })]);
            }
            Ok(false) => {
                let eff = crate::vision_ring::global_efficiency();
                eff.record_zero_token_tick();
                eff.record_zero_token_idle_ms(w_ms);
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!("Screenshot Stream Diff (watch_ms={w_ms}): no visual changes (>= {min_dirty_tiles} tiles) since seq={watch_since}. 0 image tokens sent.")
                })]);
            }
            Ok(true) => {}
        }
        if let Some(sensitive_app) = crate::privacy::global().check_frontmost_sensitive() {
            return Err(crate::privacy::PrivacyGuard::redact_message(
                &sensitive_app,
                "screen capture (stream_diff)",
            ));
        }
    }
    let live_sens = crate::privacy::global().visible_sensitive_window_rects().len();
    let (meta, arc) = if let Some(pair) = ring.latest_arc_if_fresh(2_000) {
        if pair.0.redacted_windows as usize == live_sens {
            pair
        } else {
            let vr = desktop::virtual_rect();
            let shot = crate::capture::capture_region_bgra(vr.left, vr.top, vr.w().max(1), vr.h().max(1))
                .ok_or("stream_diff: Windows BGRA capture unavailable")?;
            let dpi_scale = (shot.width as f64 / vr.w().max(1) as f64).clamp(1.0, 4.0);
            ring.push_frame_arc_scaled_redacted(vr.left, vr.top, shot.width, shot.height, dpi_scale, shot.redacted_windows, shot.bgra)
        }
    } else {
        let vr = desktop::virtual_rect();
        let shot = crate::capture::capture_region_bgra(vr.left, vr.top, vr.w().max(1), vr.h().max(1))
            .ok_or("stream_diff: Windows BGRA capture unavailable")?;
        let dpi_scale = (shot.width as f64 / vr.w().max(1) as f64).clamp(1.0, 4.0);
        ring.push_frame_arc_scaled_redacted(vr.left, vr.top, shot.width, shot.height, dpi_scale, shot.redacted_windows, shot.bgra)
    };
    crate::vision_ring::global_stream_diff_cursors().set(&cursor_id, meta.seq);
    let mask_opt = if since_seq > 0 {
        ring.accumulated_tile_mask_since(since_seq).map(|(_, m)| m)
    } else {
        None
    };
    if since_seq > 0 {
        if let Some(m) = mask_opt {
            if crate::vision_ring::tile_mask_count(&m) == 0 {
                crate::vision_ring::global_efficiency().record_zero_token_tick();
                return Ok(vec![json!({
                    "type": "text",
                    "text": format!("Screenshot Stream Diff: no visual changes since seq={since_seq} (current seq={}). 0 image tokens sent.", meta.seq)
                })]);
            }
        }
    }
    if !images_enabled {
        let dirty = mask_opt.map(|m| crate::vision_ring::tile_mask_count(&m)).unwrap_or(256);
        return Ok(vec![json!({
            "type": "text",
            "text": format!("Screenshot Stream Diff (text-only mode): seq={}, dirty_tiles={dirty}/256", meta.seq)
        })]);
    }
    let encode_win = |bgra: &[u8], w: u32, h: u32, target_w: u32, quality: f32| -> Option<Vec<u8>> {
        crate::ui::encode_bgra_jpeg_bounded(bgra, w, h, target_w, 16, quality)
    };
    let (jpg, is_cropped, lx, ly, lw, lh, scale, dirty_tiles) =
        crate::vision_ring::build_stream_diff_image_with_encoder(
            arc.as_slice(),
            meta.width,
            meta.height,
            meta.origin_x,
            meta.origin_y,
            1.0,
            mask_opt,
            max_w,
            encode_win,
        )
        .ok_or("stream_diff: failed to encode diff JPEG")?;
    let kb = (jpg.len() as f64) / 1024.0;
    Ok(vec![
        json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(&jpg),
            "mimeType": "image/jpeg"
        }),
        json!({
            "type": "text",
            "text": format!(
                "Screenshot Stream Diff (Windows, seq={}, cursor={cursor_id}, {}): dirty_tiles={dirty_tiles}/256, region=({lx},{ly},{lw}x{lh}), scale={scale:.3}, size={kb:.1}KB",
                meta.seq,
                if is_cropped {
                    crate::vision_ring::global_efficiency().record_cropped_frame();
                    "dirty-crop"
                } else {
                    "full-frame"
                }
            )
        }),
    ])
}

fn click(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    // Support direct Click(text="Add to cart") with zero prior Snapshot calls!
    let mut a_eff = a.clone();
    if let Some(want_txt) = arg_str(a, "text").or_else(|| arg_str(a, "name")).filter(|s| !s.trim().is_empty()) {
        let want_l = want_txt.to_ascii_lowercase();
        let req_hwnd = arg_i64(a, "window_handle").or_else(|| arg_i64(a, "hwnd")).map(|h| h as isize);
        let mut found = ctx.label_names.iter().position(|n| n.to_ascii_lowercase().contains(&want_l));
        if found.is_none() {
            refresh_labels_for(ctx, req_hwnd);
            found = ctx.label_names.iter().position(|n| n.to_ascii_lowercase().contains(&want_l));
        }
        if let Some(idx) = found {
            a_eff["label"] = json!(idx as i64);
        } else {
            return Err(format!("No element matching text '{want_txt}' found ({} labels checked).", ctx.label_names.len()));
        }
    } else if let Some(l) = arg_i64(a, "label") {
        // Auto-recover if label cache was empty or out-of-range (fixes p-6qvldbip!)
        if ctx.labels.is_empty() || (l as usize) >= ctx.labels.len() {
            let req_hwnd = arg_i64(a, "window_handle").or_else(|| arg_i64(a, "hwnd")).map(|h| h as isize);
            refresh_labels_for(ctx, req_hwnd);
        }
    }
    let a = &a_eff;
    let (x, y) = resolve(ctx, a, "loc", "label")?;
    ov_event(ov, crate::overlay::ActionKind::Click, target_hwnd_for(ctx, a, Some((x, y))), Some((x, y)), "Clicking".into(), format!("Click ({x},{y})"));
    let button = arg_str(a, "button").unwrap_or_else(|| "left".into());
    if !matches!(button.as_str(), "left" | "right" | "middle") {
        return Err(format!("Invalid button '{button}'"));
    }
    let clicks = arg_i64(a, "clicks").unwrap_or(1).clamp(0, 20) as u32;
    let teach_annotate = arg_bool(a, "annotate", false);
    let teach_note = arg_str(a, "note").or_else(|| arg_str(a, "message")).unwrap_or_default();
    if clicks == 0 {
        if teach_annotate || !teach_note.trim().is_empty() {
            let note_str = if teach_note.trim().is_empty() {
                format!("Look here ({x}, {y})")
            } else {
                teach_note.trim().to_string()
            };
            let step = crate::overlay_draw::TeachStep {
                x: x.saturating_sub(24),
                y: y.saturating_sub(14),
                w: 48,
                h: 28,
                label: note_str.clone(),
                step_num: 1,
                total_steps: 1,
                target_ref: arg_i64(a, "label").map(|i| format!("#{i}")),
                anchor_pid: None,
                anchor_window_id: None,
                anchor_win_origin: None,
                anchor_snapshot_gen: None,
                anchor_ax_name: arg_str(a, "text").or_else(|| arg_str(a, "name")),
                anchor_state: "tracked".into(),
                expected_app: arg_str(a, "expected_app")
                    .or_else(crate::voice_intent::current_front_app_name),
                coach_hint: None,
            };
            let status = crate::overlay_draw::global_teach().start_steps(vec![step]);
            ov.notify_teach(status.current_step.clone());
            return Ok(format!(
                "Visual Teaching Mode active (step #{}): pointing at ({x},{y}) - \"{note_str}\" (cursor untouched).",
                status.current_index + 1
            ));
        }
        input::move_to(x, y);
        return Ok(format!("Moved the mouse pointer to ({x},{y})."));
    }
    let gate_label = arg_str(a, "text")
        .or_else(|| arg_str(a, "name"))
        .or_else(|| arg_i64(a, "label").and_then(|i| ctx.label_names.get(i as usize).cloned()))
        .unwrap_or_default();
    if let Some(reason) = crate::safety_gate::classify_ui_action(&gate_label) {
        crate::safety_gate::global_gate().check_blocking(
            "Click",
            &gate_label,
            reason,
            crate::interrupt::global(),
            |info| {
                if info.is_some() {
                    ov.add_tagged_annotation(
                        "safety_gate",
                        crate::overlay_draw::OverlayAnnotation::Rect {
                            x: x.saturating_sub(28),
                            y: y.saturating_sub(18),
                            w: 56,
                            h: 36,
                            color: (255, 88, 112),
                            label: format!("REVIEW: {}", gate_label.chars().take(32).collect::<String>()),
                        },
                    );
                } else {
                    ov.clear_annotations_by_tag("safety_gate");
                }
                ov.notify_safety_gate(info);
            },
        )?;
    }
    let before = click_state(ctx, x, y);
    let word = match clicks { 1 => "Single", 2 => "Double", _ => "Triple" };
    if bg {
        if button == "left" && clicks == 1 {
            if let Some(el) = label_el(ctx, a) {
                if let Ok(how) = ctx.uia.background_el(&el, &uia::BgAct::Click) {
                    let ch = click_changes(ctx, &before, x, y);
                    return Ok(format!("Single left clicked at ({x},{y}) in the background ({how} by label; mouse and focus untouched).\n{ch}"));
                }
            }
        }
        if let Some((title, doc_rect)) = cdp_target_at(ctx, x, y) {
            if let Ok(how) = crate::cdp::click(&title, doc_rect, x, y, &button, clicks) {
                let ch = click_changes(ctx, &before, x, y);
                return Ok(format!("{word} {button} clicked at ({x},{y}) in the background ({how}; mouse and focus untouched).\n{ch}"));
            }
        }
        if button == "left" && clicks == 1 {
            if let Ok(how) = ctx.uia.background(x, y, &uia::BgAct::Click) {
                let ch = click_changes(ctx, &before, x, y);
                return Ok(format!("Single left clicked at ({x},{y}) in the background ({how}; mouse and focus untouched).\n{ch}"));
            }
        }
    }
    let tgt = target_hwnd_for(ctx, a, Some((x, y)));
    if bg {
        if let Ok(how) = post_bg_click(tgt, x, y, &button, clicks) {
            let ch = click_changes(ctx, &before, x, y);
            return Ok(format!("{word} {button} clicked at ({x},{y}) in the background ({how}; mouse and focus untouched).\n{ch}"));
        }
        if let Some(reason) = refuse_focus_steal(a, tgt) {
            return Err(reason);
        }
    }
    input::click(x, y, &button, clicks);
    let ch = click_changes(ctx, &before, x, y);
    let fb = if bg { " (fell back to real input because no background UIA/CDP/PostMessage pattern matched)" } else { "" };
    Ok(format!("{word} {button} clicked at ({x},{y}){fb}.\n{ch}"))
}

fn is_chromium_fg() -> bool {
    desktop::foreground().map(|h| desktop::class_name(HWND(h as *mut _)).starts_with("Chrome_WidgetWin")).unwrap_or(false)
}

/// Types into the field at (x, y), reads it back and retries once (slower) if it did not stick.
fn type_into(ctx: &mut Ctx, (x, y): (i32, i32), text: &str, clear: bool, caret: &str, enter: bool, bg: bool, el: Option<El>, target_hwnd: Option<isize>, strict_bg: bool) -> R<String> {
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
    if bg {
        let act = uia::BgAct::SetText { text, clear, at_start: caret == "start", press_enter: enter };
        let mut res: Result<String, String> = Err("no background route".into());
        if let Some(e) = &el {
            res = ctx.uia.background_el(e, &act).map(|h| format!("{h} by label"));
        }
        if res.is_err() {
            if let Some((title, doc_rect)) = cdp_target_at(ctx, x, y) {
                res = crate::cdp::type_text(&title, doc_rect, x, y, text, clear, caret, enter);
            }
        }
        if res.is_err() {
            res = ctx.uia.background(x, y, &act);
        }
        if res.is_err() && !clear {
            if let Ok(how) = post_bg_type(target_hwnd, x, y, text, enter) {
                res = Ok(how.to_string());
            }
        }
        match res {
            Ok(how) => {
                std::thread::sleep(Duration::from_millis(80));
                let f = read(ctx);
                // After Enter the form may have submitted/cleared the field: never retype in that case.
                if enter || f.as_ref().map(|f| exp.ok_field(f)).unwrap_or(true) {
                    let (line, _) = readback_line(f.as_ref(), &exp);
                    return Ok(format!("{line}\n(typed in the background with {how}; keyboard and focus untouched)"));
                }
                dirty = true;
                notes.push(format!("background {how} did not stick (field showed {:?})", f.map(|f| f.value).unwrap_or_default()));
            }
            Err(e) => notes.push(format!("fell back to real input because no background ValuePattern/WM_SETTEXT/CDP target matched ({e})")),
        }
    }
    if strict_bg || crate::presence::is_quiet_mode() {
        return Err("Strict background / Quiet Mode guard: background typing did not match; refusing hardware keyboard fallback.".into());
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

fn type_tool(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let text = arg_str(a, "text").ok_or("text is required")?;
    let p = resolve(ctx, a, "loc", "label")?;
    let preview: String = text.chars().take(24).collect();
    ov_event(ov, crate::overlay::ActionKind::Type, target_hwnd_for(ctx, a, Some(p)), Some(p), format!("Typing '{preview}'"), "Typing text".into());
    let caret = arg_str(a, "caret_position").unwrap_or_else(|| "idle".into());
    let el = label_el(ctx, a);
    let th = target_hwnd_for(ctx, a, Some(p));
    type_into(ctx, p, &text, arg_bool(a, "clear", false), &caret, arg_bool(a, "press_enter", false), bg, el, th, arg_bool(a, "strict_background", false))
}

fn scroll(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let at = if a.get("loc").map(|v| !v.is_null()).unwrap_or(false) || arg_i64(a, "label").is_some() {
        Some(resolve(ctx, a, "loc", "label")?)
    } else {
        None
    };
    let ty = arg_str(a, "type").unwrap_or_else(|| "vertical".into());
    let dir = arg_str(a, "direction").unwrap_or_else(|| "down".into());
    let n = arg_i64(a, "wheel_times").unwrap_or(1).max(1) as i32;
    ov.notify(crate::overlay::OverlayEvent {
        kind: crate::overlay::ActionKind::Scroll,
        target_hwnd: target_hwnd_for(ctx, a, at),
        point: at,
        caption: format!("Scrolling {dir}"),
        step: format!("Scroll {dir}"),
        next_step: None,
        highlight_rect: None,
        theme_override: None,
    });
    let (horiz, amt) = match (ty.as_str(), dir.as_str()) {
        ("vertical", "up") => (false, n),
        ("vertical", "down") => (false, -n),
        ("horizontal", "left") => (true, -n),
        ("horizontal", "right") => (true, n),
        _ => return Err(format!("Invalid direction '{dir}' for {ty} scroll")),
    };
    if let (true, Some((x, y))) = (bg, at) {
        if let Some(el) = label_el(ctx, a) {
            if let Ok(how) = ctx.uia.background_el(&el, &uia::BgAct::Scroll { horiz, amount: amt }) {
                return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y}) in the background ({how} by label; mouse untouched)."));
            }
        }
        if let Some((title, doc_rect)) = cdp_target_at(ctx, x, y) {
            if let Ok(how) = crate::cdp::scroll(&title, doc_rect, x, y, horiz, amt) {
                return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y}) in the background ({how}; mouse untouched)."));
            }
        }
        if let Ok(how) = ctx.uia.background(x, y, &uia::BgAct::Scroll { horiz, amount: amt }) {
            return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y}) in the background ({how}; mouse untouched)."));
        }
    }
    if bg {
        let (sx, sy) = at.unwrap_or_else(desktop::cursor);
        let tgt = target_hwnd_for(ctx, a, at);
        if let Ok(how) = post_bg_scroll(tgt, sx, sy, horiz, amt) {
            return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({sx},{sy}) in the background ({how}; mouse and focus untouched)."));
        }
        if let Some(reason) = refuse_focus_steal(a, tgt) {
            return Err(reason);
        }
    }
    if let Some((x, y)) = at {
        input::move_to(x, y);
    }
    input::scroll(horiz, amt);
    let (x, y) = at.unwrap_or_else(desktop::cursor);
    if bg {
        return Ok(format!("Scrolled {ty} {dir} by {n} wheel times at ({x},{y}) (fell back to real input because no background ScrollPattern/CDP/PostMessage target matched)."));
    }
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

fn shortcut_tool(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let s = arg_str(a, "shortcut").ok_or("shortcut is required")?;
    ov_event(ov, crate::overlay::ActionKind::Shortcut, target_hwnd_for(ctx, a, None), None, format!("Pressing {s}"), format!("Shortcut {s}"));
    if bg {
        let mut reason = "no target window_handle or label specified".to_string();
        if let Some(el) = label_el(ctx, a) {
            if let Ok(hwnd) = unsafe { el.CurrentNativeWindowHandle() } {
                if !hwnd.is_invalid() {
                    match uia::post_shortcut_hwnd(hwnd, &s) {
                        Ok(how) => return Ok(format!("Pressed {s} in the background via {how} (by label; keyboard and focus untouched).")),
                        Err(e) => reason = e,
                    }
                }
            }
        }
        if let Some(hval) = arg_i64(a, "window_handle").or_else(|| arg_i64(a, "hwnd")) {
            let hw = HWND(hval as *mut _);
            let title = desktop::window_text(hw);
            if !title.is_empty() {
                if let Ok(how) = crate::cdp::shortcut(&title, &s) {
                    return Ok(format!("Pressed {s} in the background via {how} (keyboard and focus untouched)."));
                }
            }
            match uia::post_shortcut_hwnd(hw, &s) {
                Ok(how) => return Ok(format!("Pressed {s} in the background via {how} (keyboard and focus untouched).")),
                Err(e) => reason = e,
            }
        }
        input::shortcut(&s)?;
        return Ok(format!("Pressed {s} (fell back to real input because {reason})."));
    }
    input::shortcut(&s)?;
    Ok(format!("Pressed {s}."))
}

fn multi_select(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let ctrl = arg_bool(a, "press_ctrl", true);
    let mut pts: Vec<((i32, i32), Option<El>)> = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let i = v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).ok_or("labels must be integers")?;
            let pt = *ctx.labels.get(i as usize).ok_or_else(|| format!("Stale or out-of-range label {i} ({} labels cached); call Snapshot to refresh element IDs", ctx.labels.len()))?;
            pts.push((pt, ctx.label_els.get(i as usize).and_then(|e| e.clone())));
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            pts.push((parse_point(Some(&v)).ok_or("each loc must be [x, y]")?, None));
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    let mut lines = Vec::new();
    for ((x, y), el) in &pts {
        ov_event(ov, crate::overlay::ActionKind::Click, target_hwnd_for(ctx, a, Some((*x, *y))), Some((*x, *y)), "Selecting item".into(), format!("MultiSelect ({x},{y})"));
        if bg {
            let act = if ctrl { uia::BgAct::AddSelect } else { uia::BgAct::Click };
            let bg_res = if let Some(e) = el {
                ctx.uia.background_el(e, &act).or_else(|_| ctx.uia.background_el(e, &uia::BgAct::Click))
            } else {
                ctx.uia.background(*x, *y, &act).or_else(|_| ctx.uia.background(*x, *y, &uia::BgAct::Click))
            };
            if let Ok(how) = bg_res {
                lines.push(format!("({x},{y}) [background via {how}]"));
                continue;
            }
        }
        input::click_with_modifier(*x, *y, if ctrl { Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL) } else { None });
        std::thread::sleep(Duration::from_millis(15));
        lines.push(if bg { format!("({x},{y}) [fell back to real input because no background UIA pattern matched]") } else { format!("({x},{y})") });
    }
    Ok(format!("Multi-selected elements at:\n{}", lines.join("\n")))
}

fn multi_edit(ctx: &mut Ctx, a: &Value, bg: bool, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let mut items: Vec<((i32, i32), Option<El>, String)> = Vec::new();
    if let Some(l) = parse_list(a.get("labels")) {
        for v in l {
            let arr = v.as_array().ok_or("labels must be [[label, text], ...]")?;
            let i = arr.first().and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).ok_or("bad label")?;
            let text = arr.get(1).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            let pt = *ctx.labels.get(i as usize).ok_or_else(|| format!("Stale or out-of-range label {i} ({} labels cached); call Snapshot to refresh element IDs", ctx.labels.len()))?;
            items.push((pt, ctx.label_els.get(i as usize).and_then(|e| e.clone()), text));
        }
    } else if let Some(l) = parse_list(a.get("locs")) {
        for v in l {
            let arr = v.as_array().ok_or("locs must be [[x, y, text], ...]")?;
            let x = arr.first().and_then(|x| x.as_f64()).ok_or("bad x")? as i32;
            let y = arr.get(1).and_then(|x| x.as_f64()).ok_or("bad y")? as i32;
            let text = arr.get(2).map(|t| t.as_str().map(|s| s.to_string()).unwrap_or_else(|| t.to_string())).unwrap_or_default();
            items.push(((x, y), None, text));
        }
    } else {
        return Err("Either locs or labels must be provided.".into());
    }
    let mut out = Vec::new();
    let mut warn = 0;
    for (i, (p, el, t)) in items.iter().enumerate() {
        let preview: String = t.chars().take(20).collect();
        ov_event(ov, crate::overlay::ActionKind::Type, target_hwnd_for(ctx, a, Some(*p)), Some(*p), format!("Typing '{preview}'"), "MultiEdit".into());
        let th = target_hwnd_for(ctx, a, Some(*p));
        let r = type_into(ctx, *p, t, true, "idle", false, bg, el.clone(), th, arg_bool(a, "strict_background", false)).unwrap_or_else(|e| format!("WARNING: nothing typed: {e}"));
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
    if cond == "visual_change" {
        let roi = a.get("region").and_then(|v| v.as_array()).and_then(|arr| {
            if arr.len() >= 4 {
                Some([
                    arr[0].as_i64()? as i32,
                    arr[1].as_i64()? as i32,
                    arr[2].as_i64()? as i32,
                    arr[3].as_i64()? as i32,
                ])
            } else {
                None
            }
        });
        let timeout_ms = arg_i64(a, "timeout_ms")
            .map(|v| v.clamp(50, 60_000) as u64)
            .unwrap_or_else(|| (arg_f64(a, "timeout").unwrap_or(10.0) * 1000.0).clamp(50.0, 60_000.0) as u64);
        let min_dirty = arg_i64(a, "min_dirty_tiles").unwrap_or(1).clamp(1, 256) as u32;
        let ring = crate::vision_ring::global_ring();
        let since_seq = ring.latest_meta().map(|m| m.seq).unwrap_or(0);
        let t0 = Instant::now();
        return match ring.wait_for_change(since_seq, roi, min_dirty, timeout_ms).await {
            Some((seq, dirty, bbox)) => Ok(format!(
                "Condition 'visual_change' satisfied in {}ms (seq={seq}, dirty={dirty}/256, bbox={bbox:?}).",
                t0.elapsed().as_millis()
            )),
            None => Err(format!("Timed out after {timeout_ms}ms waiting for 'visual_change'")),
        };
    }
    let text = arg_str(a, "text");
    let wname = arg_str(a, "window_name");
    let timeout = arg_f64(a, "timeout").unwrap_or(10.0).clamp(0.0, 300.0);
    let timeout_dur = Duration::from_secs_f64(timeout);
    let mut poll = AdaptivePoll::from_interval_secs(arg_f64(a, "interval"));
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
        let elapsed = start.elapsed();
        if elapsed >= timeout_dur {
            return Err(format!("Timed out after {timeout}s waiting for condition '{cond}'"));
        }
        tokio::time::sleep(poll.next_delay(timeout_dur.saturating_sub(elapsed))).await;
    }
}

fn check_condition(ctx: &mut Ctx, cond: &str, text: Option<&str>, wname: Option<&str>, use_dom: bool) -> R<bool> {
    match cond {
        "active_window" => {
            let n = wname.or(text).ok_or("window_name is required for active_window")?;
            // Lightweight Win32 foreground title check (zero EnumWindows / zero UIA tree walk).
            let Some(fg) = desktop::foreground() else { return Ok(false) };
            let title = desktop::window_text(HWND(fg as *mut _));
            Ok(!title.is_empty() && fuzzy_score(&title, n) >= 600)
        }
        "focused_element" => {
            let n = text.ok_or("text is required for focused_element")?.to_lowercase();
            // Lightweight foreground window pre-check when window_name is specified (zero UIA tree walk).
            if let Some(nm) = wname {
                let Some(fg) = desktop::foreground() else { return Ok(false) };
                let title = desktop::window_text(HWND(fg as *mut _));
                if title.is_empty() || fuzzy_score(&title, nm) < 600 {
                    return Ok(false);
                }
            }
            Ok(ctx.uia.focused_name().map(|(name, _)| name.to_lowercase().contains(&n)).unwrap_or(false))
        }
        _ => {
            let n = text.ok_or("text is required for this condition")?;
            let needle_l = n.to_lowercase();
            // Fast path when targeting the focused window: check foreground title metadata before EnumWindows/UIA.
            let fg = desktop::foreground();
            if wname.is_none() && !use_dom && matches!(cond, "text_exists" | "element_exists") {
                if let Some(h) = fg {
                    let title = desktop::window_text(HWND(h as *mut _));
                    if !title.is_empty() && title.to_lowercase().contains(&needle_l) {
                        return Ok(true);
                    }
                }
            }
            let wins = desktop::windows();
            let target: Option<Win> = match wname {
                Some(nm) => desktop::find_window(&wins, nm),
                None => wins.iter().find(|w| Some(w.hwnd) == fg).cloned(),
            };
            let Some(w) = target else { return Ok(false) };
            // Fast path: check lightweight window title metadata before walking the full UIA tree.
            if !use_dom && matches!(cond, "text_exists" | "element_exists") && w.title.to_lowercase().contains(&needle_l) {
                return Ok(true);
            }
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
                    Ok(s.to_lowercase().contains(&needle_l))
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
                            let _ = ShowWindow(w.h(), SW_SHOWNOACTIVATE);
                        }
                        let mut r = RECT::default();
                        let _ = GetWindowRect(w.h(), &mut r);
                        let prev_rect = [r.left, r.top, r.right - r.left, r.bottom - r.top];
                        let (x, y) = loc.unwrap_or((r.left, r.top));
                        let (cx, cy) = size.unwrap_or((r.right - r.left, r.bottom - r.top));
                        SetWindowPos(w.h(), None, x, y, cx, cy, SWP_NOZORDER | SWP_NOACTIVATE).map_err(|e| e.to_string())?;
                        crate::action_journal::global_journal().record(
                            "App.resize",
                            &w.name,
                            crate::action_journal::ReversibleOp::WindowMove {
                                hwnd_or_id: w.hwnd as i64,
                                prev_rect,
                                title: Some(w.title.clone()),
                            },
                        );
                        Ok(format!("{} resized to {}x{} at ({},{}) (background via SetWindowPos SWP_NOACTIVATE).", w.title, cx, cy, x, y))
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

async fn notification(a: &Value, ov: &crate::overlay::OverlayHandle) -> R<String> {
    let action = arg_str(a, "action").unwrap_or_default().to_ascii_lowercase();
    if action == "clear_card" {
        ov.notify_hud_card(None);
        return Ok("HUD card dismissed.".into());
    }
    if action == "clear_annotations" {
        ov.clear_annotations();
        return Ok("Overlay annotations cleared.".into());
    }
    let _duck_msg_len = arg_str(a, "message").map(|m| m.len() as u64).unwrap_or(0);
    if action.is_empty() || action == "toast" || action == "notify" {
        crate::voice::global_voice().voice_speaking_duck((400u64.saturating_add(_duck_msg_len.saturating_mul(18))).clamp(300, 5000));
    }
    if action == "annotate" {
        let shape = arg_str(a, "shape").unwrap_or_else(|| "callout".into()).to_ascii_lowercase();
        let x = a.get("x").and_then(|v| v.as_i64()).unwrap_or(100) as i32;
        let y = a.get("y").and_then(|v| v.as_i64()).unwrap_or(100) as i32;
        let w = a.get("w").and_then(|v| v.as_i64()).unwrap_or(120) as i32;
        let h = a.get("h").and_then(|v| v.as_i64()).unwrap_or(60) as i32;
        let x2 = a.get("x2").and_then(|v| v.as_i64()).unwrap_or((x + 100) as i64) as i32;
        let y2 = a.get("y2").and_then(|v| v.as_i64()).unwrap_or(y as i64) as i32;
        let r = a.get("radius").and_then(|v| v.as_i64()).unwrap_or(28) as i32;
        let label = arg_str(a, "label").or_else(|| arg_str(a, "message")).or_else(|| arg_str(a, "title")).unwrap_or_default();
        let color = arg_str(a, "color")
            .or_else(|| arg_str(a, "accent"))
            .as_deref()
            .and_then(crate::overlay_draw::parse_color_rgb)
            .unwrap_or((80, 230, 175));
        let ann = match shape.as_str() {
            "circle" => crate::overlay_draw::OverlayAnnotation::Circle { cx: x, cy: y, r, color, label },
            "arrow" => crate::overlay_draw::OverlayAnnotation::Arrow { x1: x, y1: y, x2, y2, color, label },
            "rect" => crate::overlay_draw::OverlayAnnotation::Rect { x, y, w, h, color, label },
            _ => crate::overlay_draw::OverlayAnnotation::Callout { x, y, label, color },
        };
        ov.add_annotation(ann);
        return Ok(format!("Vector annotation displayed: shape={shape} at ({x},{y})."));
    }
    let title = arg_str(a, "title").ok_or("title is required")?;
    let msg = arg_str(a, "message").ok_or("message is required")?;
    if action == "card" {
        let anchor = a.get("anchor").and_then(|v| v.as_array()).and_then(|arr| {
            Some((arr.first()?.as_i64()? as i32, arr.get(1)?.as_i64()? as i32))
        });
        let accent = arg_str(a, "accent");
        let bg_color = arg_str(a, "bg_color");
        let text_color = arg_str(a, "text_color");
        let ttl_ms = arg_i64(a, "ttl_ms").unwrap_or(6000).clamp(1000, 60000) as u64;
        ov.notify_hud_card(Some(crate::overlay_draw::HudCardSpec {
            title: title.clone(),
            body: msg.clone(),
            anchor,
            accent,
            ttl_ms,
            bg_color,
            text_color,
        }));
        return Ok(format!("HUD card displayed: \"{title}\" ({ttl_ms}ms, click-through)."));
    }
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
    crate::scrape::fetch_url(&url, a).await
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


// ---------------------------------------------------------------- Look (multimodal, free on-device first)

async fn look_tool(st: &Arc<AppState>, a: &Value) -> R<String> {
    let question = arg_str(a, "question").ok_or("question is required")?;
    let engine = arg_str(a, "engine").unwrap_or_else(|| "auto".into()).to_ascii_lowercase();
    let use_gemini = match engine.as_str() {
        "gemini" => {
            if st.cfg.gemini_api_key.is_none() {
                return Err("engine='gemini' requested but [rust] gemini_api_key is not configured in ~/.windows-mcp/config.toml (free-tier keys are available at aistudio.google.com/apikey). Omit engine or use engine='on-device' for free local analysis.".into());
            }
            true
        }
        "on-device" | "local" => false,
        _ => st.cfg.gemini_api_key.is_some(),
    };

    // 1) Local file source
    if let Some(file_arg) = arg_str(a, "file") {
        let path = resolve_path(&file_arg);
        let bytes = std::fs::read(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let mime = crate::look::mime_from_path(&path);
        if use_gemini {
            if let Some(key) = st.cfg.gemini_api_key.as_deref() {
                return crate::look::call_gemini_api(key, &st.cfg.gemini_model, &st.cfg.dir, st.cfg.look_daily_cap, &question, mime, &bytes).await;
            }
        }
        if mime.starts_with("audio/") {
            if mime == "audio/wav" {
                let pstr = path.to_string_lossy().to_string();
                let script = "Add-Type -AssemblyName System.Speech; $r = New-Object System.Speech.Recognition.SpeechRecognitionEngine; $r.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); $r.SetInputToWaveFile($env:WMCP_WAV); $out = @(); while ($true) { $res = $r.Recognize(); if (-not $res) { break }; $out += $res.Text }; $out -join ' '";
                let (txt, _) = powershell(script, 30.0, &[("WMCP_WAV", pstr)]).await?;
                let transcript = if txt.trim().is_empty() { "(no speech detected)".to_string() } else { txt.trim().to_string() };
                return Ok(format!("Engine: on-device (Windows System.Speech local transcription)\nQuestion: {question}\nFile: {} ({} bytes)\nTranscript: {transcript}", path.display(), bytes.len()));
            }
            return Ok(format!("Engine: on-device\nFile: {} ({mime}, {} bytes). Local Windows speech recognition supports WAV directly; configure [rust] gemini_api_key for compressed audio.", path.display(), bytes.len()));
        }
        if mime.starts_with("image/") {
            let q2 = question.clone();
            return st.worker.run(move |ctx| {
                let frame = crate::look::decode_image_bytes(&bytes)?;
                Ok(crate::look::analyze_frame_local(&frame, &ctx.ocr, &q2))
            }).await;
        }
        return Err(format!("Unsupported local file type '{mime}' for on-device Look (images and WAV audio are supported locally; configure gemini_api_key for PDF/video)."));
    }

    // 2) URL source
    if let Some(url_str) = arg_str(a, "url") {
        let u = url::Url::parse(&url_str).map_err(|e| format!("Invalid URL: {e}"))?;
        if !matches!(u.scheme(), "http" | "https") {
            return Err("Only http(s) URLs are supported".into());
        }
        let out = tokio::process::Command::new("curl.exe")
            .args(["-sSL", "--max-time", "25", "--max-filesize", "15000000", "--", u.as_str()])
            .creation_flags(0x0800_0000)
            .output()
            .await
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("Failed to download URL: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let bytes = out.stdout;
        if use_gemini {
            if let Some(key) = st.cfg.gemini_api_key.as_deref() {
                return crate::look::call_gemini_api(key, &st.cfg.gemini_model, &st.cfg.dir, st.cfg.look_daily_cap, &question, "image/jpeg", &bytes).await;
            }
        }
        let q2 = question.clone();
        return st.worker.run(move |ctx| {
            let frame = crate::look::decode_image_bytes(&bytes)?;
            Ok(crate::look::analyze_frame_local(&frame, &ctx.ocr, &q2))
        }).await;
    }

    // 3) Screen recording keyframes (record_seconds)
    if let Some(secs) = arg_f64(a, "record_seconds") {
        let n = (secs.round() as usize).clamp(1, 60).min(12);
        let interval = (secs / n as f64).max(0.25);
        let mut summaries = Vec::new();
        for i in 0..n {
            let q2 = format!("{question} (keyframe {}/{n})", i + 1);
            let s = st.worker.run(move |ctx| -> R<String> {
                let ds = desktop::displays();
                let r = RECT {
                    left: ds.iter().map(|d| d.left).min().unwrap_or(0),
                    top: ds.iter().map(|d| d.top).min().unwrap_or(0),
                    right: ds.iter().map(|d| d.right).max().unwrap_or(1920),
                    bottom: ds.iter().map(|d| d.bottom).max().unwrap_or(1080),
                };
                let f = ctx.cap.capture(r);
                let lines = ctx.ocr.recognize(&f).unwrap_or_default();
                let sample: Vec<String> = lines.iter().take(12).map(|l| format!("({},{}) \"{}\"", l.cx, l.cy, l.text)).collect();
                Ok(format!("Keyframe {} ({}x{}, {} OCR lines): {}", i + 1, f.w, f.h, lines.len(), sample.join(" | ")))
            }).await?;
            summaries.push(s);
            if i + 1 < n {
                tokio::time::sleep(Duration::from_secs_f64(interval)).await;
            }
            let _ = q2;
        }
        return Ok(format!("Engine: on-device (screen keyframe capture + OCR)\nQuestion: {question}\n{}", summaries.join("\n")));
    }

    // 4) Screen / Window / Region capture
    let region_arg = a.get("region").and_then(|v| v.as_array()).and_then(|arr| {
        if arr.len() >= 4 {
            let x = arr[0].as_i64()? as i32;
            let y = arr[1].as_i64()? as i32;
            let w = arr[2].as_i64()? as i32;
            let h = arr[3].as_i64()? as i32;
            Some(RECT { left: x, top: y, right: x + w.max(1), bottom: y + h.max(1) })
        } else { None }
    });
    let win_arg = a.get("window").cloned();
    let max_w = st.cfg.max_image_width;
    let jpg_q = st.cfg.jpeg_quality;
    let q_clone = question.clone();

    let (local_report, jpg_bytes) = st.worker.run(move |ctx| -> R<(String, Vec<u8>)> {
        let rect = if let Some(r) = region_arg {
            r
        } else if let Some(wv) = win_arg {
            let hw = if let Some(h) = wv.as_i64() {
                HWND(h as *mut _)
            } else if let Some(s) = wv.as_str() {
                if let Ok(h) = s.trim().parse::<isize>() {
                    HWND(h as *mut _)
                } else {
                    desktop::find_window(&desktop::windows(), s).ok_or_else(|| format!("Window '{s}' not found"))?.h()
                }
            } else {
                return Err("window must be a title or handle".into());
            };
            desktop::frame_rect(hw)
        } else {
            let ds = desktop::displays();
            RECT {
                left: ds.iter().map(|d| d.left).min().unwrap_or(0),
                top: ds.iter().map(|d| d.top).min().unwrap_or(0),
                right: ds.iter().map(|d| d.right).max().unwrap_or(1920),
                bottom: ds.iter().map(|d| d.bottom).max().unwrap_or(1080),
            }
        };
        let frame = ctx.cap.capture(rect);
        let report = crate::look::analyze_frame_local(&frame, &ctx.ocr, &q_clone);
        let (px, w, h) = capture::downscale(&frame, max_w);
        let jpg = capture::encode_jpeg(&px, w, h, jpg_q);
        Ok((report, jpg))
    }).await?;

    if use_gemini {
        if let Some(key) = st.cfg.gemini_api_key.as_deref() {
            return crate::look::call_gemini_api(key, &st.cfg.gemini_model, &st.cfg.dir, st.cfg.look_daily_cap, &question, "image/jpeg", &jpg_bytes).await;
        }
    }
    Ok(local_report)
}
