//! A TextEdit editing surface. Input goes to the single editor belonging
//! to the newly opened file. No clipboard, global keys or activation.
mod save;
use super::{
    ax::{El, Rect},
    document::{ensure_live, Document, Editor},
    ffi::{self, AXValueCreate, AXValueGetType, AXValueGetValue, CFRange, CGRect, Cf},
};
use crate::tools::R;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn AXUIElementCopyParameterizedAttributeValue(
        el: ffi::AXUIElementRef,
        attr: ffi::CFStringRef,
        parameter: ffi::CFTypeRef,
        result: *mut ffi::CFTypeRef,
    ) -> ffi::AXError;
}
const RANGE: u32 = 4;
const CG_RECT: u32 = 3;
const CHANGED: &str = "The draft changed outside Pilot. I stopped editing it.";
const TEXT_LOST: &str = "I lost the TextEdit document. No other window was edited.";
const NO_SAVE: &str = "The text is visible in TextEdit. I couldn’t confirm a saved file.";
type Fingerprint = [u8; 32];

pub(super) fn cf_range(start: usize, len: usize) -> Cf {
    let range = CFRange {
        location: start as isize,
        length: len as isize,
    };
    // AXValueCreate copies the value. Both counts are bounded by the text limit.
    Cf(unsafe { AXValueCreate(RANGE, (&range as *const CFRange).cast()) })
}

fn cursor_bounds(field: &El, body: &str) -> Option<Rect> {
    let total = body.encode_utf16().count();
    let len = body.chars().last()?.len_utf16();
    let at = cf_range(total.checked_sub(len)?, len);
    let key = ffi::cfstr("AXBoundsForRange");
    let mut raw = std::ptr::null();
    if at.get().is_null() || key.get().is_null() {
        return None;
    }
    // Use the actual range bounds, never estimate cursor positions from a font.
    let status = unsafe {
        AXUIElementCopyParameterizedAttributeValue(field.0, key.get(), at.get(), &mut raw)
    };
    if status != 0 || raw.is_null() {
        return None;
    }
    let value = Cf(raw);
    let mut rect = CGRect::default();
    if unsafe {
        !ffi::is_type(raw, ffi::ax_value_type_id())
            || AXValueGetType(raw) != CG_RECT
            || AXValueGetValue(value.get(), CG_RECT, (&mut rect as *mut CGRect).cast()) == 0
    } {
        return None;
    }
    let r = Rect::from_cg(rect);
    (r.h() > 0 && r.h() <= 160 && r.w() >= 0 && r.w() <= 200).then_some(r)
}

fn text_field(window: &El) -> R<El> {
    let mut todo = vec![(window.clone(), 0)];
    let mut found = None;
    let mut count = 0;
    while let Some((el, depth)) = todo.pop() {
        count += 1;
        if count > 96 {
            return Err(TEXT_LOST.into());
        }
        let role = el.role();
        if role == "AXTextArea" {
            if found.is_some()
                || el.pid() != window.pid()
                || !el.el_attr("AXWindow").is_some_and(|w| w.same(window))
            {
                return Err(TEXT_LOST.into());
            }
            found = Some(el)
        } else if depth < 6
            && (depth == 0
                || matches!(
                    role.as_str(),
                    "AXScrollArea" | "AXSplitGroup" | "AXGroup" | "AXLayoutArea"
                ))
        {
            todo.extend(
                el.els_attr("AXChildren")
                    .into_iter()
                    .take(48)
                    .map(|c| (c, depth + 1)),
            );
        }
    }
    found.ok_or_else(|| "TextEdit didn’t expose an editable text area.".into())
}

fn disk(path: &Path) -> R<String> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| NO_SAVE)?;
    let meta = f.metadata().map_err(|_| NO_SAVE)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.len() > 65536
    {
        return Err(NO_SAVE.into());
    }
    let mut result = String::new();
    f.take(65537)
        .read_to_string(&mut result)
        .map_err(|_| NO_SAVE)?;
    if result.len() > 65536 {
        return Err(NO_SAVE.into());
    }
    Ok(result)
}

fn selected(app: &El, window: &El, field: &El) -> bool {
    app.el_attr("AXMainWindow").is_some_and(|w| w.same(window))
        && app
            .el_attr("AXFocusedWindow")
            .is_some_and(|w| w.same(window))
        && app
            .el_attr("AXFocusedUIElement")
            .is_some_and(|v| v.same(field))
}

#[derive(Clone)]
enum Storage {
    Editor,
    /// A handoff can resume an observed prefix of a new Pilot document.
    /// It cannot satisfy either kind of save. The field digest is always
    /// checked in bind before the document can be used by a new turn.
    InProgress {
        disk: Fingerprint,
    },
    Copy {
        file: PathBuf,
        unchanged: Fingerprint,
    },
}
impl Storage {
    fn reopens(&self, body: &str, original: &str) -> bool {
        match self {
            Self::Editor => body == original,
            Self::InProgress { disk } => {
                body == original || &Fingerprint::from(Sha256::digest(original.as_bytes())) == disk
            }
            Self::Copy { file, unchanged } => {
                // Even if the editor catches up, the file named in the receipt
                // must remain the copy we actually published and verified.
                (body == original
                    || &Fingerprint::from(Sha256::digest(original.as_bytes())) == unchanged)
                    && disk(file).is_ok_and(|copy| copy == body)
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Binding {
    doc: Document,
    expected: Fingerprint,
    storage: Storage,
}
impl Binding {
    pub fn original_saved(&self) -> bool {
        matches!(self.storage, Storage::Editor)
    }
    pub fn name(&self) -> &str {
        let path = match &self.storage {
            Storage::Editor | Storage::InProgress { .. } => &self.doc.path,
            Storage::Copy { file, .. } => file,
        };
        path.file_name().and_then(|v| v.to_str()).unwrap_or("Draft")
    }
    pub fn window(&self) -> (u32, i32) {
        (self.doc.window, self.doc.pid)
    }
    pub fn fingerprint(&self) -> u64 {
        u64::from_ne_bytes(self.expected[..8].try_into().unwrap())
    }
}
pub(crate) struct TextDocument {
    doc: Document,
    field: El,
    expected: String,
    initial: String,
    disk_at_start: String,
    updates: usize,
}

impl TextDocument {
    pub fn create(root: &Path, active: impl Fn() -> bool) -> R<Self> {
        ensure_live(&active)?;
        if root.file_name().and_then(|s| s.to_str()) != Some("exports")
            || !std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir())
        {
            return Err("Couldn’t open Pilot’s saved files.".into());
        }
        let path = root.join(format!("Pilot-Note-{}.txt", crate::util::rand_token(12)));
        // Reserve only a blank. All content, including the first letter,
        // enters the editor through its actual accessibility text area.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| "Couldn’t create a blank text file.")?;
        let doc = Document::open(&path, Editor::Text, &active)?;
        Self::bind(doc, Sha256::digest([]).into(), &Storage::Editor, active)
    }
    /// This is a reference, never a receipt. Only the last successfully
    /// observed field value may be carried across an interrupted turn.
    pub fn in_progress(&self) -> Binding {
        Binding {
            doc: self.doc.clone(),
            expected: Sha256::digest(self.expected.as_bytes()).into(),
            storage: Storage::InProgress {
                disk: Sha256::digest(self.disk_at_start.as_bytes()).into(),
            },
        }
    }
    pub fn resume(binding: &Binding, active: impl Fn() -> bool) -> R<Self> {
        Self::bind(
            binding.doc.clone(),
            binding.expected,
            &binding.storage,
            active,
        )
    }
    fn bind(
        doc: Document,
        expected: Fingerprint,
        storage: &Storage,
        active: impl Fn() -> bool,
    ) -> R<Self> {
        let window = doc.check(&active)?;
        let field = text_field(&window)?;
        let body = field.str_attr("AXValue").ok_or(TEXT_LOST)?;
        let disk_at_start = disk(&doc.path)?;
        if body.len() > 65536
            || Fingerprint::from(Sha256::digest(body.as_bytes())) != expected
            || !storage.reopens(&body, &disk_at_start)
        {
            return Err(CHANGED.into());
        }
        if !field.settable("AXValue") && !field.settable("AXSelectedText") {
            return Err("This TextEdit window is read only.".into());
        }
        Ok(Self {
            doc,
            field,
            initial: body.clone(),
            disk_at_start,
            expected: body,
            updates: 0,
        })
    }
    pub fn observed(&self) -> &str {
        &self.expected
    }
    pub fn original(&self) -> &str {
        &self.initial
    }
    pub fn updates(&self) -> usize {
        self.updates
    }
    pub fn identity(&self) -> (u32, i32) {
        (self.doc.window, self.doc.pid)
    }
    pub fn target(&self) -> Option<Rect> {
        let window = self.field.el_attr("AXWindow")?.frame()?;
        let field = self.field.frame()?.intersect(&window);
        if field.empty() {
            return None;
        }
        if let Some(glyph) = cursor_bounds(&self.field, &self.expected) {
            let area = Rect {
                left: glyph.left - 6,
                top: glyph.top - 3,
                right: glyph.right + 6,
                bottom: glyph.bottom + 3,
            }
            .intersect(&field);
            if !area.empty() {
                return Some(area);
            }
        }
        Some(field)
    }
    fn check(&self, active: impl Fn() -> bool) -> R<El> {
        let w = self.doc.check(&active)?;
        if !self.field.el_attr("AXWindow").is_some_and(|v| v.same(&w))
            || self.field.pid() != self.doc.pid
        {
            return Err(TEXT_LOST.into());
        }
        if self.field.str_attr("AXValue").as_deref() != Some(&self.expected) {
            return Err(CHANGED.into());
        }
        Ok(w)
    }
    pub fn apply(&mut self, next: &str, active: impl Fn() -> bool) -> R<bool> {
        if self.expected == next {
            return Ok(false);
        }
        if next.len() > 16384 || next.is_empty() || next.contains('\0') {
            return Err("Invalid draft text.".into());
        }
        self.check(&active)?;
        // TextEdit may have autosaved a verified prefix. A different file
        // on disk must not be overwritten by another text edit.
        let on_disk = disk(&self.doc.path)?;
        if on_disk != self.initial
            && on_disk != self.disk_at_start
            && (!self.initial.is_empty()
                || on_disk.is_empty()
                || !self.expected.starts_with(&on_disk))
        {
            return Err(CHANGED.into());
        }
        let suffix = next.strip_prefix(&self.expected);
        let select =
            self.field.settable("AXSelectedTextRange") && self.field.settable("AXSelectedText");
        if select {
            let count = self.expected.encode_utf16().count();
            let selection = if suffix.is_some() {
                cf_range(count, 0)
            } else {
                cf_range(0, count)
            };
            if selection.get().is_null() {
                return Err(TEXT_LOST.into());
            }
            self.field
                .set("AXSelectedTextRange", selection.get())
                .map_err(|_| TEXT_LOST)?;
            if self.field.str_attr("AXSelectedText").as_deref()
                != Some(if suffix.is_some() { "" } else { &self.expected })
            {
                return Err("The selection moved. I stopped before typing.".into());
            }
        }
        self.check(&active)?;
        if !active() {
            return Err("Editing stopped.".into());
        }
        let result = if select {
            self.field.set_str("AXSelectedText", suffix.unwrap_or(next))
        } else {
            self.field.set_str("AXValue", next)
        };
        // AX can time out after an effective write. Inspect, never replay.
        let seen = self.field.str_attr("AXValue").ok_or(TEXT_LOST)?;
        if seen != next {
            if seen != self.expected {
                return Err(CHANGED.into());
            }
            if result.is_err() {
                return Err("TextEdit didn’t accept the text.".into());
            }
            return Err("The TextEdit field didn’t change.".into());
        }
        self.expected = seen;
        self.updates += 1;
        self.check(active)?;
        Ok(true)
    }
    fn unchanged_disk(&self, bytes: &str) -> bool {
        bytes == self.disk_at_start
            || bytes == self.initial
            || bytes == self.expected
            || (self.initial.is_empty() && !bytes.is_empty() && self.expected.starts_with(bytes))
    }
    // This path accepts no agent output. Read the rendered TextEdit value
    // again, compare it with the last successful edit, and preserve that
    // exact observed text as a new copy. Never write to an open document.
    fn preserve(&self, active: impl Fn() -> bool) -> R<Storage> {
        self.check(&active)?;
        let seen = self.field.str_attr("AXValue").ok_or(TEXT_LOST)?;
        if seen.is_empty() || seen != self.expected {
            return Err(CHANGED.into());
        }
        let original = disk(&self.doc.path)?;
        if !self.unchanged_disk(&original) {
            return Err(CHANGED.into());
        }
        if original == seen {
            return Ok(Storage::Editor);
        }
        let root = self.doc.path.parent().ok_or(NO_SAVE)?;
        let file = root.join(format!("Pilot draft {}.txt", crate::util::rand_token(8)));
        let tmp = root.join(format!(".{}.partial", crate::util::rand_token(16)));
        let mut stream = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| NO_SAVE)?;
        let result = (|| -> R<Storage> {
            stream
                .write_all(seen.as_bytes())
                .and_then(|_| stream.sync_all())
                .map_err(|_| NO_SAVE)?;
            drop(stream);
            if disk(&tmp)? != seen {
                return Err(NO_SAVE.into());
            }
            self.check(&active)?;
            let latest = disk(&self.doc.path)?;
            if latest == seen {
                return Ok(Storage::Editor);
            }
            if !self.unchanged_disk(&latest) {
                return Err(CHANGED.into());
            }
            ensure_live(&active)?;
            std::fs::hard_link(&tmp, &file).map_err(|_| NO_SAVE)?;
            Ok(Storage::Copy {
                file,
                unchanged: Sha256::digest(latest.as_bytes()).into(),
            })
        })();
        let _ = std::fs::remove_file(&tmp);
        result
    }
    pub fn finish(mut self, explicit_save: bool, active: impl Fn() -> bool) -> R<Binding> {
        let window = self.check(&active)?;
        if self.updates == 0 || self.expected == self.initial {
            return Err("The draft didn’t change.".into());
        }
        let bytes = disk(&self.doc.path)?;
        if !self.unchanged_disk(&bytes) {
            return Err(CHANGED.into());
        }
        if bytes != self.expected && !explicit_save {
            let app = El::app(self.doc.pid);
            if selected(&app, &window, &self.field) && disk(&self.doc.path)? == bytes {
                let target = self.check(&active)?;
                if selected(&app, &target, &self.field) && active() {
                    let _ = super::input::shortcut_to_pid(self.doc.pid, "cmd+s");
                }
            }
        }
        let begin = Instant::now();
        let storage = loop {
            ensure_live(&active)?;
            let now = disk(&self.doc.path)?;
            if now == self.expected {
                break Storage::Editor;
            }
            if !self.unchanged_disk(&now) {
                return Err(CHANGED.into());
            }
            if explicit_save {
                if self.save_in_editor(&active)? {
                    break Storage::Editor;
                }
                break self.preserve(&active)?;
            }
            if begin.elapsed() > Duration::from_millis(230) {
                break self.preserve(&active)?;
            }
            std::thread::sleep(Duration::from_millis(16))
        };
        let result = Binding {
            doc: self.doc.clone(),
            expected: Sha256::digest(self.expected.as_bytes()).into(),
            storage,
        };
        self.check(&active)?;
        if !result
            .storage
            .reopens(&self.expected, &disk(&self.doc.path)?)
        {
            return Err(NO_SAVE.into());
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_draft_does_not_authorize_other_disk_edits() {
        let checkpoint = Storage::InProgress {
            disk: Sha256::digest(b"").into(),
        };
        assert!(checkpoint.reopens("partial", ""));
        assert!(checkpoint.reopens("partial", "partial"));
        assert!(!checkpoint.reopens("partial", "outside edit"));
        assert!(!checkpoint.reopens("partial", "part"));
    }
    #[test]
    fn recovered_document_requires_evidence_for_every_version() {
        let root = std::env::temp_dir().join(crate::util::rand_token(16));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("snapshot.txt");
        let backup = Storage::Copy {
            file: file.clone(),
            unchanged: Sha256::digest(b"prior").into(),
        };
        assert!(!backup.reopens("edited", "prior"));
        std::fs::write(&file, "edited").unwrap();
        assert!(backup.reopens("edited", "prior"));
        assert!(backup.reopens("edited", "edited"));
        assert!(!backup.reopens("edited", "third party"));
        assert!(!backup.reopens("other", "prior"));
        assert!(!Storage::Editor.reopens("edited", "prior"));
        std::fs::write(&file, "modified independently").unwrap();
        assert!(!backup.reopens("edited", "edited"));
        std::fs::remove_file(file).unwrap();
        assert!(!backup.reopens("edited", "edited"));
        std::fs::remove_dir(root).unwrap();
    }
}
