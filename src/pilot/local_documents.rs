//! Resolve spoken local document tasks before consulting a provider.
//! Only the user's final instruction can reach a file or open an application.
//! The native companion resolves system directories and verifies the browser.
use serde::Serialize;
use serde_json::{json, Value};

#[derive(PartialEq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Folder {
    Downloads,
    Desktop,
    Documents,
    Selected,
}
#[derive(PartialEq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Viewer {
    Browser,
    Safari,
    Chrome,
    Firefox,
    Edge,
    Brave,
    Preview,
    None,
}
#[derive(Debug, Serialize)]
struct Request {
    folder: Folder,
    viewer: Viewer,
    terms: Vec<String>,
    review: bool,
    report: bool,
    kind: Option<String>,
}
fn parse(text: &str, scoped: bool) -> Option<Request> {
    if [
        "ask first",
        "ask me first",
        "check with me",
        "with my permission",
        "wait for my approval",
        "wait for me",
        "get permission",
    ]
    .iter()
    .any(|p| text.contains(p))
    {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let has = |v: &[&str]| words.iter().any(|s| v.contains(s));
    if !has(&[
        "go",
        "look",
        "find",
        "get",
        "take",
        "pull",
        "read",
        "review",
        "analyze",
        "summarize",
        "put",
        "show",
        "open",
        "launch",
        "check",
        "bring",
        "load",
        "display",
        "view",
        "preview",
        "evaluate",
        "grab",
        "browse",
        "tell",
        "read",
        "see",
        "what",
        "give",
    ]) || has(&[
        "don't",
        "dont",
        "not",
        "never",
        "except",
        "without",
        "instead",
        "unless",
        "avoid",
        "ignore",
        "upload",
        "downloadedfrom",
        "move",
        "copy",
        "rename",
        "attach",
        "email",
        "edit",
        "rewrite",
        "link",
        "links",
        "www",
        "https",
        "http",
        "run",
        "execute",
        "print",
        "archive",
        "compress",
        "trash",
        "save",
    ]) || super::dangerous(text)
    {
        return None;
    }
    let review = has(&[
        "analyze",
        "review",
        "summarize",
        "summarise",
        "summary",
        "assessment",
        "assess",
        "critique",
        "evaluate",
        "opinion",
        "think",
        "thinks",
        "thoughts",
        "takeaways",
        "important",
        "insights",
        "recommend",
        "explain",
        "breakdown",
        "highlights",
        "analysis",
    ]) || [
        "your take",
        "stand out",
        "stands out",
        "key points",
        "how it looks",
        "tell me about",
        "walk me through",
        "what it says",
        "what's in",
        "what you make",
        "what it means",
    ]
    .iter()
    .any(|s| text.contains(s));
    let report = has(&["report", "reports", "reporting"]);
    let kind = words
        .iter()
        .find(|w| {
            matches!(
                **w,
                "pdf" | "csv" | "tsv" | "txt" | "md" | "xlsx" | "docx" | "rtf"
            )
        })
        .map(|s| s.to_string());
    if !report
        && kind.is_none()
        && !has(&[
            "file",
            "document",
            "spreadsheet",
            "invoice",
            "statement",
            "proposal",
            "brief",
            "budget",
            "receipt",
            "contract",
            "agenda",
            "memo",
            "resume",
            "quote",
            "estimate",
            "minutes",
            "export",
            "notes",
        ])
    {
        return None;
    }
    let viewer = if has(&["safari"]) {
        Viewer::Safari
    } else if has(&["chrome"]) {
        Viewer::Chrome
    } else if has(&["firefox"]) {
        Viewer::Firefox
    } else if has(&["edge"]) {
        Viewer::Edge
    } else if has(&["brave"]) {
        Viewer::Brave
    } else if has(&["preview"]) {
        Viewer::Preview
    } else if has(&["browser", "browsers", "brwoser", "browse", "web", "tab"]) {
        Viewer::Browser
    } else if has(&["open", "show", "launch", "display", "pull", "bring", "view"]) {
        Viewer::Preview
    } else {
        Viewer::None
    };
    let downloads = has(&[
        "downloads",
        "download",
        "donwloads",
        "donwlaods",
        "downlaods",
        "downlads",
        "downoads",
        "downlods",
        "downloaded",
        "dwnloads",
    ]);
    let desktop = has(&["desktop"]);
    let docs = has(&["documents"]);
    if u8::from(downloads) + u8::from(desktop) + u8::from(docs) > 1 {
        return None;
    }
    let folder = if downloads {
        Folder::Downloads
    } else if desktop {
        Folder::Desktop
    } else if docs {
        Folder::Documents
    } else if scoped
        && (viewer != Viewer::None || (review && report))
        && !text.contains("network report")
    {
        Folder::Selected
    } else {
        return None;
    };
    if !review && viewer == Viewer::None {
        return None;
    }
    // Retain descriptive nouns, including arbitrary customer or project names.
    // Stop at a follow-on critique, so it never becomes a filename filter.
    let mut terms = Vec::new();
    for &w in &words {
        if matches!(
            w,
            "tell" | "give" | "what" | "explain" | "why" | "offer" | "say" | "let"
        ) && !terms.is_empty()
        {
            break;
        }
        if matches!(
            w,
            "hey"
                | "pilot"
                | "please"
                | "could"
                | "can"
                | "you"
                | "would"
                | "will"
                | "i"
                | "me"
                | "my"
                | "mine"
                | "a"
                | "an"
                | "and"
                | "then"
                | "also"
                | "the"
                | "this"
                | "that"
                | "in"
                | "into"
                | "it"
                | "it's"
                | "its"
                | "of"
                | "on"
                | "from"
                | "inside"
                | "under"
                | "out"
                | "up"
                | "to"
                | "for"
                | "at"
                | "as"
                | "using"
                | "with"
                | "your"
                | "our"
                | "there"
                | "is"
                | "was"
                | "got"
                | "get"
                | "go"
                | "look"
                | "find"
                | "take"
                | "pull"
                | "read"
                | "review"
                | "analyze"
                | "summarize"
                | "summarise"
                | "put"
                | "show"
                | "open"
                | "launch"
                | "check"
                | "bring"
                | "load"
                | "display"
                | "view"
                | "preview"
                | "evaluate"
                | "grab"
                | "browse"
                | "see"
                | "tell"
                | "give"
                | "about"
                | "what"
                | "think"
                | "thinks"
                | "opinion"
                | "thoughts"
                | "make"
                | "says"
                | "does"
                | "how"
                | "looks"
                | "stands"
                | "important"
                | "quick"
                | "quickly"
                | "takeaways"
                | "key"
                | "highlights"
                | "very"
                | "directory"
                | "folder"
                | "downloads"
                | "download"
                | "donwloads"
                | "donwlaods"
                | "downlaods"
                | "downlads"
                | "downoads"
                | "downlods"
                | "downloaded"
                | "dwnloads"
                | "documents"
                | "desktop"
                | "selected"
                | "current"
                | "latest"
                | "most"
                | "recent"
                | "recently"
                | "last"
                | "newest"
                | "new"
                | "just"
                | "first"
                | "one"
                | "called"
                | "named"
                | "file"
                | "document"
                | "spreadsheet"
                | "report"
                | "reports"
                | "reporting"
                | "pdf"
                | "csv"
                | "tsv"
                | "txt"
                | "rtf"
                | "md"
                | "xlsx"
                | "docx"
                | "browser"
                | "browsers"
                | "brwoser"
                | "web"
                | "default"
                | "tab"
                | "safari"
                | "google"
                | "chrome"
                | "firefox"
                | "edge"
                | "microsoft"
                | "brave"
                | "mac"
                | "here"
                | "while"
                | "background"
                | "ona"
                | "adn"
                | "nad"
                | "pls"
                | "waht"
                | "thinkin"
                | "em"
                | "ofit"
        ) {
            continue;
        }
        if w.len() > 60 || terms.len() >= 8 {
            return None;
        }
        if !terms.iter().any(|x| x == w) {
            terms.push(w.to_owned())
        }
    }
    if !report && kind.is_none() && terms.is_empty() {
        return None;
    }
    Some(Request {
        folder,
        viewer,
        terms,
        review,
        report,
        kind,
    })
}

pub fn message(t: &str, scoped: bool, id: u64, finalized: bool) -> Option<Value> {
    if super::dangerous(t) {
        return None;
    }
    if finalized
        && matches!(
            t,
            "next report"
                | "try the next report"
                | "use the next one"
                | "open the previous report"
                | "the next report"
                | "the other report"
                | "show the next report"
                | "use the previous report"
        )
    {
        return Some(json!({"phase":"document_next","id":id}));
    }
    if finalized {
        let phase = match t {
            "highlight that on the report"
            | "point that out on the report"
            | "show the key finding"
            | "point out the key finding"
            | "highlight the key finding"
            | "show me the key finding"
            | "where does the report say that"
            | "highlight the important part" => Some("document_highlight"),
            "next finding"
            | "show the next finding"
            | "highlight the next finding"
            | "show me the next finding" => Some("document_highlight_next"),
            "draft a reply to this report"
            | "draft a reply about this report"
            | "draft a reply about the report"
            | "write a reply about the report"
            | "draft a response to the report"
            | "draft a ticket reply"
            | "draft a reply for this report" => Some("document_reply"),
            "show the report review"
            | "show the full review"
            | "show my report"
            | "show the review"
            | "read me the report" => Some("document_recall"),
            "open that report" | "open the report now" | "open it now" | "open that file" => {
                Some("document_open")
            }
            _ => None,
        };
        if let Some(phase) = phase {
            return Some(json!({"phase":phase,"id":id}));
        }
    }
    let request = parse(t, scoped)?;
    Some(if finalized {
        json!({"phase":"document_task","id":id,"request":request})
    } else {
        json!({"phase":"document_heard","id":id,"folder":request.folder})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(t: &str) -> Request {
        parse(&crate::pilot::normalized(t), false).unwrap()
    }
    #[test]
    fn actual_report_instructions() {
        for (s,terms) in [
            ("Go to my Downloads, open a report and put it in my browser and tell me what you think of it",vec![]),
            ("open my most recent PDF report in my browser from downloads. what stands out?",vec![]),
            ("Go to my downloads and open a network report in my browser and give me your take",vec!["network"]),
            ("Find the August sales report in downloads, open that in a new browser tab and tell me about it",vec!["august","sales"]),
        ]{
            let q=check(s);assert_eq!(q.folder,Folder::Downloads);assert_eq!(q.viewer,Viewer::Browser);assert!(q.review);
            assert_eq!(q.terms,terms);
        }
        let q = check("Open the December invoice PDF from my desktop in Safari");
        assert_eq!(q.folder, Folder::Desktop);
        assert_eq!(q.viewer, Viewer::Safari);
        assert!(!q.review);
        assert_eq!(q.terms, ["december", "invoice"]);
        assert_eq!(
            check("Summarize my latest report in Documents").viewer,
            Viewer::None
        );
    }
    #[test]
    fn no_action_from_negation_or_unrelated_requests() {
        for s in [
            "don't open a report in downloads",
            "send the report from downloads",
            "search a network report",
            "open excel",
            "open this report from downloads and upload it",
            "review an example report",
            "copy the pdf from downloads to desktop",
            "open a website in chrome",
            "create a network report",
            "total the open orders and draft a reply",
        ] {
            assert!(parse(s, false).is_none(), "{s}")
        }
        assert!(parse("review inventory txt and ask first", true).is_none());
        assert!(parse(
            "open the latest report in downloads and ask me first",
            false
        )
        .is_none());
        let t = "open my report in downloads";
        assert_eq!(
            message(t, false, 3, false).unwrap()["phase"],
            "document_heard"
        );
        assert_eq!(
            message(t, false, 3, true).unwrap()["phase"],
            "document_task"
        );
    }
}
