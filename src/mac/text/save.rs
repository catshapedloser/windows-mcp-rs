//! Saving the current Pilot draft with TextEdit. A background TextEdit on
//! first launch may expose a disabled Save menu. For an explicit save, use
//! its own close sheet and reopen the same document only after verification.
//! Do not press a menu, dismiss an unknown alert or touch another document.
use super::*;

const REVIEW: &str = "TextEdit needs a decision about this draft. I left its dialog open.";
const UNVERIFIED: &str = "I couldn’t verify the original file in TextEdit.";

fn close_sheet(window: &El) -> Option<El> {
    let mut candidates = window.els_attr("AXSheets");
    if candidates.is_empty() {
        candidates = window
            .els_attr("AXChildren")
            .into_iter()
            .filter(|c| c.role() == "AXSheet")
            .collect()
    }
    if candidates.len() != 1 {
        return None;
    }
    let sheet = candidates.pop()?;
    (sheet.role() == "AXSheet" && sheet.pid() == window.pid()).then_some(sheet)
}

fn confirmation(text: &str, name: &str, buttons: &[&str]) -> bool {
    let prompt = format!("Do you want to save the changes made to the document “{name}”?");
    !name.is_empty()
        && text.starts_with(&prompt)
        && buttons.len() == 3
        && ["Save", "Revert Changes", "Cancel"]
            .iter()
            .all(|button| buttons.contains(button))
}
fn save_action(sheet: &El, name: &str) -> Option<El> {
    let mut labels = Vec::new();
    let mut body = String::new();
    let mut save = None;
    let mut todo = vec![(sheet.clone(), 0)];
    let mut visited = 0;
    while let Some((el, level)) = todo.pop() {
        visited += 1;
        if visited > 40 || el.pid() != sheet.pid() {
            return None;
        }
        match el.role().as_str() {
            "AXStaticText" => {
                let text = el.str_attr("AXValue").or_else(|| el.str_attr("AXTitle"))?;
                if text.contains(name) {
                    body = text
                }
            }
            "AXButton" => {
                let title = el.str_attr("AXTitle")?;
                if title == "Save"
                    && el.bool_attr("AXEnabled") == Some(true)
                    && el.actions().iter().any(|a| a == "AXPress")
                {
                    save = Some(el)
                }
                labels.push(title)
            }
            "AXGroup" | "AXSheet" if level < 4 => todo.extend(
                el.els_attr("AXChildren")
                    .into_iter()
                    .map(|item| (item, level + 1)),
            ),
            "AXTextField" | "AXSecureTextField" | "AXCheckBox" | "AXTextArea" | "AXPopUpButton" => {
                return None
            }
            _ => (),
        }
    }
    let names = labels.iter().map(String::as_str).collect::<Vec<_>>();
    if !confirmation(&body, name, &names) {
        return None;
    }
    save
}
enum Saving {
    Closing,
    Confirmed,
}
impl TextDocument {
    pub(super) fn save_in_editor(&mut self, active: impl Fn() -> bool) -> R<bool> {
        let window = self.check(&active)?;
        let Some(close) = window.el_attr("AXCloseButton") else {
            return Ok(false);
        };
        if !selected(&El::app(self.doc.pid), &window, &self.field)
            || close.pid() != self.doc.pid
            || close.bool_attr("AXEnabled") != Some(true)
            || !close.el_attr("AXWindow").is_some_and(|w| w.same(&window))
            || !close.actions().iter().any(|a| a == "AXPress")
        {
            return Ok(false);
        }
        let name = self
            .doc
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(TEXT_LOST)?;
        let current = disk(&self.doc.path)?;
        if current == self.expected {
            return Ok(true);
        }
        if !self.unchanged_disk(&current) {
            return Err(CHANGED.into());
        }
        self.check(&active)?;
        // A timeout may still post a press, so do not retry it.
        let _ = close.perform("AXPress");
        let mut state = Saving::Closing;
        let start = Instant::now();
        loop {
            ensure_live(&active)?;
            let bytes = disk(&self.doc.path)?;
            if !self.unchanged_disk(&bytes) {
                return Err(CHANGED.into());
            }
            if let Some(win) = self.doc.exact_window() {
                if !win.same(&window)
                    || self.field.str_attr("AXValue").as_deref() != Some(&self.expected)
                {
                    return Err(CHANGED.into());
                }
                if let Some(modal) = close_sheet(&win) {
                    if matches!(state, Saving::Closing) {
                        // A sheet may be exposed before its labels arrive.
                        if let Some(save) = save_action(&modal, name) {
                            let current = self
                                .doc
                                .exact_window()
                                .and_then(|w| close_sheet(&w))
                                .ok_or(REVIEW)?;
                            if !modal.same(&current)
                                || self.field.str_attr("AXValue").as_deref() != Some(&self.expected)
                                || !self.unchanged_disk(&disk(&self.doc.path)?)
                            {
                                return Err(REVIEW.into());
                            }
                            ensure_live(&active)?;
                            state = Saving::Confirmed;
                            let _ = save.perform("AXPress");
                        } else if start.elapsed() > Duration::from_millis(750) {
                            return Err(REVIEW.into());
                        }
                    }
                }
            } else if bytes == self.expected
                && !El::app(self.doc.pid)
                    .els_attr("AXWindows")
                    .iter()
                    .any(|w| w.window_id() == Some(self.doc.window))
            {
                let doc = self.doc.reopen_text(&active)?;
                let window = doc.check(&active)?;
                let field = text_field(&window)?;
                self.doc = doc;
                self.field = field;
                self.check(&active)?;
                return Ok(disk(&self.doc.path)? == self.expected);
            }
            if start.elapsed() > Duration::from_millis(1650) {
                if self
                    .doc
                    .exact_window()
                    .is_some_and(|w| close_sheet(&w).is_some())
                {
                    return Err(REVIEW.into());
                }
                return Err(UNVERIFIED.into());
            }
            std::thread::sleep(Duration::from_millis(22));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_named_close_confirmation_is_eligible() {
        let prompt="Do you want to save the changes made to the document “Pilot-Note-A.txt”? You can revert to undo the changes since you last saved the document.";
        let labels = ["Revert Changes", "Save", "Cancel"];
        assert!(confirmation(prompt, "Pilot-Note-A.txt", &labels));
        assert!(!confirmation(prompt, "Pilot-Note-B.txt", &labels));
        assert!(!confirmation(
            prompt,
            "Pilot-Note-A.txt",
            &["Save", "Replace", "Cancel"]
        ));
        assert!(!confirmation(
            prompt,
            "Pilot-Note-A.txt",
            &["Save", "Discard"]
        ));
        assert!(!confirmation(
            "Allow changes to Pilot-Note-A.txt?",
            "Pilot-Note-A.txt",
            &labels
        ));
    }
}
