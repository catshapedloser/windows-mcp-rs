//! Session-local, reversible work. Typeahead runs against file names in a
//! folder chosen in the UI. No search queries or results are persisted.
//! Documents are read only for an explicit, completed preview or draft command.
use super::normalized;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::sync::{mpsc, watch};

const FILE_LIMIT: usize = 25_000;
const FOLDER_LIMIT: usize = 2_000;
const MATCH_LIMIT: usize = 5;
const MAX_TEXT: u64 = 512 * 1024;
#[derive(Debug, PartialEq, Eq, Clone, Copy, Default)]
enum Focus {
    #[default]
    Idle,
    Finding,
    AwaitingNote,
    Drafting,
    #[cfg(target_os = "macos")]
    Document,
}
#[derive(Debug, PartialEq)]
enum Command {
    WaitForWords,
    Shorten,
    KeepPreview,
    Find(String),
    Research {
        query: String,
        mode: &'static str,
        newest: bool,
    },
    Report(super::report::Request),
    Save,
    Draft(String),
    Read(usize, &'static str),
    Dismiss,
}
fn strip<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes.iter().find_map(|p| s.strip_prefix(*p))
}
fn request(raw: &str, focus: Focus, finalized: bool, scoped: bool) -> Option<Command> {
    let text = normalized(raw);
    let t = strip(&text, &["hey pilot ", "pilot ", "please "]).unwrap_or(&text);
    // If speech ends between clauses, retain the selected file. No
    // continuation is interpreted without the preceding local selection.
    let t = if focus != Focus::Idle {
        strip(t, &["and then ", "then ", "and "]).unwrap_or(t)
    } else {
        t
    };
    let edit = t
        .rsplit_once(" actually ")
        .map(|p| p.1)
        .or_else(|| strip(t, &["actually ", "instead ", "no use ", "change that to "]));
    let revised = edit
        .unwrap_or(t)
        .trim_end_matches(" instead")
        .trim_end_matches(" please")
        .trim();
    if matches!(
        t,
        "take a note" | "write a note" | "make a note" | "write down" | "draft a note"
    ) {
        return Some(if finalized {
            Command::WaitForWords
        } else {
            Command::KeepPreview
        });
    }
    if focus != Focus::Idle
        && matches!(
            t,
            "make it shorter"
                | "make that shorter"
                | "shorten it"
                | "shorten this"
                | "shorten that"
                | "shorten with"
                | "shorter"
                | "make it briefer"
        )
    {
        return Some(if finalized {
            Command::Shorten
        } else {
            Command::KeepPreview
        });
    }
    if focus != Focus::Idle
        && matches!(
            revised,
            "save this draft"
                | "save the draft"
                | "save my draft"
                | "save a copy"
                | "save this note"
                | "save this report"
        )
    {
        return Some(if finalized {
            Command::Save
        } else {
            Command::KeepPreview
        });
    }
    if scoped {
        if let Some(spec) = super::report::Request::parse(revised) {
            return Some(if finalized {
                Command::Report(spec)
            } else {
                Command::KeepPreview
            });
        }
    }
    let original = strip(
        t,
        &["find ", "search for ", "look for ", "show me ", "search "],
    );
    // A short spoken "find" is sometimes transcribed as "fine". In a
    // user-selected folder it can only start a local filename preview.
    let query = strip(
        revised,
        &[
            "find ",
            "search for ",
            "look for ",
            "show me ",
            "search ",
            "fine ",
        ],
    )
    .or_else(|| {
        edit.filter(|_| focus == Focus::Finding || original.is_some())
            .map(|_| revised.trim_start_matches("use "))
    });
    if scoped {
        if let Some(term) = query.filter(|s| !s.is_empty() && s.len() <= 256) {
            let term = term.trim_start_matches("the ").trim_start_matches("my ");
            if term.split_whitespace().all(|w| {
                matches!(
                    w,
                    "the" | "find" | "search" | "for" | "my" | "show" | "use" | "a"
                )
            }) || term.ends_with(" actually")
                || term.ends_with(" instead of")
            {
                return Some(Command::KeepPreview);
            }
            let (term, newest) = strip(term, &["newest ", "latest ", "most recent "])
                .map_or((term, false), |q| (q, true));
            let parts = term.split_whitespace().collect::<Vec<_>>();
            if let Some(idx) = (1..parts.len()).find(|&i| {
                matches!(
                    parts[i],
                    "summarize" | "summarise" | "draft" | "reply" | "write" | "preview"
                ) && matches!(parts[i - 1], "and" | "then")
            }) {
                let body = parts[..idx].join(" ");
                let query = body
                    .trim_end_matches(" then")
                    .trim_end_matches(" and")
                    .trim();
                if query.is_empty() {
                    return Some(Command::KeepPreview);
                }
                if !finalized {
                    return Some(Command::Find(query.into()));
                }
                let action = &parts[idx..];
                let summary = action
                    .iter()
                    .any(|w| matches!(*w, "summarize" | "summarise"));
                let reply = action
                    .iter()
                    .any(|w| matches!(*w, "reply" | "response" | "replied"));
                let mode = match (summary, reply) {
                    (true, true) => "brief",
                    (true, false) => "summary",
                    (false, true) => "reply",
                    _ if action[0] == "preview" => "preview",
                    _ => return None,
                };
                return Some(Command::Research {
                    query: query.into(),
                    mode,
                    newest,
                });
            }
            if newest && finalized {
                return Some(Command::Research {
                    query: term.into(),
                    mode: "newest",
                    newest: true,
                });
            }
            return Some(Command::Find(term.to_owned()));
        }
    }
    if matches!(
        revised,
        "dismiss" | "close results" | "hide results" | "clear draft"
    ) {
        return finalized.then_some(Command::Dismiss);
    }
    if focus == Focus::Finding {
        let words: Vec<_> = revised.split_whitespace().collect();
        let index = words
            .iter()
            .find_map(|w| match *w {
                "one" | "first" | "1" | "1st" => Some(0),
                "two" | "second" | "2" | "2nd" => Some(1),
                "three" | "third" | "3" | "3rd" => Some(2),
                "four" | "fourth" | "4" | "4th" => Some(3),
                "five" | "fifth" | "5" | "5th" => Some(4),
                _ => None,
            })
            .unwrap_or(0);
        let mode = match words.first().copied() {
            Some("read" | "preview") => Some("preview"),
            Some("summarize" | "summarise")
                if words.iter().any(|w| matches!(*w, "reply" | "response")) =>
            {
                Some("brief")
            }
            Some("summarize" | "summarise") => Some("summary"),
            Some("reply") => Some("reply"),
            // Disambiguate a local unsent draft only with a previous file
            // selection. These variants never imply an action in another app.
            Some("draft" | "drafter" | "write" | "compose")
                if words
                    .iter()
                    .take(4)
                    .any(|w| matches!(*w, "reply" | "replied" | "response")) =>
            {
                Some("reply")
            }
            _ => None,
        };
        if let Some(mode) = mode {
            return finalized.then_some(Command::Read(index, mode));
        }
    }
    // Preserve names, spelling and punctuation in dictated drafts.
    let mut original = raw.trim();
    for prefix in ["hey pilot ", "pilot ", "please "] {
        if original
            .get(..prefix.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(prefix))
        {
            original = original[prefix.len()..].trim_start();
        }
    }
    let mut prefixes = vec![
        "take a note ",
        "make a note ",
        "write a note ",
        "draft a note ",
        "note that ",
        "write down ",
        "draft saying ",
    ];
    if focus == Focus::Drafting {
        prefixes.extend([
            "actually ",
            "change that to ",
            "change that too ",
            "change it to ",
            "change it too ",
        ]);
    }
    for prefix in prefixes {
        let prefix = prefix.trim_end();
        if original
            .get(..prefix.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(prefix))
            && original[prefix.len()..].starts_with([' ', ',', ':', '.'])
        {
            let mut body = original[prefix.len()..]
                .trim_start_matches([' ', ',', ':', '.'])
                .trim();
            if let Some((i, _)) = body
                .to_ascii_lowercase()
                .rmatch_indices(" actually ")
                .next()
            {
                body = body[i + 10..].trim();
            }
            if !body.is_empty() {
                return Some(Command::Draft(body.to_owned()));
            }
        }
    }
    if focus == Focus::AwaitingNote && !original.is_empty() {
        return Some(Command::Draft(original.to_owned()));
    }
    None
}

struct Item {
    relative: PathBuf,
    key: String,
}
struct Index {
    root: PathBuf,
    files: Vec<Item>,
    incomplete: bool,
}
impl Index {
    fn read(root: PathBuf, cancelled: impl Fn() -> bool) -> Result<Self, &'static str> {
        if !root.is_absolute() || root.is_symlink() || !root.is_dir() {
            return Err("Choose a local folder");
        }
        let root = std::fs::canonicalize(root).map_err(|_| "Cannot open folder")?;
        if root.parent().is_none() {
            return Err("Choose a smaller folder");
        }
        let mut dirs = vec![(PathBuf::new(), 0)];
        let mut files = Vec::new();
        let mut folders = 0usize;
        let mut incomplete = false;
        'folders: while let Some((rel, depth)) = dirs.pop() {
            if cancelled() {
                return Err("Cancelled");
            }
            folders += 1;
            if folders > FOLDER_LIMIT {
                incomplete = true;
                break;
            }
            let Ok(iter) = std::fs::read_dir(root.join(&rel)) else {
                if depth == 0 {
                    return Err("Folder permission needed");
                }
                incomplete = true;
                continue;
            };
            for ent in iter.flatten() {
                if cancelled() {
                    return Err("Cancelled");
                }
                let name = ent.file_name();
                let Some(s) = name.to_str() else { continue };
                if s.starts_with('.') || s.starts_with("~$") || s.chars().any(char::is_control) {
                    continue;
                }
                let Ok(kind) = ent.file_type() else {
                    incomplete = true;
                    continue;
                };
                if kind.is_dir() {
                    if matches!(
                        s,
                        "node_modules" | "target" | "Library" | "Caches" | "DerivedData"
                    ) || s.ends_with(".app")
                        || s.ends_with(".photoslibrary")
                    {
                        continue;
                    }
                    if depth < 8 && dirs.len() + folders < FOLDER_LIMIT {
                        dirs.push((rel.join(&name), depth + 1));
                    } else {
                        incomplete = true;
                    }
                } else if kind.is_file() {
                    let relative = rel.join(&name);
                    if relative.as_os_str().len() > 1900 {
                        continue;
                    }
                    files.push(Item {
                        relative,
                        key: normalized(s),
                    });
                    if files.len() >= FILE_LIMIT {
                        incomplete = true;
                        break 'folders;
                    }
                }
            }
        }
        Ok(Self {
            root,
            files,
            incomplete,
        })
    }
    fn search(&self, query: &str) -> (usize, Vec<usize>) {
        let words: Vec<_> = query
            .split_whitespace()
            .filter(|s| {
                !matches!(
                    *s,
                    "my" | "the" | "files" | "file" | "a" | "all" | "about" | "for"
                )
            })
            .filter(|s| !s.is_empty())
            .take(12)
            .collect();
        if words.is_empty() {
            return (0, vec![]);
        }
        let mut best = Vec::with_capacity(MATCH_LIMIT + 1);
        let mut total = 0;
        for (i, entry) in self.files.iter().enumerate() {
            if !words.iter().all(|w| entry.key.contains(w)) {
                continue;
            }
            total += 1;
            let rank = (
                !entry.key.starts_with(query),
                !entry.key.contains(query),
                entry.key.len(),
                &entry.relative,
                i,
            );
            let at = best.partition_point(|v| *v < rank);
            if at < MATCH_LIMIT {
                best.insert(at, rank);
                best.truncate(MATCH_LIMIT);
            }
        }
        (total, best.into_iter().map(|r| r.4).collect())
    }

    fn report(&self, spec: &super::report::Request) -> Result<Value, String> {
        if self.incomplete {
            return Err("Choose a smaller folder to verify every match".into());
        }
        let mut choices = self.files.iter().filter(|f| {
            let ext = f
                .relative
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            (ext.eq_ignore_ascii_case("csv") || ext.eq_ignore_ascii_case("tsv"))
                && spec
                    .query
                    .split_whitespace()
                    .all(|word| f.key.contains(word))
        });
        let file = choices
            .next()
            .ok_or("Choose a folder with a matching CSV or TSV")?;
        if choices.next().is_some() {
            return Err("Several tables match. Say more of the file name".into());
        }
        let path = self.root.join(&file.relative);
        if std::fs::canonicalize(&path).as_ref().ok() != Some(&path) {
            return Err("File moved. Choose the folder again".into());
        }
        let mut v = super::report::read(&path, &spec.status, spec.draft)?;
        v["phase"] = json!("report");
        v["name"] = json!(file.relative);
        Ok(v)
    }

    fn newest(&self, query: &str) -> Result<usize, &'static str> {
        if self.incomplete {
            return Err("Choose a smaller folder to verify the newest file");
        }
        let mut top = None;
        let mut tied = false;
        let terms = query
            .split_whitespace()
            .filter(|s| {
                !matches!(
                    *s,
                    "my" | "the" | "file" | "files" | "a" | "all" | "for" | "about"
                )
            })
            .collect::<Vec<_>>();
        if terms.is_empty() {
            return Err("Say part of the file name");
        }
        for (i, f) in self.files.iter().enumerate() {
            if !terms.iter().all(|w| f.key.contains(w)) {
                continue;
            }
            let path = self.root.join(&f.relative);
            if std::fs::canonicalize(&path).as_ref().ok() != Some(&path) {
                return Err("File moved. Choose the folder again");
            }
            let time = path
                .metadata()
                .and_then(|m| m.modified())
                .map_err(|_| "Cannot check file dates")?;
            match top {
                Some((stamp, _)) if stamp > time => (),
                Some((stamp, _)) if stamp == time => tied = true,
                _ => {
                    tied = false;
                    top = Some((time, i))
                }
            }
        }
        if tied {
            return Err("Two files share the latest date. Choose one by name");
        }
        top.map(|(_, i)| i).ok_or("Choose a matching file")
    }

    fn document(&self, i: usize) -> Result<(String, String, bool), &'static str> {
        use std::io::Read;
        let item = self.files.get(i).ok_or("Pick an existing result")?;
        let name = item.relative.to_string_lossy().into_owned();
        if !matches!(
            item.relative
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "txt" | "md" | "csv" | "tsv" | "log" | "rst"
        ) {
            return Err("Choose a text file, CSV or Markdown");
        }
        let file = self.root.join(&item.relative);
        let path = std::fs::canonicalize(&file).map_err(|_| "File moved. Refresh the folder")?;
        if path != file || !path.starts_with(&self.root) {
            return Err("The selected path changed");
        }
        let file = std::fs::File::open(&path).map_err(|_| "Cannot open file")?;
        let m = file.metadata().map_err(|_| "Cannot check file")?;
        if !m.is_file() || m.len() > MAX_TEXT {
            return Err("Choose text under 512 KB");
        }
        let mut buf = String::new();
        file.take(MAX_TEXT + 1)
            .read_to_string(&mut buf)
            .map_err(|_| "Choose a UTF8 text file")?;
        if buf.contains('\0') || buf.is_empty() || buf.len() as u64 > MAX_TEXT {
            return Err("No readable text");
        }
        let content: String = buf.chars().take(6000).collect();
        let clipped = content.len() < buf.len();
        Ok((name, content, clipped))
    }
}
type Inventory = Result<Arc<Index>, &'static str>;
type Sink = mpsc::Sender<(u64, Value)>;
pub struct Desk {
    focus: Focus,
    catalog: Option<watch::Receiver<Option<Inventory>>>,
    generation: Arc<AtomicU64>,
    folder: Arc<AtomicU64>,
    current: String,
    latest: bool,
    last_result: Option<(u64, String, bool)>,
    armed: Option<Instant>,
    output: Sink,
}
impl Drop for Desk {
    fn drop(&mut self) {
        self.folder.fetch_add(1, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}
impl Desk {
    pub fn new(output: Sink) -> Self {
        Self {
            focus: Focus::Idle,
            catalog: None,
            generation: Default::default(),
            folder: Default::default(),
            current: String::new(),
            latest: false,
            last_result: None,
            armed: None,
            output,
        }
    }
    pub fn current(&self, generation: u64) -> bool {
        generation == self.generation.load(Ordering::Acquire)
    }
    pub fn cancel(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.focus = Focus::Idle;
        self.current.clear();
        self.last_result = None;
        self.armed = None;
    }
    #[cfg(target_os = "macos")]
    pub fn document(&mut self, phase: &str) -> bool {
        match phase {
            "document_task" => {
                self.cancel();
                self.focus = Focus::Document;
            }
            "document_heard" => {}
            _ if self.focus != Focus::Document => return false,
            _ => {}
        }
        true
    }
    pub fn scope(&mut self, root: Option<PathBuf>) {
        self.cancel();
        let folder = self.folder.clone();
        let revision = folder.fetch_add(1, Ordering::AcqRel) + 1;
        let ticket = self.generation.load(Ordering::Acquire);
        let tx = self.output.clone();
        let Some(path) = root else {
            self.catalog = None;
            let _ = tx.try_send((
                ticket,
                json!({"phase":"scope","detail":"Folder released","count":0}),
            ));
            return;
        };
        let (send, watch) = watch::channel(None);
        self.catalog = Some(watch);
        tokio::task::spawn_blocking(move || {
            let now = Instant::now();
            let result =
                Index::read(path, || folder.load(Ordering::Acquire) != revision).map(Arc::new);
            let item = match &result {
                Ok(index) => {
                    json!({"phase":"scope","detail":"Folder ready","count":index.files.len(),"limited":index.incomplete,"elapsed_us":now.elapsed().as_micros()})
                }
                Err(reason) => json!({"phase":"failed","detail":reason}),
            };
            send.send_replace(Some(result));
            let _ = tx.try_send((ticket, item));
        });
    }
    pub fn handle(&mut self, raw: &str, id: u64, finalized: bool) -> bool {
        if self.armed.is_some_and(|t| t.elapsed().as_secs() > 20) {
            self.cancel();
        }
        let Some(cmd) = request(raw, self.focus, finalized, self.catalog.is_some()) else {
            return false;
        };
        if cmd == Command::KeepPreview {
            return true;
        }
        let stamp = (
            id,
            if let Command::Find(term) = &cmd {
                format!("query:{term}")
            } else {
                raw.to_string()
            },
            finalized,
        );
        if self.last_result.as_ref() == Some(&stamp) {
            return true;
        }
        self.last_result = Some(stamp);
        let now = Instant::now();
        let ticket = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let revision = self.generation.clone();
        let tx = self.output.clone();
        let mut table = None;
        let mut singular = false;
        let (index, mode) = match cmd {
            Command::Save => {
                let _ = tx.try_send((ticket, json!({"phase":"save_draft","id":id})));
                return true;
            }
            Command::Report(spec) => {
                self.armed = None;
                self.focus = Focus::Drafting;
                self.current.clear();
                self.latest = false;
                table = Some(spec);
                (0, "report")
            }
            Command::Research {
                query,
                mode,
                newest,
            } => {
                self.armed = None;
                self.focus = Focus::Finding;
                self.current = query;
                self.latest = newest;
                singular = true;
                (0, mode)
            }
            Command::KeepPreview => return true,
            Command::Shorten => {
                let _ = tx.try_send((ticket, json!({"phase":"shorten","id":id})));
                return true;
            }
            Command::WaitForWords => {
                self.focus = Focus::AwaitingNote;
                self.armed = Some(Instant::now());
                let _ = tx.try_send((ticket, json!({"phase":"note_ready","id":id})));
                return true;
            }
            Command::Dismiss => {
                self.focus = Focus::Idle;
                self.current.clear();
                let _ = tx.try_send((ticket, json!({"phase":"dismissed","id":id})));
                return true;
            }
            Command::Draft(body) => {
                if finalized || self.focus != Focus::AwaitingNote {
                    self.armed = None;
                    self.focus = Focus::Drafting;
                }
                let _=tx.try_send((ticket,json!({"phase":"draft","body":body,"id":id,"final":finalized,"elapsed_us":now.elapsed().as_micros()})));
                return true;
            }
            Command::Find(q) => {
                self.armed = None;
                self.focus = Focus::Finding;
                self.current = q;
                self.latest = false;
                (0, "search")
            }
            Command::Read(i, m) => (i, m),
        };
        let Some(mut catalog) = self.catalog.clone() else {
            return false;
        };
        let query = self.current.clone();
        let latest = self.latest;
        tokio::spawn(async move {
            let index_ready = catalog
                .wait_for(|v| v.is_some())
                .await
                .ok()
                .and_then(|v| v.clone());
            if revision.load(Ordering::Acquire) != ticket {
                return;
            }
            let Some(Ok(data)) = index_ready else {
                let _ = tx.try_send((
                    ticket,
                    json!({"phase":"failed","detail":"Choose the folder again"}),
                ));
                return;
            };
            let _=tokio::task::spawn_blocking(move||{
                if revision.load(Ordering::Acquire)!=ticket{return;}
                let mut response=(||->Result<Value,String>{
                if let Some(spec)=table{return data.report(&spec)}
                let (total,items)=if latest{(1,vec![data.newest(&query)?])}else{data.search(&query)};
                if singular && !latest && (data.incomplete || total>1){
                    return Err("Several files may match. Pick one or ask for the latest".into())
                }
                Ok(if mode=="search" || mode=="newest" {
                    let names:Vec<_>=items.iter().map(|&i|data.files[i].relative.to_string_lossy()).collect();
                    json!({"phase":"results","query":query,"count":total,"limited":data.incomplete,"items":names,"final":finalized})
                }else if let Some(i)=items.get(index){
                    match data.document(*i){
                        Ok((name,body,clipped))=>json!({"phase":"document","name":name,"body":body,"mode":mode,"clipped":clipped}),
                        Err(detail)=>json!({"phase":"failed","detail":detail}),
                    }
                }else{json!({"phase":"failed","detail":"Choose a matching file"})})
                })().unwrap_or_else(|detail|json!({"phase":"failed","detail":detail}));
                response["elapsed_us"]=json!(now.elapsed().as_micros());
                response["id"]=json!(id);
                if revision.load(Ordering::Acquire)==ticket{
                    let _=tx.try_send((ticket,response));
                }
            }).await;
        });
        true
    }
    pub fn selected_folder(&self) -> Option<PathBuf> {
        let index = self.catalog.as_ref()?.borrow();
        Some(index.as_ref()?.as_ref().ok()?.root.clone())
    }
    pub fn has_focus(&self) -> bool {
        self.focus != Focus::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reverses_without_another_command_verb() {
        assert_eq!(
            request(
                "Find scanner, actually printer instead",
                Focus::Finding,
                false,
                true
            ),
            Some(Command::Find("printer".into()))
        );
        assert_eq!(
            request("actually, the invoice", Focus::Finding, false, true),
            Some(Command::Find("invoice".into()))
        );
        assert_eq!(
            request("draft a reply to the second", Focus::Finding, false, true),
            None
        );
        assert_eq!(
            request("draft a reply to the second", Focus::Finding, true, true),
            Some(Command::Read(1, "reply"))
        );
        assert_eq!(request("Find equipment", Focus::Idle, true, false), None);
        assert_eq!(
            request("Take a note Fix Unit 42.", Focus::Idle, true, false),
            Some(Command::Draft("Fix Unit 42.".into()))
        );
    }
    #[test]
    #[cfg(target_os = "macos")]
    fn document_followups_require_the_document_and_share_focus() {
        let (tx, _) = mpsc::channel(5);
        let mut d = Desk::new(tx);
        assert!(!d.document("document_reply"));
        assert!(d.document("document_heard"));
        assert!(!d.has_focus());
        assert!(d.document("document_task"));
        assert!(d.document("document_reply"));
        assert_eq!(
            request("make it shorter", d.focus, true, false),
            Some(Command::Shorten)
        );
        assert_eq!(
            request("save the draft", d.focus, true, false),
            Some(Command::Save)
        );
        d.cancel();
        assert!(!d.document("document_highlight"));
    }
    #[test]
    fn partial_fillers_do_not_erase_the_old_result() {
        for raw in [
            "Find the scanner, actually",
            "Find scanner actually find the",
            "actually use",
        ] {
            assert_eq!(
                request(raw, Focus::Finding, false, true),
                Some(Command::KeepPreview)
            );
        }
        assert_eq!(
            request("Take a note.", Focus::Idle, true, false),
            Some(Command::WaitForWords)
        );
        assert_eq!(
            request("Confirm stock", Focus::AwaitingNote, false, false),
            Some(Command::Draft("Confirm stock".into()))
        );
        assert_eq!(
            request("Take a note, confirm stock.", Focus::Idle, false, false),
            Some(Command::Draft("confirm stock.".into()))
        );
    }
    #[test]
    fn one_request_can_read_and_write_without_uncommitted_speech() {
        for (phrase, mode, newest) in [
            (
                "Find the latest scanner and summarize it then draft a reply",
                "brief",
                true,
            ),
            ("Find the scanner and draft a response", "reply", false),
            ("Find scanner then summarize that", "summary", false),
        ] {
            assert_eq!(
                request(phrase, Focus::Idle, false, true),
                Some(Command::Find("scanner".into()))
            );
            assert_eq!(
                request(phrase, Focus::Idle, true, true),
                Some(Command::Research {
                    query: "scanner".into(),
                    mode,
                    newest
                })
            );
            assert_eq!(request(phrase, Focus::Idle, true, false), None);
        }
        assert_eq!(
            request(
                "Then summarize it and draft a response.",
                Focus::Finding,
                true,
                true
            ),
            Some(Command::Read(0, "brief"))
        );
        assert_eq!(
            request(
                "Then summarize it and draft a response.",
                Focus::Idle,
                true,
                true
            ),
            None
        );
        assert_eq!(
            request("Save a copy", Focus::Drafting, false, true),
            Some(Command::KeepPreview)
        );
        assert_eq!(
            request("Save a copy", Focus::Drafting, true, true),
            Some(Command::Save)
        );
        assert!(matches!(
            request("Total the open parts requests", Focus::Idle, true, true),
            Some(Command::Report(_))
        ));
    }
    #[test]
    fn tables_require_one_match_and_newest_checks_all_entries() {
        let tmp = std::env::temp_dir().join(crate::util::rand_token(12));
        std::fs::create_dir_all(&tmp).unwrap();
        let spec =
            super::super::report::Request::parse("total the open parts requests and draft a reply")
                .unwrap();
        for n in 1..=12 {
            let p = tmp.join(format!("parts {n}.csv"));
            std::fs::write(&p, include_bytes!("../../tests/mac/parts-requests.csv")).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000 + n * 60),
                )
                .unwrap();
            if n == 1 {
                let table = Index::read(tmp.clone(), || false)
                    .unwrap()
                    .report(&spec)
                    .unwrap();
                assert_eq!(table["highest"]["id"], "P416");
                assert_eq!(table["total_cents"], 53309);
            }
        }
        let idx = Index::read(tmp.clone(), || false).unwrap();
        assert!(idx.report(&spec).is_err());
        assert_eq!(
            idx.document(idx.newest("parts").unwrap()).unwrap().0,
            "parts 12.csv"
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }
    #[test]
    fn only_selected_non_hidden_regular_files() {
        let tmp = std::env::temp_dir().join(crate::util::rand_token(12));
        std::fs::create_dir_all(&tmp).unwrap();
        for f in [
            "Printer startup.md",
            "Scanner.txt",
            ".printer secret",
            "The old Printer.txt",
        ] {
            std::fs::write(tmp.join(f), "Ticket 42").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.join("Scanner.txt"), tmp.join("PrinterLink.txt")).unwrap();
        let idx = Index::read(tmp.clone(), || false).unwrap();
        assert_eq!(idx.files.len(), 3);
        let (n, rows) = idx.search("printer");
        assert_eq!(n, 2);
        assert_eq!(idx.document(rows[0]).unwrap().0, "Printer startup.md");
        assert_eq!(idx.search("unknown").0, 0);
        std::fs::remove_dir_all(tmp).unwrap();
    }
}

/// Read one requested file or matching names inside the user's selected folder.
/// The caller validates the current instruction before calling and checks the result.
#[cfg(target_os = "macos")]
pub async fn cloud_preview(
    folder: PathBuf,
    term: String,
    search: bool,
) -> Result<String, &'static str> {
    tokio::task::spawn_blocking(move || {
        let index = Index::read(folder, || crate::interrupt::global().is_aborted())?;
        let content = if search {
            let (_, ids) = index.search(&normalized(&term));
            ids.iter()
                .map(|&i| index.files[i].relative.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            let id = index
                .files
                .iter()
                .position(|item| item.relative == std::path::Path::new(&term))
                .ok_or("Choose an existing file")?;
            index.document(id)?.1
        };
        Ok(content.chars().take(3500).collect())
    })
    .await
    .map_err(|_| "Unable to read selection")?
}
