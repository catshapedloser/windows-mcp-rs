//! A native editor is bound by file identity and window, never by its position.
//! This module only opens new documents allocated by Pilot itself.
use super::ax::{self, El};
use crate::{interrupt, pilot::availability, tools::R};
use std::{
    ffi::{c_char, c_void, CString},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn cp_open_blank(file: *const c_char, editor: i32) -> i32;
    fn cp_document_matches(
        window: *const c_void,
        pid: i32,
        file: *const c_char,
        editor: i32,
    ) -> bool;
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Editor {
    Text = 1,
    Sheet = 2,
}
#[derive(Clone)]
pub(crate) struct Document {
    pub path: PathBuf,
    pub pid: i32,
    pub window: u32,
    path_c: CString,
    editor: Editor,
}

pub(crate) fn ensure_live(active: impl Fn() -> bool) -> R<()> {
    if !active() || interrupt::global().is_aborted() {
        return Err("Work was interrupted.".into());
    }
    availability::require_desktop()?;
    if !ax::trusted() {
        return Err("Pilot needs Accessibility to edit an open document.".into());
    }
    Ok(())
}

impl Document {
    pub fn open(file: &Path, editor: Editor, active: impl Fn() -> bool) -> R<Self> {
        ensure_live(&active)?;
        let parent = file.parent().ok_or("Missing output directory.")?;
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Invalid file name.")?;
        let prefix = if editor == Editor::Text {
            "Pilot-Note-"
        } else {
            "Pilot-Cells-"
        };
        let ext = if editor == Editor::Text {
            ".txt"
        } else {
            ".xlsx"
        };
        let id = name
            .strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(ext))
            .filter(|s| {
                s.len() >= 12
                    && s.len() < 65
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            });
        let meta = std::fs::symlink_metadata(file).map_err(|_| "Missing blank document.")?;
        if id.is_none()
            || parent.file_name().and_then(|v| v.to_str()) != Some("exports")
            || !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != unsafe { libc::geteuid() }
            || (editor == Editor::Text && meta.len() != 0)
        {
            return Err("I couldn’t verify the new document.".into());
        }
        let path = file.canonicalize().map_err(|_| "The new document moved.")?;
        let path_c = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| "Invalid output path.")?;
        Self::launch(path, path_c, editor, active)
    }
    // Only a Pilot document that has already passed open() can be reopened.
    pub(super) fn reopen_text(&self, active: impl Fn() -> bool) -> R<Self> {
        if self.editor != Editor::Text {
            return Err("This isn’t a text document.".into());
        }
        Self::launch(self.path.clone(), self.path_c.clone(), Editor::Text, active)
    }
    fn launch(
        path: PathBuf,
        path_c: CString,
        editor: Editor,
        active: impl Fn() -> bool,
    ) -> R<Self> {
        ensure_live(&active)?;
        let pid = unsafe { cp_open_blank(path_c.as_ptr(), editor as i32) };
        if pid <= 0 {
            return Err("The editor couldn’t open the new document.".into());
        }
        let mut doc = Self {
            pid,
            path,
            path_c,
            editor,
            window: 0,
        };
        let start = Instant::now();
        loop {
            ensure_live(&active)?;
            if let Some(win) = doc.lookup() {
                doc.window = win
                    .window_id()
                    .ok_or("The editor didn’t expose a window.")?;
                if doc.window > 0 {
                    return Ok(doc);
                }
            }
            if start.elapsed() > Duration::from_secs(5) {
                return Err("The editor didn’t confirm the document path. No changes made.".into());
            }
            std::thread::sleep(Duration::from_millis(
                if start.elapsed().as_millis() > 500 {
                    60
                } else {
                    16
                },
            ));
        }
    }
    pub(super) fn exact_window(&self) -> Option<El> {
        let owner = El::app(self.pid);
        let mut matches = owner
            .els_attr("AXWindows")
            .into_iter()
            .take(24)
            .filter(|w| {
                (self.window == 0 || w.window_id() == Some(self.window))
                    && unsafe {
                        cp_document_matches(
                            w.0.cast(),
                            self.pid,
                            self.path_c.as_ptr(),
                            self.editor as i32,
                        )
                    }
            });
        let w = matches.next()?;
        matches.next().is_none().then_some(w)
    }
    fn lookup(&self) -> Option<El> {
        let w = self.exact_window()?;
        if w.bool_attr("AXModal") == Some(true)
            || !w.els_attr("AXSheets").is_empty()
            || w.els_attr("AXChildren")
                .iter()
                .any(|child| child.role() == "AXSheet")
        {
            return None;
        }
        Some(w)
    }
    pub fn check(&self, active: impl Fn() -> bool) -> R<El> {
        ensure_live(&active)?;
        let f =
            std::fs::symlink_metadata(&self.path).map_err(|_| "The document moved or closed.")?;
        if !f.is_file() || f.nlink() != 1 || f.uid() != unsafe { libc::geteuid() } {
            return Err("The document was replaced.".into());
        }
        self.lookup().ok_or_else(|| {
            "The requested document closed, moved, or opened a dialog. I stopped.".to_owned()
        })
    }
}
