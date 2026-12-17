//! Exact references are resolved from this Mac's current accessibility tree.
//! A preview can draw a short outline. Only a completed direction can claim
//! an answer, and it rechecks the window, the control and the display receipt.
use super::*;
use crate::pilot::{codex::PRIVATE, language};
use tokio::sync::mpsc;

type Reply = mpsc::Sender<(u64, Value)>;

#[derive(Debug, PartialEq, Eq)]
struct Aim {
    app: String,
    label: String,
    role: Option<Kind>,
}

fn noun(s: &str) -> Option<(Option<Kind>, &str)> {
    let clean = s.trim_start_matches("the ");
    for (word, kind) in [
        (" button", Some(Kind::Button)),
        (" key", Some(Kind::Button)),
        (" checkbox", Some(Kind::Toggle)),
        (" check box", Some(Kind::Toggle)),
        (" field", Some(Kind::Text)),
        (" control", None),
    ] {
        if let Some(label) = clean.strip_suffix(word).filter(|v| !v.trim().is_empty()) {
            return Some((kind, label));
        }
    }
    None
}
/// What to ring while the words are still arriving: "click Displays", "press
/// the Play button". No app is named, so it means the window in front.
fn glanced(words: &str) -> Option<&str> {
    const VERBS: [&str; 7] = ["click on ", "click ", "press ", "tap ", "select ", "choose ", "open "];
    let line = language::partial(words);
    // The last verb wins: "open Settings and click Displays" means Displays.
    let (at, verb) = VERBS
        .iter()
        .filter_map(|verb| line.rfind(verb).map(|at| (at, *verb)))
        .filter(|(at, _)| *at == 0 || line.as_bytes()[at - 1] == b' ')
        .max_by_key(|(at, verb)| (*at, verb.len()))?;
    let mut name = &line[at + verb.len()..];
    for end in [" and ", " then ", " in ", " on "] {
        name = name.split(end).next().unwrap_or(name);
    }
    name = name.strip_suffix(" please").unwrap_or(name);
    name = name.strip_prefix("on ").unwrap_or(name);
    name = name.strip_prefix("the ").unwrap_or(name);
    for kind in [" button", " tab", " menu", " link", " icon", " key", " field", " checkbox", " box"] {
        name = name.strip_suffix(kind).unwrap_or(name);
    }
    (name.len() >= 2 && name.len() <= 64 && name.split_whitespace().count() <= 6).then_some(name)
}

/// The one control those words name. A recognizer often drops a final s.
fn glance_at<'a>(label: &str, controls: impl Iterator<Item = &'a Control>) -> Option<usize> {
    let mut near = Vec::new();
    for (at, control) in controls.enumerate() {
        let name = normalized(&control.name);
        if name == label {
            near.push((true, at + 1));
        } else if name.strip_suffix('s') == Some(label) || label.strip_suffix('s') == Some(name.as_str()) {
            near.push((false, at + 1));
        }
    }
    let exact = near.iter().any(|(exact, _)| *exact);
    near.retain(|(is, _)| *is == exact);
    match near[..] {
        [(_, id)] => Some(id),
        _ => None,
    }
}

impl Aim {
    fn parse(scope: &Scope, partial: bool) -> Option<Self> {
        if scope.mode != InputMode::PointOnly {
            return None;
        }
        Self::target(scope, partial)
    }
    fn target(scope: &Scope, partial: bool) -> Option<Self> {
        if scope.raw.len() > 244
            || scope.raw.chars().any(|c| {
                !c.is_alphanumeric() && !matches!(c, ' ' | ',' | '.' | '?' | '!' | '\'' | '’' | '-')
            })
        {
            return None;
        }
        let line = if partial {
            language::partial(&scope.words)
        } else {
            language::request(&scope.words)
        };
        let line = line.strip_suffix(" please").unwrap_or(line);
        let line = if scope.mode == InputMode::PointOnly {
            [
                " and leave it on screen",
                " and keep it on screen",
                " and keep it visible",
                " and pin it",
                " and leave it there",
                " and leave it up",
                " and keep it up",
            ]
            .iter()
            .find_map(|suffix| line.strip_suffix(suffix))
            .unwrap_or(line)
        } else {
            line
        };
        let mut parsed = None;
        let verbs: &[&str] = match scope.mode {
            InputMode::PointOnly => &[
                "highlight ",
                "point to ",
                "point at ",
                "circle ",
                "outline ",
                "mark ",
            ],
            InputMode::Controls if !partial => &["press ", "click ", "tap "],
            _ => return None,
        };
        for &verb in verbs {
            if let Some(tail) = line.strip_prefix(verb) {
                parsed = [" in ", " on "]
                    .iter()
                    .find_map(|sep| tail.rsplit_once(sep));
            } else if let Some((prefix, tail)) = line.split_once(&format!(" {verb}")) {
                parsed = prefix
                    .strip_prefix("in ")
                    .or_else(|| prefix.strip_prefix("on "))
                    .map(|app| (tail, app));
            }
            if parsed.is_some() {
                break;
            }
        }
        let (name, app) = parsed?;
        let (role, label) = noun(name).or_else(|| {
            let named = name.trim_start_matches("the ");
            (scope.mode == InputMode::Controls && !partial && navigation_button(named))
                .then_some((Some(Kind::Button), named))
        })?;
        let app = app.trim_start_matches("the ");
        if app.len() < 2
            || app.len() > 70
            || label.len() > 96
            || app.split_whitespace().count() > 7
            || label.split_whitespace().count() > 12
            || ["it", "that", "this", "any", "a", "other", "one"].contains(&label)
            || any(
                line,
                &[
                    "and",
                    "then",
                    "if",
                    "or",
                    "also",
                    "actually",
                    "except",
                    "instead",
                    "only after",
                    "explain",
                    "unless",
                    "later",
                    "please wait",
                    "first",
                    "last",
                    "second",
                ],
            )
        {
            return None;
        }
        Some(Self {
            app: app.to_owned(),
            label: label.to_owned(),
            role,
        })
    }
    fn names_app(&self, app: &str) -> bool {
        let name = normalized(app);
        self.app == name
            || self.app == name.strip_prefix("microsoft ").unwrap_or(&name)
            || self.app == name.strip_suffix(" creator studio").unwrap_or(&name)
            || (self.app == "text edit" && name == "textedit")
            || (self.app == "free form" && name == "freeform")
    }
    fn unique<'a>(&self, controls: impl Iterator<Item = &'a Control>) -> Option<usize> {
        let mut matching = controls.enumerate().filter(|(_, c)| {
            self.role.is_none_or(|r| r == c.kind) && normalized(&c.name) == self.label
        });
        let id = matching.next()?.0 + 1;
        matching.next().is_none().then_some(id)
    }
}

/// Exact user directions have no executable payload. The ID comes from
/// the first AX observation. Desktop::call then enforces all of the same
/// permissions, fresh lookup, cancellation and evidence as an agent choice.
pub(in crate::pilot) struct NamedPress {
    scope: Scope,
    aim: Aim,
}
impl NamedPress {
    pub(in crate::pilot) fn parse(raw: &str) -> Option<Self> {
        let scope = Scope::new(raw, None)?;
        if scope.mode != InputMode::Controls
            || scope.raw.trim_end().ends_with('?')
                && !["could you ", "would you ", "can you "]
                    .iter()
                    .any(|p| scope.words.starts_with(p))
        {
            return None;
        }
        let aim = if let Some(target) = crate::pilot::navigation::request(&scope.words) {
            // Only a complete, single navigation request can skip a model
            // turn. Further constraints must go through the full decision.
            if !target.tail.is_empty()
                || raw.chars().any(|c| {
                    !c.is_alphanumeric()
                        && !matches!(c, ' ' | ',' | '.' | '!' | '?' | '-' | '\'' | '’')
                })
            {
                return None;
            }
            Aim {
                app: target.app?.trim_start_matches("the ").to_owned(),
                label: target.label.to_owned(),
                role: Some(Kind::Button),
            }
        } else {
            let mut aim = Aim::target(&scope, false)?;
            if aim.role.is_none() && navigation_button(&aim.label) {
                aim.role = Some(Kind::Button)
            }
            aim
        };
        if aim.role != Some(Kind::Button)
            || any(
                &scope.words,
                &[
                    "after",
                    "before",
                    "then",
                    "if",
                    "when",
                    "while",
                    "except",
                    "instead",
                    "without",
                    "until",
                    "unless",
                    "hold",
                    "double",
                    "twice",
                    "three times",
                    "tell me",
                    "open",
                    "launch",
                    "does",
                    "send",
                    "submit",
                    "delete",
                    "purchase",
                    "allow",
                    "sign",
                    "access",
                    "permission",
                    "type",
                    "write",
                    "check",
                ],
            )
        {
            return None;
        }
        Some(Self { aim, scope })
    }

    async fn apply(
        self,
        st: &Arc<AppState>,
        revision: &watch::Receiver<u64>,
    ) -> Result<&'static str> {
        let mut desktop = Desktop {
            scope: Some(self.scope),
            ..Default::default()
        };
        let inspect = Command {
            action: Op::Inspect,
            app: self.aim.app.clone(),
            targets: vec![],
            view: String::new(),
            text: String::new(),
        };
        desktop
            .invoke(st, revision, 1, inspect, Report::Receipt)
            .await?;
        let Stage::Viewed(view) = &desktop.stage else {
            return Err(NEW_VIEW);
        };
        if !self.aim.names_app(&view.app) {
            return Err(TARGET);
        }
        let id = self
            .aim
            .unique(view.controls.iter())
            .ok_or("I couldn’t find one button with that name. Nothing was pressed.")?;
        let press = Command {
            action: Op::Press,
            app: String::new(),
            targets: vec![id],
            view: view.key.clone(),
            text: String::new(),
        };
        let (count, _) = desktop
            .invoke(st, revision, 1, press, Report::Receipt)
            .await?;
        if count != 1 {
            return Err("I couldn’t verify a change after that press.");
        }
        Ok("Verified the button changed the current window.")
    }
    pub(in crate::pilot) async fn run(self, st: Arc<AppState>, id: u64) -> Value {
        let start = Instant::now();
        let (_active, revision) = watch::channel(1);
        let res = self.apply(&st, &revision).await;
        let ok = res.is_ok();
        let report = res.unwrap_or_else(|reason| reason);
        json!({"phase":"press_result","id":id,"route":"local","ok":ok,
            "body":report,"elapsed_us":start.elapsed().as_micros()})
    }
}

impl Desktop {
    pub(in crate::pilot) fn named_point(&self) -> Option<usize> {
        let Stage::Viewed(view) = &self.stage else {
            return None;
        };
        let aim = Aim::parse(self.scope.as_ref()?, false)?;
        if !aim.names_app(&view.app) {
            return None;
        }
        aim.unique(view.controls.iter())
    }
    pub(in crate::pilot) async fn point(
        &mut self,
        id: usize,
        st: &Arc<AppState>,
        revision: &watch::Receiver<u64>,
        direction: u64,
    ) -> Result<String> {
        let (view, app, label, _) = self.selection(&[id], false)?;
        let request = json!({"action":"mark","targets":[id],"view":view,"text":"","app":""});
        let (_, report) = self.call(st, revision, direction, &request).await?;
        if report["marked"] != true
            || *revision.borrow() != direction
            || interrupt::global().is_aborted()
        {
            return Err(CANCELLED);
        }
        Ok(format!("Highlighted {label} in {app}."))
    }
}

pub(in crate::pilot) fn result(id: u64, began: Instant, outcome: Result<String>) -> Value {
    let ok = outcome.is_ok();
    let body = outcome.unwrap_or_else(|why| why.to_owned());
    json!({"phase":"point_result","request_id":id,"ok":ok,"body":body,"elapsed_us":began.elapsed().as_micros()})
}

// Drop superseded words, including when an AX call takes longer than a
// dictation update. One reader per session, one in-flight read, no input.
#[derive(Default)]
pub(in crate::pilot) struct Previews(Option<watch::Sender<Option<Pending>>>);
#[derive(Clone)]
struct Pending {
    id: u64,
    scope: Scope,
    generation: u64,
}
impl Pending {
    fn resolve(self) -> Option<Value> {
        if interrupt::global().generation() != self.generation
            || interrupt::global().is_aborted()
            || availability::require_desktop().is_err()
            || Instant::now() >= self.scope.until
        {
            return None;
        }
        let (w, surface, id) = match Aim::parse(&self.scope, true) {
            Some(aim) => {
                let w = self.scope.window(&aim.app).ok()?;
                if !aim.names_app(&w.app) {
                    return None;
                }
                let surface = Surface::get(&w, false).ok()?;
                let id = aim.unique(surface.controls.iter().map(|(c, _)| c))?;
                (w, surface, id)
            }
            None => {
                let label = glanced(&self.scope.words)?;
                let w = crate::pilot::operator::windows().into_iter().next().filter(permitted_window)?;
                let surface = Surface::get(&w, false).ok()?;
                let id = glance_at(label, surface.controls.iter().map(|(c, _)| c))?;
                (w, surface, id)
            }
        };
        let c = &surface.controls[id - 1].0;
        let [x, y, width, height] = c.rect;
        let role = View::resolve(&w, c, &surface).ok()?.role();
        if Instant::now() >= self.scope.until
            || interrupt::global().generation() != self.generation
            || interrupt::global().is_aborted()
            || guides::visible(Some(w.id)).is_err()
        {
            return None;
        }
        let spec = json!({"shape":if has(&self.scope.words,"circle"){"circle"}else{"rect"},
          "title":c.name,"around_control":true,"control_role":role,"tag":"pilot.aim","replace_tag":true,
          "x":x,"y":y,"w":width,"h":height,"anchor_window_id":w.id,"anchor_origin":[w.rect.left,w.rect.top],
          "anchor_track":true,"ttl_ms":1450});
        Some(json!({"phase":"point_preview","id":self.id,"mark":spec}))
    }
}
impl Previews {
    pub(in crate::pilot) fn read(&mut self, id: u64, raw: &str, sink: &Reply) {
        let pending = (id > 0 && raw.len() <= 244)
            .then(|| Scope::new(raw, None))
            .flatten()
            .and_then(|mut scope| {
                if Aim::parse(&scope, true).is_none() {
                    glanced(&scope.words)?;
                }
                scope.until = Instant::now() + Duration::from_millis(350);
                Some(Pending {
                    id,
                    scope,
                    generation: interrupt::global().generation(),
                })
            });
        if pending.is_none() {
            self.cancel();
            return;
        }
        let sender = self.0.get_or_insert_with(|| {
            let (tx, mut rx) = watch::channel::<Option<Pending>>(None);
            let out = sink.clone();
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    let Some(query) = rx.borrow_and_update().clone() else {
                        continue;
                    };
                    let Ok(Some(packet)) =
                        tokio::task::spawn_blocking(move || query.resolve()).await
                    else {
                        continue;
                    };
                    if matches!(rx.has_changed(), Ok(false)) {
                        let _ = out.try_send((PRIVATE, packet));
                    }
                }
            });
            tx
        });
        sender.send_replace(pending);
    }
    pub(in crate::pilot) fn cancel(&self) {
        if let Some(sender) = &self.0 {
            sender.send_replace(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(raw: &str, partial: bool) -> Option<Aim> {
        Aim::parse(&Scope::new(raw, None)?, partial)
    }
    fn sample(label: &str, kind: Kind) -> Control {
        Control {
            kind,
            name: label.into(),
            value: None,
            rect: [9, 10, 15, 16],
        }
    }
    #[test]
    fn the_front_window_is_ringed_from_half_a_sentence() {
        for (words, label) in [
            ("click displays", "displays"),
            ("click the display button", "display"),
            ("open settings and click wi fi", "wi fi"),
            ("please press the play button in music", "play"),
            ("tap on the next tab", "next"),
        ] {
            assert_eq!(glanced(words), Some(label), "{words}");
        }
        for words in ["click", "what time is it", "double check the total", "click the"] {
            assert_eq!(glanced(words).filter(|name| *name != "the"), None, "{words}");
        }
        let all = [sample("Displays", Kind::Button), sample("Play", Kind::Button), sample("Play", Kind::Button), sample("Plays", Kind::Button)];
        assert_eq!(glance_at("displays", all.iter()), Some(1));
        assert_eq!(glance_at("display", all.iter()), Some(1), "a dropped s still finds it");
        assert_eq!(glance_at("play", all.iter()), None, "two of the same name is a guess");
        assert_eq!(glance_at("volume", all.iter()), None);
    }
    #[test]
    fn one_literal_control_in_one_named_app() {
        for (raw, app, label) in [
            (
                "Circle the Play Next button in Music.",
                "Music",
                "play next",
            ),
            ("In Clock, highlight the Lap button", "Clock", "lap"),
            (
                "Hey Pilot, please point at the Format control in Pages",
                "Pages",
                "format",
            ),
            (
                "Point to the Add button in Calculator without clicking it",
                "Calculator",
                "add",
            ),
            (
                "Highlight the work phone field in Contacts and keep it visible",
                "Contacts",
                "work phone",
            ),
            (
                "Mark the auto save check box in my app",
                "My App",
                "auto save",
            ),
        ] {
            let aim = parse(raw, true).unwrap_or_else(|| panic!("{raw}"));
            assert!(aim.names_app(app));
            assert_eq!(aim.label, label);
            assert!(!aim.names_app(&format!("{app} Pro")));
        }
    }
    #[test]
    fn an_exact_press_needs_a_complete_direction_and_one_live_button() {
        for (line, app, button) in [
            (
                "Press the Divide button in Calculator.",
                "calculator",
                "divide",
            ),
            ("Tap the Zoom In button in Preview", "preview", "zoom in"),
            ("In Map Viewer, zoom in once", "map viewer", "zoom in"),
            (
                "Please zoom out one level in Planning",
                "planning",
                "zoom out",
            ),
            ("Show sidebar in Journal", "journal", "show sidebar"),
            ("Click Next Page in Reader", "reader", "next page"),
            (
                "In Preview, click the Next Page button",
                "preview",
                "next page",
            ),
            ("Could you click the Back button in Music?", "music", "back"),
        ] {
            let target = NamedPress::parse(line).unwrap_or_else(|| panic!("{line}"));
            assert_eq!(target.aim.app, app);
            assert_eq!(target.aim.label, button);
            let fields = [
                sample(button, Kind::Text),
                sample(button, Kind::Button),
                sample(button, Kind::Button),
            ];
            assert_eq!(target.aim.unique(fields[..2].iter()), Some(2));
            assert!(target.aim.unique(fields.iter()).is_none());
            assert!(target.aim.unique(fields[..1].iter()).is_none());
            assert!(Aim::target(&target.scope, true).is_none());
        }
        for line in [
            "Press the Back button",
            "Click the amount field in Calculator",
            "If the report is ready click the Next button in Preview",
            "Do not press the Play button in Music",
            "Point to the Divide button in Calculator without clicking it",
            "Tap the Back button in Music twice",
            "Zoom out twice in Journal",
            "In Preview zoom out if there's a match",
            "In Notes, show sidebar and move it",
            "Zoom in later in Maps",
            "In Notes, don't zoom in",
            "In Reports, zoom in a step so I can see the details",
            "Press the Next button in Preview and read it",
            "Press a button in Preview",
            "Click anything in Preview",
            "Tap my report in the browser",
            "Point to the next button in Reader",
            "Click the Send button in Mail",
            "Click the Allow button in Settings",
            "Where would I press the Play button in Music?",
            "Click the first button in the window",
            "Press the Back button in Music?",
        ] {
            assert!(NamedPress::parse(line).is_none(), "{line}")
        }
    }
    #[test]
    fn incomplete_or_ambiguous_is_not_an_exact_target() {
        for raw in [
            "Point to the Reply button",
            "Point to the Reply button in",
            "Show what to highlight",
            "Please don't highlight the owner field in Contacts",
            "Point to the left button in Music, then click it",
            "Click the Add button in Calculator",
            "Circle the + button in Calculator",
            "If you can highlight a button in Notes",
            "Explain how to highlight the Reply button in Mail",
            "Highlight the sort button in Photos and then mark the next field",
            "Highlight the first button in Clock",
            "Circle the Add button in Calculator and explain it",
            "Don't circle the Add button in Calculator",
            "Highlight the print button in Preview if open",
            "Highlight a control in Music",
            "Highlight the volume button in Music or Podcasts",
            "Point to the cancel button in Finder",
        ] {
            assert!(parse(raw, false).is_none(), "{raw}");
        }
        assert!(parse("Would you highlight the Hours button in Clock?", true).is_none());
        assert!(parse("Would you highlight the Hours button in Clock?", false).is_some());
    }
    #[test]
    fn never_guess_or_choose_an_unrelated_role() {
        let aim = parse("Point to the Title field in Pages", false).unwrap();
        let mut rows = vec![
            sample("Title", Kind::Button),
            sample("Subtitle", Kind::Text),
        ];
        assert_eq!(aim.unique(rows.iter()), None);
        rows.push(sample("Title", Kind::Text));
        assert_eq!(aim.unique(rows.iter()), Some(3));
        rows.push(sample("TITLE", Kind::Text));
        assert_eq!(aim.unique(rows.iter()), None);
    }
}
