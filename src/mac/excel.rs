//! Excel's name box exposes AXValue even when the sheet still owns the keyboard.
//! Commit through the temporary editor and require a second, independent AX witness.
use super::ax::{self, El};
use crate::tools::R;
use std::time::{Duration, Instant};

pub fn wait<T>(ms: u64, mut f: impl FnMut() -> Option<T>) -> R<T> {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        crate::interrupt::check_interrupt()?;
        crate::pilot::availability::require_desktop()?;
        if let Some(v) = f() {
            return Ok(v);
        }
        if Instant::now() >= deadline {
            return Err("target did not reach the requested state".into());
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

pub fn name_box(el: &El) -> bool {
    el.role() == "AXComboBox"
        && ["AXTitle", "AXDescription"].into_iter().any(|k| {
            el.str_attr(k)
                .is_some_and(|v| v.eq_ignore_ascii_case("name box"))
        })
}

fn cell(raw: &str) -> Option<(String, u32)> {
    let t = raw.trim().replace('$', "").to_ascii_uppercase();
    let first = t.find(|c: char| c.is_ascii_digit()).unwrap_or(t.len());
    let (col, n) = t.split_at(first);
    if col.len() > 3
        || !col.bytes().all(|b| b.is_ascii_uppercase())
        || !n.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let x = col
        .bytes()
        .fold(0u32, |a, b| a * 26 + u32::from(b - b'A' + 1));
    let y = if n.is_empty() { 0 } else { n.parse().ok()? };
    if x > 16384 || y > 1048576 || (y == 0 && !n.is_empty()) || (x == 0 && y == 0) {
        return None;
    }
    Some((col.into(), y))
}

fn anchor(text: &str) -> Option<(String, u32)> {
    if text.len() > 255 {
        return None;
    }
    let mut last = None;
    for area in text.split(',') {
        let mut parts = area.split(':');
        let (col, row) = cell(parts.next()?)?;
        if let Some(end) = parts.next() {
            let (endcol, endrow) = cell(end)?;
            if (endcol.is_empty() != col.is_empty())
                || (endrow == 0) != (row == 0)
                || parts.next().is_some()
            {
                return None;
            }
        } else if col.is_empty() || row == 0 {
            return None;
        }
        last = Some((if col.is_empty() { "A".into() } else { col }, row.max(1)));
    }
    last
}

pub fn editor_matches(field: &El, focused: &El) -> bool {
    if field.pid() <= 0 || field.pid() != focused.pid() {
        return false;
    }
    if field.same(focused)
        || ax::ancestors(focused.clone(), 3)
            .iter()
            .any(|a| a.same(field))
    {
        return true;
    }
    // Office uses a transient sibling editor. Require containment and the same window.
    field.role() == "AXComboBox"
        && focused.role() == "AXTextField"
        && field
            .frame()
            .zip(focused.frame())
            .is_some_and(|(a, b)| !b.empty() && a.contains_rect(&b))
        && field
            .el_attr("AXWindow")
            .zip(focused.el_attr("AXWindow"))
            .is_some_and(|(a, b)| a.same(&b))
}

pub fn focus_editor(f: &El) -> R<()> {
    let app = El::app(f.pid());
    let matches = || {
        app.el_attr("AXFocusedUIElement")
            .filter(|g| editor_matches(f, g))
    };
    if matches().is_none() {
        f.set_bool("AXFocused", true)?;
        wait(170, matches).map_err(|_| "focus mismatch: no keystroke sent")?;
    }
    Ok(())
}

pub fn select(field: &El, text: &str) -> R<String> {
    let t0 = Instant::now();
    let (col, row) =
        anchor(text).ok_or("Use valid A1 areas, at most 255 bytes, in Excel's Name Box")?;
    let expected = format!("{col}{row}");
    let app = El::app(field.pid());
    let window = field
        .el_attr("AXWindow")
        .ok_or("Name Box lost its window")?;
    let owns = || {
        app.el_attr("AXFocusedWindow")
            .is_some_and(|w| w.same(&window))
    };
    if !owns() {
        return Err("Excel switched workbooks before selection".into());
    }
    let formula = window
        .els_attr("AXChildren")
        .into_iter()
        .find(|e| {
            e.role() == "AXTextArea"
                && ["AXDescription", "AXTitle"]
                    .iter()
                    .any(|k| e.str_attr(k).is_some_and(|s| s.starts_with("Formula Bar")))
        })
        .ok_or("Excel Formula Bar not available to verify the active cell")?;
    let witness = format!("Formula Bar. {col},{row}");
    focus_editor(field)?;
    field.set_str("AXValue", text)?;
    if !owns()
        || field.str_attr("AXValue").as_deref() != Some(text)
        || !app
            .el_attr("AXFocusedUIElement")
            .is_some_and(|g| editor_matches(field, &g))
    {
        return Err("Excel editor or target changed. No Return sent.".into());
    }
    crate::interrupt::check_interrupt()?;
    crate::pilot::availability::require_desktop()?;
    let _ = field.perform("AXConfirm");
    wait(320, ||{
        let confirmed=field.str_attr("AXValue").is_some_and(|v|v.eq_ignore_ascii_case(&expected))
            && ["AXDescription","AXTitle"].iter().any(|k|formula.str_attr(k).is_some_and(|s|s.trim()==witness))
            && app.el_attr("AXFocusedUIElement").is_some_and(|g|!editor_matches(field,&g))
            && owns();
        confirmed.then_some(())
    }).map_err(|_|format!("[FAILED: no_effect] Excel did not confirm {expected} in the Formula Bar. Check selection before retrying."))?;
    Ok(format!("Excel Name Box committed {text}. Active cell {expected} [verified: editor closed + Formula Bar {}ms]",t0.elapsed().as_millis()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excel_selection_anchor() {
        for (s, c, r) in [
            ("$D$4:F8", "D", 4),
            ("D4:F8,M12:N13", "M", 12),
            ("a:af", "A", 1),
            ("7:9", "A", 7),
            ("XFD1048576", "XFD", 1048576),
        ] {
            assert_eq!(anchor(s), Some((c.into(), r)));
        }
        for s in [
            "", "A", "XFE1", "A0", "A1048577", "A1,", "A1:2", "=1+2", "A1:Z1:Z1", "A1\nB2", "1",
            "Sheet!A1",
        ] {
            assert!(anchor(s).is_none(), "{s}");
        }
    }
}

use super::{ffi, input, sys};
use crate::grid::Grid;

use std::ffi::{c_char, CString};
use std::path::Path;

extern "C" {
    fn pilot_excel_ready(pid: i32) -> i32;
    fn pilot_excel_pid() -> i32;
    fn pilot_excel_grid(
        pid: i32,
        title: *const c_char,
        addr: *const c_char,
        op: i32,
        rgb: i32,
        path: *const c_char,
    ) -> i32;
}
pub fn pid() -> i32 {
    unsafe { pilot_excel_pid() }
}
fn focused(app: &El) -> Option<El> {
    app.el_attr("AXFocusedWindow")
}
struct Frame {
    bytes: crate::vision_ring::AlignedBgra,
    w: usize,
    h: usize,
}
impl Frame {
    fn grab(w: &El) -> R<Self> {
        crate::interrupt::check_interrupt()?;
        crate::pilot::availability::require_desktop()?;
        let rect = w.frame().ok_or("window closed")?;
        let (bytes, width, height, _) = ffi::capture_window_bgra_in_memory(
            w.window_id().ok_or("missing window id")?,
            rect.w() as usize,
            rect.h() as usize,
        )
        .ok_or("no window capture")?;
        Ok(Self {
            bytes,
            w: width as usize,
            h: height as usize,
        })
    }
    fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.w + x) * 4;
        [self.bytes[i + 2], self.bytes[i + 1], self.bytes[i]]
    }
    fn origin(&self, g: &Grid) -> R<(usize, usize)> {
        let (width, height) = (g.width * 16, g.height * 16);
        if self.w < width + 25 || self.h < height + 150 {
            return Err("window too small for grid verification".into());
        }
        // SCK downsamples the Retina surface. Ignore filter fringes and the
        // selected A1 border, and compare the interior to the requested RGB.
        let color = u32::from_str_radix(&g.colors[&g.background], 16)
            .unwrap()
            .to_be_bytes();
        let matches = |x, y| {
            self.rgb(x, y)
                .iter()
                .zip(&color[1..])
                .all(|(a, b)| a.abs_diff(*b) <= 3)
        };
        for top in 145..=(self.h - height - 1).min(345) {
            let x = if width > 140 { 120 } else { 46 };
            if !matches(x, top + 5)
                || matches(x, top.saturating_sub(4))
                || !matches(x, top + height - 6)
            {
                continue;
            }
            for left in 15..=44 {
                if left + width + 3 >= self.w {
                    continue;
                }
                let y = top + height - 8;
                if !matches(left - 4, y)
                    && matches(left + 5, y)
                    && matches(left + width - 6, y)
                    && (0..g.width).all(|i| matches(left + i * 16 + 8, y))
                    && (0..g.height).all(|j| matches(x, top + j * 16 + 8))
                {
                    // Locate horizontal and vertical starts to within the sampling footprint.
                    return Ok((left + 4, top + 4));
                }
            }
        }
        Err("cannot verify 16 point square grid. Check window size, zoom and sheet font".into())
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        self.bytes.zeroize_all();
    }
}

/// Only the newly opened workbook may be modified. Every edit is range scoped.
pub fn paint_new(
    pid: i32,
    cold: bool,
    g: Grid,
    ov: &crate::overlay::OverlayHandle,
    exports: &Path,
) -> R<String> {
    let start = Instant::now();
    let app = El::app(pid);
    let front = sys::front_pid();
    let clip = ffi::pasteboard_change_count();
    let permission = unsafe { pilot_excel_ready(pid) };
    if permission != 0 {
        return Err(format!(
            "Excel Automation unavailable ({permission}). No edits made."
        ));
    }
    let old = if cold {
        vec![]
    } else {
        app.els_attr("AXWindows")
            .iter()
            .filter_map(El::window_id)
            .collect::<Vec<_>>()
    };
    if !cold {
        if focused(&app).is_some_and(|w| w.bool_attr("AXModal") == Some(true)) {
            return Err("Excel is showing a dialog".into());
        }
        crate::interrupt::check_interrupt()?;
        crate::pilot::availability::require_desktop()?;
        input::shortcut_to_pid(pid, "cmd+n")?;
    }
    let win = wait(4500, || {
        focused(&app).filter(|w| {
            w.window_id().is_some_and(|id| !old.contains(&id))
                && w.str_attr("AXTitle").is_some_and(|s| {
                    s.strip_prefix("Book")
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                })
        })
    })?;
    let id = win.window_id().ok_or("no new workbook")?;
    let name = wait(1500, || {
        win.els_attr("AXChildren").into_iter().find(name_box)
    })?;
    let book = win.str_attr("AXTitle").ok_or("missing title")?;
    if name.str_attr("AXValue").as_deref() != Some("A1") || win.bool_attr("AXEdited") == Some(true)
    {
        return Err("new workbook not blank".into());
    }
    let rect = win.frame().ok_or("workbook not visible")?;
    if rect.w() < 900 || rect.h() < 830 {
        win.set_size("AXSize", 1300., 860.)?;
    }
    // The lab recorder receives only a newly verified blank workbook ID.
    // First-frame synchronization is debug-only and timed separately.
    #[cfg(debug_assertions)]
    if std::env::var("PILOT_TEST_PROOF").as_deref() == Ok("live_excel") {
        std::fs::create_dir_all(exports).map_err(|e| e.to_string())?;
        let ready = exports.join(format!("frame-{id}.ready"));
        let t = Instant::now();
        crate::pilot::emit(serde_json::json!({"phase":"excel_book","window":id,"pid":pid}));
        let attached = wait(1400, || ready.is_file().then_some(())).is_ok();
        crate::pilot::emit(
            serde_json::json!({"phase":"excel_stream","ready":attached,"wait_ms":t.elapsed().as_millis()}),
        );
    }
    let title = CString::new(book.as_str()).unwrap();
    let write = |address: &str, op: i32, rgb: i32, path: &str| -> R<()> {
        crate::interrupt::check_interrupt()?;
        crate::pilot::availability::require_desktop()?;
        if win.window_id() != Some(id) || win.str_attr("AXTitle").as_deref() != Some(&book) {
            return Err("workbook identity changed".into());
        }
        let addr = CString::new(address).map_err(|e| e.to_string())?;
        let out = CString::new(path).map_err(|e| e.to_string())?;
        let rc =
            unsafe { pilot_excel_grid(pid, title.as_ptr(), addr.as_ptr(), op, rgb, out.as_ptr()) };
        if rc != 0 {
            return Err(format!("[FAILED: no_effect] Excel window {id} operation {op} readback failed ({rc}). Reconcile before retry."));
        }
        Ok(())
    };
    write(&g.full_range(), 0, 0, "")?;
    let size_ms = start.elapsed().as_millis();
    crate::pilot::emit(
        serde_json::json!({"phase":"grid","detail":"Cells ready","width":g.width,"height":g.height,"group":0}),
    );
    let mut groups = 0;
    let mut origin = None;
    let mut focus_changes = 0;
    let mut paint_ms = vec![];
    for c in std::iter::once(&g.background).chain(g.colors.keys().filter(|c| **c != g.background)) {
        let rgb = i32::from_str_radix(&g.colors[c], 16).map_err(|e| e.to_string())?;
        for addresses in g.areas(*c) {
            let step = Instant::now();
            ov.notify(crate::overlay::OverlayEvent::simple(
                crate::overlay::ActionKind::Click,
                Some(id as isize),
                None,
                format!("Painting color {}", groups + 1),
                "Excel".into(),
            ));
            write(&addresses, 1, rgb, "")?;
            groups += 1;
            paint_ms.push(step.elapsed().as_millis());
            crate::pilot::emit(
                serde_json::json!({"phase":"grid","detail":"Filling cells","group":groups,"elapsed_ms":start.elapsed().as_millis()}),
            );
            if sys::front_pid() != front {
                focus_changes += 1;
            }
        }
        if *c == g.background {
            origin = Some(
                wait(800, || Frame::grab(&win).ok()?.origin(&g).ok())
                    .map_err(|_| format!("Excel window {id} geometry not confirmed"))?,
            );
        }
    }
    let (left, top) = origin.ok_or("missing origin")?;
    let mut fail = String::new();
    let mut attempts = 0;
    let mut proof = None;
    let visual = wait(500, || {
        // At most three window reads, with no desktop snapshot loop.
        if attempts >= 3 {
            return None;
        }
        attempts += 1;
        let frame = Frame::grab(&win).ok()?;
        if frame.w < left + g.width * 16 || frame.h < top + g.height * 16 {
            return None;
        }
        match g.verify(|x, y| frame.rgb(left + x * 16 + 8, top + y * 16 + 8)) {
            Ok(colors) => {
                if std::env::var_os("PILOT_TEST_PROOF").is_some() {
                    proof = ffi::encode_bgra_to_jpeg(
                        &frame.bytes,
                        frame.w as u32,
                        frame.h as u32,
                        frame.w as u32,
                        0.98,
                    );
                }
                Some(colors)
            }
            Err(e) => {
                fail = e;
                None
            }
        }
    })
    .map_err(|_| format!("Excel window {id} final check failed {fail}"));
    crate::interrupt::check_interrupt()?;
    crate::pilot::availability::require_desktop()?;
    let painted_ms = start.elapsed().as_millis();
    std::fs::create_dir_all(exports).map_err(|e| e.to_string())?;
    let filename = format!("Pilot-{}.xlsx", crate::util::rand_token(12));
    let staging = std::path::PathBuf::from(std::env::var_os("HOME").ok_or("missing HOME")?)
        .join("Library/Containers/com.microsoft.Excel/Data/tmp")
        .join(&filename);
    let output = exports.join(&filename);
    if output.exists() || staging.exists() {
        return Err("output collision".into());
    }
    write("", 2, 0, staging.to_str().ok_or("invalid output path")?)?;
    let saved = std::fs::read(&staging).map_err(|e| e.to_string())?;
    if !saved.starts_with(b"PK\x03\x04") || saved.len() < 1500 {
        return Err("Excel did not save a valid workbook".into());
    }
    let disk = crate::workbook::verify(&saved, &g);
    if let Some(image) = proof {
        std::fs::write(output.with_extension("jpg"), image).map_err(|e| e.to_string())?;
    }
    std::fs::copy(&staging, &output).map_err(|e| e.to_string())?;
    if std::fs::read(&output).map_err(|e| e.to_string())? != saved {
        return Err("export copy mismatch".into());
    }
    crate::interrupt::check_interrupt()?;
    crate::pilot::availability::require_desktop()?;
    if win.window_id() != Some(id)
        || !win
            .str_attr("AXTitle")
            .is_some_and(|s| s.trim_end_matches(".xlsx") == filename.trim_end_matches(".xlsx"))
        || win.bool_attr("AXEdited") == Some(true)
    {
        return Err(format!("saved {filename} but window changed, leaving open"));
    }
    win.el_attr("AXCloseButton")
        .ok_or("missing close button")?
        .perform("AXPress")?;
    wait(900, || {
        (!app
            .els_attr("AXWindows")
            .iter()
            .any(|w| w.window_id() == Some(id)))
        .then_some(())
    })
    .map_err(|_| format!("saved {filename}, workbook did not close"))?;
    if std::fs::read(&staging).is_ok_and(|s| s == saved) {
        let _ = std::fs::remove_file(&staging);
    }
    let count = disk.map_err(|e| format!("Saved {filename}. {e}"))?;
    let colors =
        visual.map_err(|e| format!("Saved {filename}, all {count} file fills correct. {e}"))?;
    let elapsed = start.elapsed().as_millis();
    let clipboard_unchanged = clip == ffi::pasteboard_change_count();
    crate::pilot::emit(
        serde_json::json!({"phase":"grid_saved","detail":"Saved in Pilot","verified":count,"width":g.width,"height":g.height,"colors":colors.len(),"elapsed_ms":elapsed,"groups":groups,"focus_changes":focus_changes,"clipboard_unchanged":clipboard_unchanged}),
    );
    Ok(format!("Excel {filename} window={id} closed. {}x{} 16pt squares. Verified {count} saved fills, {} centers and {} distinct colors in {groups} groups. {elapsed}ms total, {size_ms}ms setup, {painted_ms}ms to render, fills={paint_ms:?}ms, focus_sample_changes={focus_changes}, clipboard_unchanged={clipboard_unchanged}.",g.width,g.height,g.width*g.height,colors.len()))
}

extern "C" {
    fn cp_excel_permission(ask: bool) -> i32;
}
pub(crate) fn grid_access(ask: bool) -> i32 {
    unsafe { cp_excel_permission(ask) }
}
pub(crate) struct LiveBook {
    pub doc: super::document::Document,
    name: CString,
    path: CString,
    previous: Grid,
    pub groups: usize,
    pub paints: usize,
}
impl LiveBook {
    pub fn new(doc: super::document::Document, blank: Grid, active: impl Fn() -> bool) -> R<Self> {
        let win = doc.check(&active)?;
        let name = doc
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Missing workbook path.")?;
        if unsafe { pilot_excel_ready(doc.pid) } != 0 || win.bool_attr("AXEdited") == Some(true) {
            return Err("The blank workbook wasn’t ready for editing. I left it untouched.".into());
        }
        let name = CString::new(name).map_err(|_| "Invalid workbook name.")?;
        let path = CString::new(doc.path.as_os_str().as_encoded_bytes())
            .map_err(|_| "Invalid workbook path.")?;
        Ok(Self {
            doc,
            name,
            path,
            previous: blank,
            groups: 0,
            paints: 0,
        })
    }
    fn change(&self, op: i32, rgb: i32, cells: &str, active: impl Fn() -> bool) -> R<()> {
        self.doc.check(&active)?;
        let addr = CString::new(cells).map_err(|_| "Invalid cell range.")?;
        super::document::ensure_live(&active)?;
        let status = unsafe {
            pilot_excel_grid(
                self.doc.pid,
                self.name.as_ptr(),
                addr.as_ptr(),
                op,
                rgb,
                self.path.as_ptr(),
            )
        };
        if status != 0 {
            let what = if op == 3 { "the save" } else { "a fill" };
            return Err(format!(
                "Excel couldn’t confirm {what} ({status}). I stopped and left the workbook open."
            ));
        }
        Ok(())
    }
    pub fn paint(&mut self, next: &Grid, active: impl Fn() -> bool) -> R<bool> {
        let diff = next.changes_since(&self.previous)?;
        if diff.is_empty() {
            return Ok(false);
        }
        for (rgb, cells) in diff {
            self.change(1, rgb, &cells, &active)?;
            self.groups += 1;
        }
        self.previous = next.clone();
        self.paints += 1;
        Ok(true)
    }
    pub fn save(&self, active: impl Fn() -> bool) -> R<usize> {
        if self.groups == 0 {
            return Err("The workbook is still blank.".into());
        }
        self.change(3, 0, "", &active)?;
        let mut attempts = 0;
        while attempts < 5 {
            self.doc.check(&active)?;
            if std::fs::symlink_metadata(&self.doc.path)
                .is_ok_and(|f| f.is_file() && f.len() <= 8_000_000)
            {
                if let Ok(bytes) = std::fs::read(&self.doc.path) {
                    if let Ok(n) = crate::workbook::verify(&bytes, &self.previous) {
                        return Ok(n);
                    }
                }
            }
            attempts += 1;
            std::thread::sleep(Duration::from_millis(60));
        }
        Err(
            "I couldn’t verify all the colors in Excel’s saved file. The sheet is still open."
                .into(),
        )
    }
}
