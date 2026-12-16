use super::*;
const REQUEST:&str="In Parts desk, fill in Request number P416, set Assigned team to Parts, draft an unsent reply asking about stock, check Reviewed for pickup and click Save draft.";
fn field(kind: Kind, name: &str, value: &str) -> Control {
    Control {
        kind,
        name: name.into(),
        value: Some(value.into()),
        rect: [100, 30, 140, 20],
    }
}
fn step(id: usize, action: Action, value: &str) -> Step {
    Step {
        id,
        action,
        value: value.into(),
    }
}
#[test]
fn live_navigation_never_expands_the_form_or_toolbar_field_scope() {
    assert!(Region::Form.entering("AXToolbar").is_none());
    let bar = Region::Body.entering("AXToolbar").unwrap();
    assert!(bar
        .entering("AXGroup")
        .unwrap()
        .entering("AXButton")
        .is_some());
    for role in [
        "AXTextField",
        "AXSearchField",
        "AXTextArea",
        "AXStaticText",
        "AXMenu",
        "AXMenuButton",
        "AXCheckBox",
        "AXSecureTextField",
        "AXWebArea",
    ] {
        assert!(bar.entering(role).is_none(), "{role}");
    }
    for button in [
        "send",
        "publish",
        "sign in",
        "allow",
        "save",
        "move to trash",
        "delete",
    ] {
        assert!(!live::navigation_button(button));
    }
    for button in [
        "zoom in",
        "zoom out",
        "show sidebar",
        "next page",
        "back",
        "show inspector",
    ] {
        assert!(live::navigation_button(button));
    }
}

#[test]
fn action_is_a_direct_request() {
    let job = Intent::parse(REQUEST).unwrap();
    assert!(job.names("Parts desk"));
    assert!(!job.names("Desk"));
    for text in [
        "How do I fill in this form?",
        "Check Google Drive on the mini",
        "In Parts desk, could you show me how to check the form",
        "I wonder how to check this form",
        "In the current form, click Save draft if there are no errors",
        "In the current form, type my recovery code",
        "Tell me how to check Reviewed in Parts desk",
        "Do not change the field in Parts desk",
        "In Parts desk fill the order and submit it",
        "Enter my password in the field",
        "In Parts desk, press Save if it is ready",
        "Read this report",
        "Fill my coffee cup",
        "Draft a note and ask first",
    ] {
        assert!(Intent::parse(text).is_none(), "{text}")
    }
}
#[test]
fn field_values_and_existing_work_are_checked() {
    let job = Intent::parse(REQUEST).unwrap();
    let request = field(Kind::Text, "Request number", "");
    for (action, text, ok) in [
        (Action::Write, "P416", true),
        (Action::Write, "P420", false),
        (Action::Write, "", false),
        (Action::Append, "P416", false),
        (Action::Check, "", false),
    ] {
        assert_eq!(job.validate(&step(1, action, text), &request).is_ok(), ok);
    }
    for name in [
        "Password",
        "Account number",
        "Recipient",
        "Script",
        "Prompt",
        "Authorization",
        "Card PIN",
    ] {
        assert!(job
            .validate(
                &step(1, Action::Write, "P416"),
                &field(Kind::Text, name, "")
            )
            .is_err())
    }
    assert!(job
        .validate(
            &step(1, Action::Write, "P416"),
            &field(Kind::Text, "Request number", "P999")
        )
        .is_err());
    assert!(job
        .validate(
            &step(1, Action::Write, "Have the parts arrived?"),
            &field(Kind::Text, "Unsent reply", "")
        )
        .is_ok());
    assert!(job
        .validate(
            &step(1, Action::Write, "P416"),
            &field(Kind::Text, "Unsent reply", "My work")
        )
        .is_err())
}
#[test]
fn only_requested_buttons_and_checkbox_states() {
    let job = Intent::parse(REQUEST).unwrap();
    let press = step(1, Action::Press, "");
    for (caption, ok) in [
        ("Save draft", true),
        ("Save", false),
        ("Send", false),
        ("Submit", false),
        ("Charge", false),
        ("Delete", false),
        ("Show details", false),
    ] {
        assert_eq!(
            job.validate(&press, &field(Kind::Button, caption, ""))
                .is_ok(),
            ok
        )
    }
    assert!(job
        .validate(
            &step(1, Action::Check, ""),
            &field(Kind::Toggle, "Reviewed for pickup", "false")
        )
        .is_ok());
    assert!(job
        .validate(
            &step(1, Action::Uncheck, ""),
            &field(Kind::Toggle, "Reviewed for pickup", "true")
        )
        .is_err())
}
#[test]
fn binds_the_whole_batch_before_writing() {
    let job = Form {
        ticket: "one".into(),
        intent: Intent::parse(REQUEST).unwrap(),
        pid: 0,
        id: 0,
        app: String::new(),
        title: String::new(),
        fields: vec![
            field(Kind::Text, "Request number", ""),
            field(Kind::Button, "Save draft", ""),
        ],
        words: vec![],
    };
    let typed = || step(1, Action::Write, "P416");
    let save = || step(2, Action::Press, "");
    for steps in [
        vec![typed()],
        vec![save()],
        vec![save(), typed()],
        vec![typed(), typed()],
        vec![typed(), step(3, Action::Write, "P416")],
        vec![step(0, Action::Write, "P416")],
        vec![],
    ] {
        assert!(job
            .plan(&Plan {
                form: "one".into(),
                steps
            })
            .is_err())
    }
    assert!(job
        .plan(&Plan {
            form: "two".into(),
            steps: vec![typed()]
        })
        .is_err());
    assert!(job
        .plan(&Plan {
            form: "one".into(),
            steps: vec![typed(), save()]
        })
        .is_ok());
}
#[test]
#[ignore = "Own signed Parts desk test window only"]
fn live_form() {
    let limit = std::env::var("PILOT_LIMIT_WINDOW_PID")
        .expect("isolated test PID")
        .parse::<i32>()
        .unwrap();
    let open = || {
        let job = Form::bind(Intent::parse(REQUEST).unwrap())
            .unwrap()
            .expect("bound test window");
        assert_eq!(job.pid, limit);
        assert_eq!(job.title, "Parts desk");
        assert_eq!(normalized(&job.app), "orders");
        job
    };
    let text = "Please confirm stock on the label printers.";
    let plan = |f: &Form| {
        let id = |s: &str| {
            1 + f
                .fields
                .iter()
                .position(|c| c.name == s)
                .unwrap_or_else(|| {
                    panic!(
                        "missing {s} in test controls {:?}",
                        f.fields.iter().map(|c| &c.name).collect::<Vec<_>>()
                    )
                })
        };
        Plan {
            form: f.ticket.clone(),
            steps: vec![
                step(id("Request number"), Action::Write, "P416"),
                step(id("Assigned team"), Action::Write, "Parts"),
                step(id("Reply"), Action::Write, text),
                step(id("Reviewed for pickup"), Action::Check, ""),
                step(id("Save draft"), Action::Press, ""),
            ],
        }
    };
    let stopped = open();
    let steps = plan(&stopped);
    let e = stopped.execute(steps, || false);
    assert_eq!(e.problem, Some(CANCELLED));
    assert_eq!(e.edited, 0);
    let stale = open();
    let steps = plan(&stale);
    let fixture = Surface::form(&stale.window().unwrap(), false).unwrap();
    let first = &fixture.controls[steps.steps[0].id - 1].1;
    let second = &fixture.controls[steps.steps[1].id - 1].1;
    assert_eq!(first.str_attr("AXValue").as_deref(), Some(""));
    second.set_str("AXValue", "Changed in another app").unwrap();
    let e = stale.execute(steps, || true);
    assert_eq!(e.problem, Some(MOVED));
    assert_eq!(first.str_attr("AXValue").as_deref(), Some(""));
    assert_eq!(
        second.str_attr("AXValue").as_deref(),
        Some("Changed in another app")
    );
    second.set_str("AXValue", "").unwrap();
    if let Some(folder) = std::env::var_os("PILOT_TEST_REPRICE") {
        let file = std::path::Path::new(&folder).join("refresh-total");
        let reprice = || {
            use std::io::Write;
            std::fs::File::create_new(&file)
                .unwrap()
                .write_all(b"P416")
                .unwrap();
            for _ in 0..100 {
                if !file.exists() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(12))
            }
            panic!("test application did not acknowledge the data change")
        };
        let prior = open();
        let steps = plan(&prior);
        assert!(prior.words.iter().any(|s| s == "$466.95"));
        assert!(!prior.words.iter().any(|s| s == "$1380.90"));
        reprice();
        let changed = prior.execute(steps, || true);
        assert!(changed
            .problem
            .is_some_and(|s| s.starts_with("The source changed")));
        assert_eq!(changed.edited, 0);
        assert_eq!(first.str_attr("AXValue").as_deref(), Some(""));
        assert_eq!(second.str_attr("AXValue").as_deref(), Some(""));
        reprice();
        println!("source change held, unrelated rows excluded");
    }
    let ok = open();
    let steps = plan(&ok);
    let e = ok.execute(steps, || true);
    println!("{}", e.message());
    assert!(e.problem.is_none());
    assert_eq!(e.edited, 3);
    assert_eq!(e.toggled, 1);
    assert_eq!(e.button, Some("The app shows Saved."));
}

#[test]
fn model_only_supplies_missing_text() {
    let job = Form {
        ticket: "turn01".into(),
        intent: Intent::parse(REQUEST).unwrap(),
        pid: 0,
        id: 0,
        app: String::new(),
        title: String::new(),
        fields: vec![
            field(Kind::Text, "Request number", ""),
            field(Kind::Button, "Save draft", ""),
            field(Kind::Text, "Assigned team", ""),
            field(Kind::Text, "Reply", ""),
            field(Kind::Toggle, "Reviewed for pickup", "false"),
            field(Kind::Button, "Send", ""),
            field(Kind::Text, "Unrelated", "private work"),
        ],
        words: vec![
            "P416".into(),
            "Desktop label printer".into(),
            "3".into(),
            "$466.95".into(),
        ],
    };
    let questions = || Questions::from_form(&job).unwrap();
    let spec = questions().schema(&job);
    assert_eq!(spec["required"], json!(["form", "ready", "field4"]));
    let prompt = questions().prompt(&job).to_string();
    assert!(
        !prompt.contains("private work")
            && !prompt.contains("Unrelated")
            && !prompt.contains("Send")
    );
    let text = "Are the three printers in stock at $466.95 total?";
    let mut reply = json!({"form":"turn01","ready":true,"field4":text});
    let ok = questions().finish(&job, &reply.to_string()).unwrap();
    assert_eq!(ok.steps.len(), 5);
    assert_eq!(ok.steps[0].value, "P416");
    assert_eq!(ok.steps[1].value, "Parts");
    assert_eq!(ok.steps[2].value, text);
    assert_eq!(ok.steps[3].action, Action::Check);
    assert_eq!(ok.steps[4].id, 2);
    for (field, value) in [
        ("form", json!("turn00")),
        ("ready", json!(false)),
        ("field4", json!("Do you have $480 in stock?")),
        ("field4", json!("")),
        ("field4", json!(null)),
        ("field7", json!("bad")),
    ] {
        let mut changed = reply.clone();
        changed[field] = value;
        assert!(questions().finish(&job, &changed.to_string()).is_err());
    }
    reply.as_object_mut().unwrap().remove("field4");
    assert!(questions().finish(&job, &reply.to_string()).is_err());
    assert!(questions().finish(&job, "I saved it").is_err());
}

#[test]
#[ignore = "Read only. Requires the exact PID and ID of an idle test window"]
fn compare_control_reads() {
    let pid: i32 = std::env::var("PILOT_LIMIT_WINDOW_PID")
        .unwrap()
        .parse()
        .unwrap();
    let id: u32 = std::env::var("PILOT_TEST_AX_WINDOW")
        .unwrap()
        .parse()
        .unwrap();
    let owner = || {
        let w = sys::visible_window(id).expect("test window unavailable");
        assert!(w.id == id && w.pid == pid && pid > 0);
        assert!(w.app == "Calculator" || w.app == "Orders" && w.title == "Parts desk");
        w
    };
    let sample = |batch| {
        let w = owner();
        let start = Instant::now();
        let surface = if batch {
            Surface::get(&w, true)
        } else {
            Surface::observe(&w, true, Region::Body, |_| ControlMetadata::scalar())
        }
        .expect("observation unavailable");
        let elapsed = start.elapsed().as_micros();
        assert!(!surface.controls.is_empty());
        (elapsed, surface)
    };
    let mut latency = [vec![], vec![]];
    let mut nodes = 0;
    let mut controls = 0;
    for i in 0..42 {
        let first = i % 2 == 0;
        let (x, a) = sample(first);
        let (y, b) = sample(!first);
        assert_eq!(a.controls.len(), b.controls.len());
        assert!(a
            .controls
            .iter()
            .zip(&b.controls)
            .all(|((c, _), (d, _))| c.same(d) && c.value == d.value));
        assert!(a.words == b.words && a.display == b.display);
        nodes = a.nodes;
        controls = a.controls.len();
        if i >= 2 {
            latency[first as usize].push(x);
            latency[!first as usize].push(y);
        }
    }
    for (method, times) in ["scalar", "batch"].iter().zip(&mut latency) {
        times.sort_unstable();
        eprintln!(
            "method={method} pairs={} nodes={nodes} controls={controls} median_us={} p95_us={}",
            times.len(),
            times[times.len() / 2],
            times[(times.len() * 95).div_ceil(100) - 1]
        );
    }
}
