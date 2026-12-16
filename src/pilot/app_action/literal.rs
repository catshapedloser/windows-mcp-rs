//! Deterministic path for explicit assignments. Recognize the entire direction
//! before looking up a window. Quoted text is never parsed as a second step.
use super::*;

struct Named {
    name: String,
    step: Step,
}
pub(in crate::pilot) enum LocalTask {
    Press(live::pointing::NamedPress),
    Fields(Assignments),
}
impl LocalTask {
    pub(in crate::pilot) fn parse(raw: &str) -> Option<Self> {
        if let Some(press) = live::pointing::NamedPress::parse(raw) {
            return Some(Self::Press(press));
        }
        Assignments::parse(raw).map(Self::Fields)
    }
    pub(in crate::pilot) async fn run(self, st: Arc<AppState>, id: u64) -> Value {
        match self {
            Self::Press(task) => task.run(st, id).await,
            Self::Fields(task) => task.run(st, id).await,
        }
    }
}

pub(in crate::pilot) struct Assignments {
    target: String,
    intent: Intent,
    steps: Vec<Named>,
}

fn strip<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    line.get(..kw.len())?
        .eq_ignore_ascii_case(kw)
        .then(|| line[kw.len()..].trim())
}
fn name(label: &str) -> Option<String> {
    let name = normalized(label);
    if name.len() < 2 || name.len() > 110 || !intent::permitted_label(&name) {
        return None;
    }
    Some(name)
}
fn value(s: &str) -> Option<String> {
    let text = s.trim();
    for (start, end) in [('"', '"'), ('“', '”')] {
        if let Some(value) = text.strip_prefix(start) {
            let inner = value.strip_suffix(end)?;
            return (!inner.trim().is_empty() && !inner.contains(end)).then(|| inner.to_owned());
        }
    }
    if text.is_empty()
        || text.chars().count() > 80
        || !text
            .chars()
            .all(|c| c.is_alphanumeric() || "._-".contains(c))
    {
        return None;
    }
    Some(text.to_owned())
}
fn parts(s: &str) -> Option<Vec<&str>> {
    let mut at = 0;
    let mut quoted = None;
    let mut out = vec![];
    for (i, ch) in s.char_indices() {
        if i < at {
            continue;
        }
        if let Some(end) = quoted {
            if ch == end {
                quoted = None
            }
            continue;
        }
        if ch == '"' || ch == '“' {
            quoted = Some(if ch == '“' { '”' } else { '"' });
            continue;
        }
        for sep in [",", ";", " then ", " and ", "\n"] {
            if strip(&s[i..], sep).is_some() {
                let part = s[at..i].trim();
                if !part.is_empty() {
                    out.push(part)
                }
                at = i + sep.len();
                break;
            }
        }
    }
    if quoted.is_some() {
        return None;
    }
    let last = s[at..].trim().trim_end_matches('.').trim_end();
    if last.is_empty() {
        return None;
    }
    out.push(last);
    (out.len() <= 20).then_some(out)
}
fn named(mut part: &str) -> Option<Named> {
    for prefix in ["and ", "then ", "please "] {
        part = strip(part, prefix).unwrap_or(part)
    }
    for (verb, action) in [
        ("check ", Action::Check),
        ("uncheck ", Action::Uncheck),
        ("click ", Action::Press),
        ("press ", Action::Press),
    ] {
        if let Some(rest) = strip(part, verb) {
            let label = strip(rest, "the ").unwrap_or(rest);
            return Some(Named {
                name: name(label)?,
                step: Step {
                    id: 0,
                    action,
                    value: String::new(),
                },
            });
        }
    }
    let text = strip(part, "set ")
        .or_else(|| strip(part, "fill in "))
        .or_else(|| strip(part, "enter "))?;
    let span = text.find(['"', '“']).unwrap_or(text.len());
    let (split, sep) = [" to ", " = ", " with "]
        .iter()
        .filter_map(|sep| text[..span].rfind(sep).map(|i| (i, sep)))
        .max_by_key(|v| v.0)?;
    let (label, content) = (&text[..split], &text[split + sep.len()..]);
    let label = strip(label, "the ").unwrap_or(label);
    Some(Named {
        name: name(label)?,
        step: Step {
            id: 0,
            action: Action::Write,
            value: value(content)?,
        },
    })
}
impl Assignments {
    fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = strip(s, "please ").unwrap_or(s);
        let (target, body) = strip(s, "in ")?.split_once([',', ':'])?;
        let target = normalized(target);
        if target.len() < 3 || target.len() > 120 {
            return None;
        }
        let intent = Intent::parse(s)?;
        let steps = parts(body)?
            .into_iter()
            .map(named)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            target,
            intent,
            steps,
        })
    }
    fn resolve(self) -> Result<(Form, Plan)> {
        let job = Form::bind(self.intent)?.ok_or("I couldn’t find that open window.")?;
        if self.target != normalized(&job.app)
            && self.target != normalized(&job.title)
            && !matches!(
                self.target.as_str(),
                "this form" | "this window" | "this app" | "current window" | "this screen"
            )
        {
            return Err(MOVED);
        }
        let mut plan = Plan {
            form: job.ticket.clone(),
            steps: vec![],
        };
        for named in self.steps {
            let kind = match named.step.action {
                Action::Check | Action::Uncheck => Kind::Toggle,
                Action::Press => Kind::Button,
                _ => Kind::Text,
            };
            let mut hits = job
                .fields
                .iter()
                .enumerate()
                .filter(|(_, c)| c.kind == kind && normalized(&c.name) == named.name);
            let (i, _) = hits
                .next()
                .ok_or("One of those fields wasn’t visible. No changes made.")?;
            if hits.next().is_some() {
                return Err("Two fields have the same name. Nothing changed.");
            }
            plan.steps.push(Step {
                id: i + 1,
                ..named.step
            });
        }
        Ok((job, plan))
    }
    pub(in crate::pilot) async fn run(self, st: Arc<AppState>, id: u64) -> Value {
        let start = Instant::now();
        let guard = Live::new(st);
        let running = guard.lease();
        let result = tokio::task::spawn_blocking(move || {
            let (job, plan) = self.resolve()?;
            let resolved = start.elapsed().as_micros();
            Ok::<_, &'static str>((job.execute(plan, || guard.ready()), resolved))
        })
        .await;
        drop(running);
        let (evidence, resolved) = match result {
            Ok(Ok(verified)) => verified,
            Ok(Err(reason)) => (
                Evidence {
                    problem: Some(reason),
                    ..Default::default()
                },
                0,
            ),
            Err(_) => (
                Evidence {
                    problem: Some(STOPPED),
                    ..Default::default()
                },
                0,
            ),
        };
        json!({"phase":"form_result","resolve_us":resolved,"steps_us":evidence.checked_us,"id":id,"route":"local","ok":evidence.problem.is_none(),
            "body":evidence.message(),"elapsed_us":start.elapsed().as_micros()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_writes_need_complete_assignments() {
        let task=Assignments::parse("In Stock room, set Number to A223, set Assigned to to Parts, set Reply to “Please check, then call me.” and check Reviewed and click Save draft.").unwrap();
        assert_eq!(task.steps.len(), 5);
        assert_eq!(task.steps[2].step.value, "Please check, then call me.");
        for text in [
            "In Stock room, set Number to",
            "In Stock room, set Note to “broken",
            "In Stock room, check active and send it",
            "In Stock room, set Note to something nice",
            "In Stock room, set Account to B71",
            "In Stock room, set Number to A223 then draft a response.",
            "Tell me how to set Number to 7",
        ] {
            assert!(LocalTask::parse(text).is_none(), "{text}");
        }
    }
}

#[derive(Default)]
pub(in crate::pilot) struct LocalLane(Option<tokio::task::JoinHandle<()>>);
impl LocalLane {
    pub(in crate::pilot) fn cancel(&mut self) {
        if let Some(running) = self.0.take() {
            running.abort()
        }
    }
    pub(in crate::pilot) fn start(
        &mut self,
        task: LocalTask,
        st: Arc<AppState>,
        id: u64,
        tx: tokio::sync::mpsc::Sender<(u64, Value)>,
    ) {
        self.cancel();
        self.0 = Some(tokio::spawn(async move {
            let reply = task.run(st, id).await;
            let _ = tx.send((crate::pilot::codex::PRIVATE, reply)).await;
        }));
    }
}
impl Drop for LocalLane {
    fn drop(&mut self) {
        self.cancel()
    }
}
