//! Keep the live page and the user's creative direction together. An
//! interrupted turn is allowed to leave paint, never proof of completion.
use super::{Canvas, Current, Layout, Request, Status, SurfaceTurn};
use crate::pilot::{context_access, dangerous, language, normalized};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub(super) struct Resume {
    pub source: u64,
    pub series: u64,
    pub brief: Arc<str>,
    pub partial: bool,
}
impl std::fmt::Debug for Resume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resume")
            .field("source", &self.source)
            .field("partial", &self.partial)
            .finish_non_exhaustive()
    }
}
pub(in crate::pilot) struct Page {
    series: u64,
    layout: Layout,
    pub(super) pixels: Arc<Canvas>,
}
impl Current {
    pub(super) fn continuation(&self, id: u64, phone: bool, t: &str) -> Option<Resume> {
        if self.phone != phone || self.id >= id || self.created.elapsed() > Duration::from_secs(300)
        {
            return None;
        }
        let partial = match *self.receipt.borrow() {
            Status::Displayed | Status::Waiting => true,
            Status::Saved | Status::FileOnly => false,
            Status::Superseded | Status::Failed => return None,
        };
        if !revision(t, &self.brief) {
            return None;
        }
        Some(Resume {
            source: self.id,
            series: self.series,
            brief: self.brief.clone(),
            partial,
        })
    }
}
impl Request {
    pub(super) fn series(&self) -> u64 {
        self.resume.as_ref().map_or(self.id, |r| r.series)
    }
    pub(in crate::pilot) fn revises(&self, turn: &SurfaceTurn) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|r| r.series == turn.req.series())
            && self.layout == turn.req.layout
    }
    pub(super) fn restore(&self, page: Option<Page>) -> crate::tools::R<Canvas> {
        if let Some(r) = &self.resume {
            let p = page
                .filter(|p| p.series == r.series && p.layout == self.layout)
                .ok_or("I lost the previous canvas. No other picture was changed.")?;
            return Ok(Arc::unwrap_or_clone(p.pixels));
        }
        Canvas::new(self.layout.w, self.layout.h)
    }
}
impl SurfaceTurn {
    pub(in crate::pilot) fn checkpoint(&self) -> Page {
        self.capture(Arc::new(self.page.clone()))
    }
    pub(super) fn capture(&self, pixels: Arc<Canvas>) -> Page {
        Page {
            series: self.req.series(),
            layout: self.req.layout,
            pixels,
        }
    }
}

pub(super) fn revision(s: &str, original: &str) -> bool {
    if s.is_empty() || s.len() > 2600 || dangerous(s) || context_access::private_text(s) {
        return false;
    }
    let s = language::direction(s);
    let has = |options: &[&str]| s.split_whitespace().any(|w| options.contains(&w));
    if has(&[
        "don't",
        "dont",
        "never",
        "not",
        "cancel",
        "wait",
        "stop",
        "pause",
        "how",
        "unless",
        "if",
        "before",
        "maybe",
        "later",
        "open",
        "launch",
        "from",
        "email",
        "clipboard",
        "photo",
        "file",
        "download",
        "attachment",
        "script",
        "contact",
        "folder",
        "calendar",
        "safari",
        "terminal",
        "calculator",
        "textedit",
        "outlook",
        "document",
        "form",
        "ticket",
        "price",
        "total",
        "bill",
        "subtotal",
        "result",
        "deadline",
        "appointment",
        "report",
        "invoice",
        "reminder",
        "account",
        "formula",
        "website",
        "browser",
        "list",
        "meeting",
        "explain",
        "instead of",
    ]) {
        return false;
    }
    if s.contains("instead of")
        || s.contains("to my ")
        || s.contains("a new drawing")
        || s.contains("another picture")
    {
        return false;
    }
    let prior = normalized(original);
    let subject = has(&[
        "it",
        "this",
        "that",
        "them",
        "her",
        "his",
        "their",
        "its",
        "him",
        "she",
        "he",
        "scene",
        "illustration",
        "background",
        "foreground",
        "drawing",
        "image",
        "painting",
        "sketch",
        "canvas",
        "artwork",
        "picture",
        "character",
        "palette",
        "outline",
        "color",
        "colors",
        "colour",
        "colours",
    ]) || s.split_whitespace().any(|word| {
        word.chars().count() >= 3
            && ![
                "add", "the", "with", "and", "use", "can", "you", "its", "make", "some", "for",
                "please", "give", "put", "change", "instead", "more", "into", "are", "our", "was",
                "pilot", "keep", "all", "that", "this", "new", "one", "now", "app", "but", "draw",
                "create", "then", "still", "very", "take", "really",
            ]
            .contains(&word)
            && prior.split_whitespace().any(|w| w == word)
    });
    if ["try again", "try harder", "redo it", "start over"].contains(&s) {
        return true;
    }
    let Some((verb, detail)) = s.split_once(' ') else {
        return false;
    };
    if detail.is_empty() {
        return false;
    }
    match verb {
        "redraw" | "recolor" | "recolour" | "shade" | "outline" | "brighten" | "darken"
        | "rotate" | "flip" => true,
        "add" => {
            subject
                || detail.starts_with("a ")
                || detail.starts_with("an ")
                || detail.starts_with("some ")
        }
        "use" => subject || detail.starts_with("more "),
        "give" | "make" | "change" | "turn" | "put" | "move" | "swap" | "keep" | "paint"
        | "draw" | "include" | "adjust" | "try" | "enlarge" | "shrink" | "shift" | "show"
        | "mirror" | "lighten" | "fix" | "revise" | "update" | "finish" => subject,
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirection_keeps_actual_paint_and_rejects_other_canvases() {
        use super::super::Surface;
        use tokio::sync::watch;
        let layout = Layout {
            target: Surface::Sketch,
            w: 50,
            h: 40,
        };
        let (receipt, rx) = watch::channel(Status::Waiting);
        let mut task = Current {
            id: 7,
            series: 7,
            created: std::time::Instant::now(),
            layout,
            phone: true,
            brief: Arc::from("Paint a sunset in a library"),
            receipt,
        };
        let first = Request {
            id: 7,
            layout,
            resume: None,
            receipt: rx.clone(),
        };
        let mut turn = SurfaceTurn::new(first, None).unwrap();
        turn.page
            .paint("rectangle", "254261", &[0, 0, 10, 9])
            .unwrap();
        let steer = "make it midnight and add a moon";
        assert!(task.continuation(7, true, steer).is_none());
        assert!(task.continuation(8, false, steer).is_none());
        task.receipt.send_replace(Status::Displayed);
        let edit = task.continuation(8, true, steer).unwrap();
        assert!(edit.partial);
        assert_eq!(edit.source, 7);
        let request = Request {
            id: 8,
            layout,
            resume: Some(edit),
            receipt: rx.clone(),
        };
        assert!(request.revises(&turn));
        let painted = turn.page.grid();
        let next = SurfaceTurn::new(request.clone(), Some(turn.checkpoint())).unwrap();
        assert_eq!(next.page.grid().pixels, painted.pixels);
        assert_eq!(next.page.grid().colors, painted.colors);
        assert!(next.instruction()["text"]
            .as_str()
            .unwrap()
            .contains("library"));
        assert!(SurfaceTurn::new(request.clone(), None).is_err());
        let mut wrong = turn.checkpoint();
        wrong.series = 19;
        assert!(SurfaceTurn::new(request.clone(), Some(wrong)).is_err());
        let mut wrong = turn.checkpoint();
        wrong.layout.w = 47;
        assert!(SurfaceTurn::new(request, Some(wrong)).is_err());
        task.receipt.send_replace(Status::Saved);
        assert!(!task.continuation(9, true, steer).unwrap().partial);
        task.receipt.send_replace(Status::Superseded);
        assert!(task.continuation(9, true, steer).is_none());
        task.receipt.send_replace(Status::Saved);
        task.created -= Duration::from_secs(301);
        assert!(task.continuation(10, true, steer).is_none());
    }
    #[test]
    fn revisions_are_about_this_drawing() {
        let brief = "Draw an owl on a stack of books.";
        for s in [
            "actually give the owl round gold reading glasses too keep the rest",
            "please could you add a small bow",
            "make it midnight instead with a crescent moon",
            "change her scarf to green",
            "try again",
            "recolor the background",
            "put the books on the left",
        ] {
            assert!(revision(s, brief), "{s}");
        }
        for s in [
            "add a reminder to my calendar",
            "change the total",
            "add 4 to the result",
            "draw a new drawing of a boat",
            "give me a weather report",
            "open calculator",
            "email the drawing",
            "do not change the drawing",
            "add a ticket",
            "wait",
            "make it a real photo",
            "what is the time",
        ] {
            assert!(!revision(s, brief), "{s}")
        }
    }
}
