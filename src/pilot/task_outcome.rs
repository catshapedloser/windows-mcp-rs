//! A completed model response is evidence of an answer only. Actual operations
//! must be backed by a receipt from the local tool that performed them.
use serde_json::Value;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Goal {
    Open,
    Read,
    Storage,
    Clean,
    Draw,
    Edit,
    Guide,
    Mark,
    Create,
}
#[derive(Default, Debug, PartialEq)]
enum Observation {
    #[default]
    Ordinary,
    Waiting,
    Changed,
    Ended,
}
#[derive(Default, Debug)]
pub(super) struct Outcome {
    watch: Observation,
    required: Vec<Goal>,
    done: Vec<Goal>,
    refused: bool,
    failed: bool,
    source_requested: bool,
    changed: bool,
    looked: bool,
    machine: super::task_state::TaskMachine,
}
use super::language::direction;
fn words_in(s: &str, options: &[&str]) -> bool {
    s.split_whitespace().any(|w| options.contains(&w))
}
pub(super) fn target_mark(s: &str) -> bool {
    words_in(
        s,
        &[
            "point",
            "highlight",
            "mark",
            "annotate",
            "circle",
            "outline",
            "label",
        ],
    ) && (words_in(
        s,
        &[
            "screen", "window", "button", "buttons", "control", "tap", "field", "icon", "key",
            "slider", "checkbox", "menu", "sidebar", "click",
        ],
    ) || s.contains(" check box"))
}
pub(super) fn calculate_in_app(s: &str) -> bool {
    words_in(s, &["calculator"])
        && !target_mark(s)
        && ![
            "how ",
            "why ",
            "what does ",
            "tell me how ",
            "explain ",
            "where ",
        ]
        .iter()
        .any(|w| s.starts_with(w))
        && !words_in(
            s,
            &[
                "read",
                "inspect",
                "where",
                "highlight",
                "guide",
                "explain",
                "tutorial",
                "example",
                "never",
                "don't",
                "not",
            ],
        )
        && (words_in(
            s,
            &[
                "calculate",
                "recalculate",
                "compute",
                "multiply",
                "divide",
                "split",
                "subtract",
                "add",
                "increase",
                "decrease",
                "convert",
                "press",
                "tap",
                "click",
                "enter",
                "times",
                "plus",
                "minus",
                "halve",
                "double",
                "triple",
                "square",
                "solve",
                "evaluate",
            ],
        ) || s
            .split_whitespace()
            .filter(|w| w.bytes().all(|c| c.is_ascii_digit()))
            .count()
            >= 2)
}
/// The reply itself says the task was not done.
/// The reply itself says it could not. The person is shown those words,
/// which say why, while this stays the recorded verdict.
pub const REFUSED: &str = "The agent could not do this and nothing changed.";
fn refusal(text: &str) -> bool {
    let t = super::normalized(text);
    [
        "i couldn't", "i could not", "i can't", "i cannot", "i wasn't able", "i was not able",
        "i'm unable", "i am unable", "i don't have access", "i do not have access",
        "nothing was changed", "no changes were made", "no files were changed", "nothing was saved",
    ]
    .iter()
    .any(|p| t.contains(p))
}
// A refusal in ordinary prose must not raise a provider's success score
// simply because a request missed an application-specific route. Preserve
// ordinary explanations and invitations to discuss source code.
fn unverified_operation(text: &str) -> bool {
    let t = super::normalized(text);
    let mentions = |phrases: &[&str]| phrases.iter().any(|p| t.contains(p));
    let host = mentions(&[
        "local helper",
        "missing helper",
        "helper is",
        "helper isn't",
        "control host",
        "desktop bridge",
        "mac control helper",
        "pilot's helper",
        "computer control service",
    ]);
    let cannot = mentions(&[
        "can't",
        "cannot",
        "couldn't",
        "unable",
        "isn't available",
        "not available",
        "didn't",
        "could not",
        "wasn't able",
        "blocked",
        "missing",
        "unavailable",
        "unconfirmed",
        "couldn t",
        "can t",
    ]);
    let action = mentions(&[
        "couldn't verify the",
        "could not verify the",
        "i couldn't open",
        "i can't open",
        "i can't control",
        "i couldn't control",
        "i can't edit",
        "i couldn't edit",
        "i couldn't change",
        "i couldn't save",
        "i can't save",
        "i can't access",
        "i couldn't access",
        "unable to edit",
        "unable to open",
        "i couldn't update",
        "i can't update",
        "i couldn't apply",
        "i can't apply",
        "i couldn't write",
        "i can't write",
        "i can't delete",
        "i couldn't clear",
        "i couldn't draw",
        "i can't draw",
    ]);
    let app = mentions(&[
        "textedit",
        "excel",
        "this window",
        "the window",
        "the document",
        "the workbook",
        "that file",
        "the file",
        "drawing app",
        " pilot",
        "the app",
        "your mac",
        "calculator",
        "the screen",
    ]);
    let blocked_control = mentions(&[
        "controls",
        "the button",
        "the toolbar",
        "this window",
        "the selected window",
    ]) && mentions(&[
        "i couldn't",
        "i could not",
        "i can't",
        "i cannot",
        "i wasn't able",
        "i was unable",
        "wasn't confirmed",
    ]);
    cannot && (host || (app && action) || blocked_control)
}
/// Words that start a request without asking for anything (already lowercase and
/// punctuation-free, as `normalized` leaves them). "go", "try", "right click" style
/// verbs, negations and question words are deliberately NOT here.
const LEAD_INS: &[&str] = &[
    "ok", "okay", "so", "um", "umm", "uh", "uhh", "well", "alright", "yo", "hi", "hello", "hey",
    "sure", "also", "quickly", "next", "first", "let's", "lets", "now", "just", "please", "pilot",
    "like", "right", "anyway", "cool", "yeah", "yep", "maybe", "mind", "mm", "hmm", "er", "listen",
    "look", "basically", "honestly", "oh", "ah", "fine", "great", "perfect", "then", "kindly",
    "zzclause",
];

/// Sounds people make while thinking. They carry no meaning, so they are dropped
/// wherever they fall ("fire er fire up Pages").
const HESITATIONS: &[&str] = &["er", "erm", "uh", "uhh", "um", "umm", "mm", "hm", "hmm"];

/// Words that start the next step of a request. A step may begin with filler too.
const JOINERS: &[&[&str]] = &[
    &["zzclause"],
    &["and"],
    &["then"],
    &["plus"],
    &["after", "that"],
    &["once", "that", "is", "done"],
    &["when", "that", "finishes"],
    &["followed", "by"],
    &["next", "up"],
    &["as", "soon", "as", "that", "loads"],
    &["before", "moving", "on", "to"],
    &["right", "after"],
    &["along", "with"],
];

/// Polite wrappers that start a question word but still ask for the action.
const POLITE_STARTS: &[&str] =
    &[
        "how about you ",
        "why not ",
        "if you can ",
        "if you could ",
        "if you would ",
        "mind if you ",
        "be a pal and ",
        "would it be possible to ",
        "i'd appreciate it if you'd ",
        "if it's not too much trouble ",
        "go and ",
        "help me out and ",
        "could we get you to ",
        "is there any way you can ",
        "let's have you ",
    ];

/// Openers of several words that ask for nothing by themselves.
const LEAD_PHRASES: &[&[&str]] = &[
    &["all", "right"],
    &["i", "want", "to"],
    &["let", "us"],
    &["try", "to"],
    &["would", "you", "mind"],
    &["do", "you", "mind"],
    &["one", "sec"],
    &["hold", "on"],
    &["i", "guess"],
    &["you", "know"],
    &["any", "chance", "you", "could"],
    &["i", "was", "hoping", "you", "could"],
    &["i", "would", "love", "it", "if", "you", "would"],
    &["if", "you", "can"],
    &["if", "you", "could"],
    &["do", "me", "a", "favor", "and"],
    &["you", "should"],
    &["you", "might", "want", "to"],
    &["how", "about", "you"],
    &["why", "not"],
    &["i", "think", "you", "should"],
    &["feel", "free", "to"],
];

/// How many words come before the first real one, and whether that word may be
/// an "-ing" form ("would you mind launching Safari"). "right click" keeps its
/// "right": it names the click, it is not filler.
fn lead_len(terms: &[&str]) -> (usize, bool) {
    let mut i = 0;
    let mut gerund = false;
    loop {
        let rest = &terms[i..];
        if let Some(p) = LEAD_PHRASES.iter().find(|p| rest.starts_with(p)) {
            gerund |= p.last() == Some(&"mind");
            i += p.len();
            continue;
        }
        match rest.first() {
            Some(&w)
                if LEAD_INS.contains(&w)
                    && !(w == "right" && matches!(rest.get(1), Some(&"click" | &"clicking"))) =>
            {
                gerund |= w == "mind";
                i += 1;
            }
            _ => return (i, gerund),
        }
    }
}

/// The words of a request without the sounds of thinking and without stutters.
fn spoken_words(s: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for w in s.split_whitespace() {
        if HESITATIONS.contains(&w) || (w.len() > 2 && out.last() == Some(&w)) {
            continue;
        }
        out.push(w);
    }
    without_polite_asks(out)
}

/// Polite wrappers that ask for the action ("could you", "go ahead and"). The head of
/// the line is trimmed elsewhere; this trims them where filler or a comma came first
/// ("um, could you open Pages"). A word like "how" in front keeps them: that is a question.
fn without_polite_asks(words: Vec<&str>) -> Vec<&str> {
    const ASKS: &[&[&str]] = &[
        &["can", "you"],
        &["could", "you"],
        &["would", "you"],
        &["will", "you"],
        &["i", "need", "you", "to"],
        &["i", "want", "you", "to"],
        &["i", "would", "like", "you", "to"],
        &["i'd", "like", "you", "to"],
        &["go", "ahead", "and"],
    ];
    let mut out: Vec<&str> = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let after_filler = match out.last() {
            None => true,
            Some(w) => LEAD_INS.contains(w) || matches!(*w, "and" | "then"),
        };
        match ASKS.iter().find(|a| words[i..].starts_with(a)) {
            Some(a) if after_filler => i += a.len(),
            _ => {
                out.push(words[i]);
                i += 1;
            }
        }
    }
    out
}

/// Where each step of the request starts (the first word after any filler), and
/// whether that word may be an "-ing" form.
fn step_starts(terms: &[&str]) -> Vec<(usize, bool)> {
    let (lead, gerund) = lead_len(terms);
    let mut out = vec![(lead, gerund)];
    for j in 0..terms.len() {
        for pat in JOINERS {
            if !terms[j..].starts_with(pat) || j + pat.len() >= terms.len() {
                continue;
            }
            let from = j + pat.len();
            let (l, g) = lead_len(&terms[from..]);
            let idx = from + l;
            if !out.iter().any(|&(i, _)| i == idx) {
                out.push((idx, g || matches!(pat.first(), Some(&"followed") | Some(&"along"))));
            }
        }
    }
    out
}

/// The plain verb for an "-ing" form of the verbs this file scans for.
fn plain_verb(w: &str) -> &str {
    match w {
        "opening" => "open",
        "launching" => "launch",
        "starting" => "start",
        "bringing" => "bring",
        "drawing" => "draw",
        "sketching" => "sketch",
        "changing" => "change",
        "clicking" => "click",
        "moving" => "move",
        "renaming" => "rename",
        "editing" => "edit",
        "filling" => "fill",
        "typing" => "type",
        "pressing" => "press",
        "switching" => "switch",
        "updating" => "update",
        "saving" => "save",
        "selecting" => "select",
        "pasting" => "paste",
        "dragging" => "drag",
        "scrolling" => "scroll",
        "closing" => "close",
        "resizing" => "resize",
        "inserting" => "insert",
        "setting" => "set",
        "enabling" => "enable",
        "disabling" => "disable",
        "exporting" => "export",
        "copying" => "copy",
        "adding" => "add",
        "cleaning" => "clean",
        "clearing" => "clear",
        "toggling" => "toggle",
        "picking" => "pick",
        "choosing" => "choose",
        "zooming" => "zoom",
        "hitting" => "hit",
        "tapping" => "tap",
        "ticking" => "tick",
        "unticking" => "untick",
        "deleting" => "delete",
        "duplicating" => "duplicate",
        "rotating" => "rotate",
        "cropping" => "crop",
        "minimizing" => "minimize",
        "maximizing" => "maximize",
        "doodling" => "doodle",
        "loading" => "load",
        other => other,
    }
}
impl Outcome {
    pub fn new(raw: &str) -> Self {
        let line = super::normalized(raw);
        let s = direction(&line);
        let s = s
            .strip_prefix("try again ")
            .or_else(|| s.strip_prefix("please retry "))
            .unwrap_or(s);
        let s = POLITE_STARTS.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
        let mut out = Self {
            source_requested: words_in(
                s,
                &["json", "schema", "source", "code", "format", "syntax"],
            ) && !words_in(
                s,
                &[
                    "draw", "paint", "edit", "modify", "open", "click", "apply", "create", "save",
                ],
            ),
            machine: super::task_state::TaskMachine::running(),
            ..Default::default()
        };
        if [
            "how ",
            "why ",
            "what ",
            "which ",
            "explain ",
            "tell me how ",
            "where ",
            "when ",
            "if ",
            "don't ",
            "do not ",
            "never ",
            "is ",
            "give me instructions ",
            "help me ",
        ]
        .iter()
        .any(|p| s.starts_with(p))
        {
            return out;
        }
        let has = |key: &str| s.split(' ').any(|w| w == key);
        // The words, with every comma kept as a marker word: each comma-led clause
        // ("real quick, open Pages") may start a step, and filler skips as before.
        let scan_line = super::normalized(&raw.replace([',', ';'], " zzclause "));
        let scan = direction(&scan_line);
        let scan = scan
            .strip_prefix("try again ")
            .or_else(|| scan.strip_prefix("please retry "))
            .unwrap_or(scan);
        let scan = POLITE_STARTS.iter().find_map(|p| scan.strip_prefix(p)).unwrap_or(scan);
        let terms = spoken_words(scan);
        // Spoken and typed requests often start with filler ("ok open Pages", "so
        // first open Pages"). The first real word is the verb, as if the filler
        // were not there. Negations and question words are not filler, so they
        // still stop the scan.
        for (i, gerund) in step_starts(&terms) {
            let Some(&said) = terms.get(i) else { continue };
        let bare = |n: usize| {
            !matches!(
                terms.get(i + n),
                None | Some(
                    &("a" | "an" | "the" | "this" | "that" | "these" | "those" | "my" | "your"
                        | "our" | "it" | "them" | "some" | "any" | "all" | "every" | "each"
                        | "one" | "to" | "how" | "what" | "why" | "where" | "which" | "when"
                        | "if" | "whether")
                )
            )
        };
            let verb = if gerund { plain_verb(said) } else { said };
            let goal = match verb {
                "pull" | "fire" | "boot" if terms.get(i + 1) == Some(&"up") => Goal::Open,
                "jump" | "head" if terms.get(i + 1) == Some(&"to") => Goal::Open,
                "pop" if terms.get(i + 1) == Some(&"open") => Goal::Open,
                // A bare name follows ("run Calendar"); a determiner or a question word
                // means something else ("run the tests", "show me how").
                "run" | "display" | "access" if bare(1) => Goal::Open,
                "show" if terms.get(i + 1) == Some(&"me") && bare(2) => Goal::Open,
                "take" if terms.get(i + 1) == Some(&"me") && terms.get(i + 2) == Some(&"to") => {
                    Goal::Open
                }
                "navigate" if terms.get(i + 1) == Some(&"to") => Goal::Open,
                "check" if terms.get(i + 1) == Some(&"off") => Goal::Edit,
                "load" => Goal::Open,
                "get" if terms.get(i + 1) == Some(&"into") => Goal::Open,
                "switch"
                    if terms.get(i + 1) == Some(&"to")
                        && !["mode", "tab", "view", "theme", "dark", "light"]
                            .iter()
                            .any(|k| has(k)) =>
                {
                    Goal::Open
                }
                "turn" if matches!(terms.get(i + 1), Some(&"on" | &"off")) => Goal::Edit,
                "open" | "launch" | "start" | "bring"
                    if !matches!(terms.get(i + 1), Some(&"with" | &"by" | &"aiding")) =>
                {
                    Goal::Open
                }
                "draw" | "sketch" | "illustrate" | "paint" | "doodle"
                    if !has("conclusions") =>
                {
                    Goal::Draw
                }
                "change" | "click" | "move" | "rename" | "edit" | "fill" | "type" | "press"
                | "switch" | "update" | "save" | "select" | "paste" | "drag" | "scroll"
                | "close" | "resize" | "insert" | "set" | "enable" | "disable" | "export"
                | "copy" | "add" | "hit" | "tap" | "toggle" | "zoom" | "pick" | "choose"
                | "undo" | "tick" | "untick" | "uncheck" | "delete" | "duplicate" | "rotate"
                | "crop" | "bold" | "italicize" | "minimize" | "maximize" | "collapse"
                | "expand"
                    if !has("sentence")
                        && !has("paragraph")
                        && !has("rewrite")
                        && !has("words") =>
                {
                    Goal::Edit
                }
                "clean" | "clear" | "free"
                    if ["cache", "caches", "disk", "temp", "space", "temporary"]
                        .iter()
                        .any(|k| has(k)) =>
                {
                    Goal::Clean
                }
                "check" if has("storage") || has("disk") || has("space") => Goal::Storage,
                "highlight" | "annotate" | "point"
                    if has("window") || has("screen") || has("button") =>
                {
                    Goal::Guide
                }
                "find" | "read" | "summarize" | "check" | "inspect"
                    if [
                        "folder",
                        "downloads",
                        "file",
                        "window",
                        "screen",
                        "disk",
                        "documents",
                    ]
                    .iter()
                    .any(|k| has(k)) =>
                {
                    Goal::Read
                }
                "make" | "create" | "build" | "generate"
                    if [
                        "workbook",
                        "spreadsheet",
                        "file",
                        "drawing",
                        "image",
                        "document",
                        "chart",
                        "slide",
                        "slides",
                        "presentation",
                        "picture",
                        "art",
                        "pdf",
                        "png",
                        "xlsx",
                        "csv",
                        "poster",
                        "illustration",
                        "canvas",
                        "app",
                    ]
                    .iter()
                    .any(|k| has(k))
                        || out.required.contains(&Goal::Open) =>
                {
                    Goal::Create
                }
                _ => continue,
            };
            out.required.push(goal)
        }
        if target_mark(s) {
            out.required.retain(|g| *g != Goal::Guide);
            out.required.push(Goal::Mark)
        }
        // Editing an explicitly named document needs an edit even when
        // the instruction also includes a length or phrasing constraint.
        let document_edit = words_in(s, &["textedit", "document", "workbook", "spreadsheet"])
            && words_in(
                s,
                &[
                    "edit", "revise", "update", "rewrite", "shorten", "change", "modify", "type",
                ],
            )
            && !words_in(s, &["explain", "tutorial", "example", "instructions"]);
        let controls = !target_mark(s) && super::navigation::needs_press(s);
        if (calculate_in_app(s) || document_edit || controls) && !out.required.contains(&Goal::Edit)
        {
            out.required.push(Goal::Edit)
        }
        out
    }
    /// The local recorder separates an agent's reply from a read or a
    /// change. Never infer activity from the words of the reply.
    pub fn evidence(&self) -> &'static str {
        if self.changed || self.done.iter().any(|g| matches!(g,Goal::Open|Goal::Clean|Goal::Draw|Goal::Edit|Goal::Mark|Goal::Create)){
            "changed"
        } else if self.looked || self.done.iter().any(|g|matches!(g,Goal::Storage|Goal::Read)){
            "read"
        } else {
            "answer"
        }
    }
    pub fn edited(&mut self, count: usize) {
        self.done
            .extend(std::iter::repeat_n(Goal::Edit, count.min(96)));
        if count > 0 {
            self.done.push(Goal::Read)
        }
    }
    pub fn action(&self) -> bool {
        !self.required.is_empty()
    }
    pub fn expect_event(&mut self) {
        self.watch = Observation::Waiting;
    }
    pub fn observe(&mut self, action: &str, reply: &Value) {
        if action == "screen" && self.watch != Observation::Ordinary {
            self.watch = if reply["result"]["success"] == true {
                Observation::Changed
            } else {
                Observation::Ended
            };
        }
        if reply["result"]["success"] != true {
            self.failed = true;
            return;
        }
        match action {
            "open" => self.done.push(Goal::Open),
            "storage" => self.done.push(Goal::Storage),
            "clear_cache" => self.done.extend([Goal::Clean, Goal::Storage]),
            "screen" | "preview" | "search" | "inspect" => self.done.push(Goal::Read),
            "guide" => self.done.push(Goal::Guide),
            "mark" => self.done.extend([Goal::Mark, Goal::Guide]),
            _ => (),
        }
    }
    /// A tool the provider ran itself. A read never counts as the change.
    pub fn operated(&mut self, ok: bool, changes: bool) {
        match (ok, changes) {
            (false, _) => self.failed = true,
            (true, true) => self.changed = true,
            (true, false) => self.looked = true,
        }
    }
    pub fn has_operated(&self) -> bool {
        self.changed || self.looked
    }
    pub fn opened(&mut self) {
        self.done.push(Goal::Open)
    }
    pub fn marked(&mut self) {
        self.done.extend([Goal::Mark, Goal::Guide])
    }
    pub fn received_view(&mut self) {
        self.done.push(Goal::Read)
    }
    pub fn declined(&mut self) {
        self.refused = true
    }
    // A model can remember a prior turn's output schema. Do not stream
    // tool arguments to the person or record them as a completed action.
    pub fn can_stream(&self, text: &str) -> bool {
        if self.action() || self.watch != Observation::Ordinary {
            return false;
        }
        let t = text.trim_start();
        if !self.source_requested && unverified_operation(t) {
            return false;
        }
        self.source_requested
            || (!t.is_empty() && !t.contains('{') && !t.starts_with('[') && !t.contains('`'))
    }
    pub fn problem(&self, text: &str) -> Option<&'static str> {
        match self.watch {
            Observation::Waiting => {
                return Some("I saw the starting view, but couldn’t verify the requested change.")
            }
            Observation::Ended => {
                return Some("The watch ended before I could verify that change.")
            }
            _ => (),
        }
        if !self.source_requested && text.contains('{') {
            let t = text.replace(char::is_whitespace, "");
            let key = |s: &str| t.contains(&format!("\"{s}\":"));
            if key("marks") && (key("name") || t.contains("\"marks\":[")) {
                return Some(
                    "The drawing instructions never reached the canvas. No changes were saved.",
                );
            }
            if (key("action") && (key("body") || key("targets") || key("view")))
                || (key("targets") && key("label"))
                || key("steps") && key("value")
            {
                return Some("I received instructions but couldn’t verify the app changed.");
            }
        }
        if self.refused {
            return Some("The request was canceled.");
        }
        // A reply that says it could not, with nothing done, is not an answer.
        if !self.has_operated() && self.done.is_empty() && !self.source_requested && refusal(text) {
            return Some(REFUSED);
        }
        // Tools changed something. Which phrase-guessed goal that met is not
        // knowable here, so the guesses no longer veto the result.
        if self.changed {
            return None;
        }
        let mut remaining = self.done.clone();
        for goal in &self.required {
            if let Some(i) = remaining.iter().position(|v| v == goal) {
                remaining.remove(i);
                continue;
            }
            if self.done.contains(&Goal::Open) {
                return Some("The app opened. I couldn’t verify the rest of your request.");
            }
            return Some(match goal {
                Goal::Open => "I couldn’t verify that the requested app opened on this Mac.",
                Goal::Read => "I couldn’t confirm a read of the requested window or file.",
                Goal::Storage | Goal::Clean => {
                    "I don’t have a verified disk result for this request."
                }
                Goal::Edit => "I couldn’t verify that the requested change took effect.",
                Goal::Guide => "I couldn’t verify the explanation on this Mac.",
                Goal::Mark => "I couldn’t verify a highlight on the requested control.",
                Goal::Create | Goal::Draw => {
                    "I couldn’t verify a new file or drawing for this request."
                }
            });
        }
        if self.failed
            && self.done.is_empty()
            && (self.action()
                || [
                    "i did",
                    "i have",
                    "i opened",
                    "i saved",
                    "i read",
                    "i found",
                    "i changed",
                    "finished",
                    "done",
                    "all set",
                    "completed",
                    "checked",
                    "verified",
                ]
                .iter()
                .any(|k| super::normalized(text).starts_with(k)))
        {
            return Some("The requested tool didn’t finish. Nothing was verified.");
        }
        if !self.source_requested && unverified_operation(text) {
            return Some("The agent didn’t verify a change on this Mac.");
        }
        None
    }

    /// Deterministic Assessor Gate (NOCA #1): validates completion through
    /// `TaskMachine`, blocking `Succeeded` when any required goal or plan step
    /// lacks verified receipt evidence.
    pub fn assess_completion(&mut self, text: &str) -> super::task_state::AssessorVerdict {
        if self.machine.status() == super::task_state::TaskStatus::Planning {
            let _ = self.machine.transition(super::task_state::TaskStatus::Running);
        }
        let problem = self.problem(text);
        let action_needs_receipt = self.action() && self.done.is_empty() && !self.has_operated();
        self.machine
            .assess_and_complete(self.evidence(), action_needs_receipt, problem)
    }

    #[allow(dead_code)]
    pub fn machine_mut(&mut self) -> &mut super::task_state::TaskMachine {
        &mut self.machine
    }

    #[allow(dead_code)]
    pub fn status(&self) -> super::task_state::TaskStatus {
        self.machine.status()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn spoken_phrasings_register_their_goal() {
        // Typed text, no model. Filler, polite wrappers and two-step requests must still
        // register the action that was asked for; questions and negations must not.
        let acts = |req: &str| {
            Outcome::new(req)
                .required
                .iter()
                .any(|g| matches!(g, Goal::Open | Goal::Edit | Goal::Draw))
        };
        let mut wrong = Vec::new();
        for (req, want) in [
            ("um, so, open Pages", Goal::Open),
            ("would you mind opening Safari for me", Goal::Open),
            ("go ahead and launch Preview", Goal::Open),
            ("so first, open Notes, then open Safari", Goal::Open),
            ("ok, type hello into the document in Pages", Goal::Edit),
            ("well, draw a quick cat in Preview", Goal::Draw),
        ] {
            if !Outcome::new(req).required.contains(&want) {
                wrong.push(format!("missed: {req}"));
            }
        }
        for req in [
            "how do I open Pages",
            "what does launching Safari do",
            "I don't want to open Pages",
            "would you mind explaining how to open Pages",
        ] {
            if acts(req) {
                wrong.push(format!("false goal: {req}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    #[test]
    fn a_polite_ask_after_filler_still_registers_the_goal() {
        for req in [
            "um, could you open Pages",
            "so, could you open Pages",
            "um, so, can you launch Safari for me",
            "ok, i need you to open Notes",
            "um, i'd like you to open Notes",
            "so, i would like you to launch Safari",
            "open Notes and then could you open Safari",
        ] {
            assert!(Outcome::new(req).required.contains(&Goal::Open), "{req}");
        }
        for req in [
            "um, how could you open Pages",
            "so, could you not open Pages",
            "um, would you explain how to open Pages",
            "ok, can you tell me how to open Safari",
        ] {
            assert!(!Outcome::new(req).required.contains(&Goal::Open), "{req}");
        }
    }

    #[test]
    fn command_a_shortcut_and_search_traps_stay_clean() {
        let cmd_a = Outcome::new("press command a");
        assert!(cmd_a.required.contains(&Goal::Edit));
        for trap in [
            "don't press command a",
            "how do I search in Safari",
            "never find and delete that",
        ] {
            assert!(Outcome::new(trap).required.is_empty(), "trap must stay clean: {trap}");
        }
    }
    #[test]
    fn polite_openers_and_gerunds_do_not_turn_a_question_into_a_goal() {
        for raw in [
            "I don't want to open Pages",
            "would you mind explaining how to open Pages",
            "maybe do not open it",
            "try to understand how open works",
            "like how do I open Pages",
            "let us talk about whether to launch Safari",
            "anyway, why did Pages open",
            "all right, what does launching Safari do",
        ] {
            let o = Outcome::new(raw);
            assert!(!o.required.contains(&Goal::Open), "{raw}");
        }
        // "right click" names the click, so its "right" is not filler.
        assert!(!Outcome::new("right click the icon").required.contains(&Goal::Open));
        // "pull" alone is not "open".
        assert!(!Outcome::new("pull the latest changes").required.contains(&Goal::Open));
        assert!(Outcome::new("pull up Pages").required.contains(&Goal::Open));
    }
    #[test]
    fn filler_before_the_verb_still_registers_the_goal() {
        // 22 of these 30 phrasings registered nothing before the fix (measured).
        for raw in [
            "First, open Pages", "ok open Pages", "Okay, open Pages", "so open Pages",
            "Alright, open Pages", "next open Pages", "also open Pages", "quickly open Pages",
            "yo open Pages", "sure, open Pages", "um open Pages", "uh, open Pages",
            "okay so first open Pages", "hi, open Pages", "well open Pages",
            "okay now open Pages", "let's open Pages", "ok pilot just open Pages",
            "so please open Pages",
        ] {
            let mut o = Outcome::new(raw);
            assert!(o.required.contains(&Goal::Open), "{raw}");
            assert!(o.problem("Opened Pages.").is_some(), "no change must not pass: {raw}");
            o.operated(true, true);
        }
    }

    #[test]
    fn filler_does_not_hide_a_negation_or_a_question() {
        for raw in [
            "ok don't open Pages", "so how do I open Pages", "um what does open Pages do",
            "ok if you open Pages", "well never open Pages", "first tell me how to open Pages",
        ] {
            let o = Outcome::new(raw);
            assert!(!o.required.contains(&Goal::Open), "{raw}");
        }
    }

    #[test]
    fn a_refusal_with_nothing_done_is_never_a_success() {
        let o = Outcome::new("what tickets are waiting for me");
        assert!(o.problem("I couldn\u{2019}t check the live queue.").is_some());
        assert!(o.problem("Four are waiting: 1201, 1377, 1402 and 1490.").is_none());
    }
    #[test]
    fn tool_changes_count_and_reads_do_not() {
        let mut o = Outcome::new("open the printer ticket");
        o.operated(true, false);
        assert!(o.problem("Here it is.").is_some());
        assert_eq!(o.evidence(), "read");
        o.operated(true, true);
        assert!(o.problem("Opened it.").is_none());
        assert_eq!(o.evidence(), "changed");
    }
    #[test]
    fn control_outcomes_require_a_real_effect_even_when_app_named_first() {
        for raw in [
            "In Preview, zoom out one step so I can see more of the report.",
            "Tap the back button in an app",
            "Using Journal, click the Preview button",
            "On Page Viewer, show sidebar",
            "Please zoom in once in Maps",
            "Press the return button in the current window",
        ] {
            let mut trial = Outcome::new(raw);
            assert!(trial.action(), "{raw}");
            assert!(!trial.can_stream("All done."));
            assert!(trial.problem("I changed it.").is_some());
            trial.received_view();
            assert!(trial.problem("Done").is_some());
            trial.edited(1);
            assert!(trial.problem("Verified.").is_none(), "{raw}");
        }
        let missed = Outcome::new("Try harder");
        assert!(missed
            .problem("I couldn’t access Preview’s controls, so the zoom change wasn’t confirmed.")
            .is_some());
        for q in [
            "What is Zoom?",
            "Why isn't the toolbar working?",
            "How do I tap the next button?",
            "Describe the controls in the report",
        ] {
            assert!(!Outcome::new(q).action(), "{q}");
        }
    }
    #[test]
    fn evidence_grade_comes_only_from_verified_receipts() {
        let mut request=Outcome::new("Use the active window");
        assert_eq!(request.evidence(),"answer");
        request.observe("open",&json!({"result":{"success":false}}));
        assert_eq!(request.evidence(),"answer");
        request.received_view();
        assert_eq!(request.evidence(),"read");
        request.edited(2);
        assert_eq!(request.evidence(),"changed");
    }
    #[test]
    fn a_watch_needs_a_later_signal() {
        let mut out = Outcome::new("Watch this window until the last row appears");
        out.expect_event();
        out.received_view();
        assert!(!out.can_stream("It appeared."));
        assert!(out.problem("It appeared.").is_some());
        out.observe("inspect", &json!({"result":{"success":true}}));
        assert!(out.problem("All done.").is_some());
        out.observe("screen", &json!({"result":{"success":true}}));
        assert!(out.problem("The last row just appeared.").is_none());
        out.observe("screen", &json!({"result":{"success":false}}));
        assert!(out.problem("All done.").is_some());
    }
    #[test]
    fn internal_actions_are_never_an_answer_or_a_completed_operation() {
        let follow = Outcome::new("Actually give the owl glasses too");
        for incomplete in ["{", "{\"name\"", "\u{60}\u{60}\u{60}json", " [\n {"] {
            assert!(!follow.can_stream(incomplete))
        }
        for raw in [
            r#"{"name":"Owl","marks":[["line"]]}"#,
            r#"{"marks":[["line"]"#,
            r#"{"action":"write","body":"Text"}"#,
            r#"{"targets":[7],"label":"Add"}"#,
        ] {
            assert!(follow.problem(raw).is_some(), "{raw}");
            assert!(Outcome::new("Explain this JSON schema")
                .problem(raw)
                .is_none());
        }
        assert!(follow.can_stream("Here are the details."));
        assert!(follow.problem("Here are the details.").is_none());
    }
    #[test]
    fn missed_routes_and_provider_refusals_cannot_be_scored_as_success() {
        let implicit = Outcome::new("Actually just three lines.");
        for message in ["Total: $20. I couldn’t verify the TextEdit update.",
            "I couldn’t edit the document directly because Pilot’s Mac control host is unavailable.",
            "I can’t delete files from Pilot.","I couldn't open the drawing app because Pilot's local helper is unavailable.",
            "Pilot's helper isn't available."] {
            assert!(!implicit.can_stream(message),"{message}");
            assert!(implicit.problem(message).is_some(),"{message}");
        }
        let retry = Outcome::new(
            "Try again, edit the same TextEdit document directly. Just the three lines.",
        );
        assert!(retry.action() && retry.problem("Done").is_some());
        let mut edit =
            Outcome::new("Rewrite the first paragraph of the document in formal language.");
        assert!(edit.action() && edit.problem("Done").is_some());
        edit.edited(1);
        assert!(edit.problem("Done").is_none());
        assert!(Outcome::new("Explain why a Mac might be unavailable.")
            .problem("It may be asleep.")
            .is_none());
        assert!(Outcome::new("Explain this code")
            .problem("The control host is unavailable.")
            .is_none());
    }
    #[test]
    fn partial_or_text_only_is_not_a_win() {
        let mut out = Outcome::new("Open a drawing app and make a cute cat");
        assert!(out.action());
        assert!(out.problem("Your drawing is ready.").is_some());
        out.observe("open", &json!({"result":{"success":true}}));
        assert!(out.problem("Kitty!").unwrap().starts_with("The app opened"));
        let mut out = Outcome::new("Launch Notes");
        out.observe("guide", &json!({"result":{"success":true}}));
        assert!(out.problem("Notes opened").is_some());
        out.observe("open", &json!({"result":{"success":true}}));
        assert_eq!(out.problem("Opened Notes."), None);
    }
    #[test]
    fn pointing_needs_a_real_target_and_an_app_operation_needs_an_edit() {
        let mut out = Outcome::new("In Preview, highlight the button that will show the sidebar");
        out.observe("guide", &json!({"result":{"success":true}}));
        assert!(out.problem("Here it is.").is_some());
        out.observe("mark", &json!({"result":{"success":true}}));
        assert!(out.problem("Here it is.").is_none());
        let mut bill = Outcome::new("Use Calculator to add a tip to the current amount");
        bill.received_view();
        assert!(bill.problem("Done").is_some());
        bill.edited(3);
        assert!(bill.problem("Verified").is_none());
        let mut fact = Outcome::new("What is eight plus seven?");
        fact.observe("screen", &json!({"result":{"success":false}}));
        assert!(fact.problem("15").is_none());
    }
    #[test]
    fn check_each_requested_action() {
        for request in [
            "open Pages then open Safari",
            "please type hello in my document",
            "draw a cat",
            "create a new workbook",
            "save the draft in my folder",
            "update the file on this computer",
            "make a chart of the numbers",
        ] {
            assert!(
                Outcome::new(request).problem("All done").is_some(),
                "{request}"
            )
        }
        for request in [
            "How do I open Excel?",
            "What's the shortcut to paste?",
            "Can you explain how to create a new workbook?",
            "draft a reply for me",
            "make me laugh",
            "Calculate 3 plus 1",
            "which action should i take?",
        ] {
            assert!(
                Outcome::new(request).problem("A reply").is_none(),
                "{request}"
            )
        }
        let mut out = Outcome::new("Did it work?");
        assert!(out.problem("Pilot’s local helper is missing.").is_some());
        out.observe("open", &json!({"result":{"success":false}}));
        assert!(out.problem("I did it").is_some())
    }
}
