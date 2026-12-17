//! One local, same-user companion owns the display. No command reply reports
//! presentation until that instance draws it. An expired frame is never retried.
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

pub struct Presentation {
    pub payload: Value,
    pub nonce: u64,
    pub reply: Option<oneshot::Sender<Result<Value, String>>>,
}
static LIVE: Mutex<Option<mpsc::Sender<Presentation>>> = Mutex::new(None);
static ID: AtomicU64 = AtomicU64::new(1);
pub fn desktop() -> bool {
    std::env::var_os("PILOT_DESKTOP").is_some()
}
pub fn register(out: mpsc::Sender<Presentation>) -> bool {
    let mut owner = LIVE.lock().unwrap_or_else(|p| p.into_inner());
    if owner
        .as_ref()
        .is_some_and(|tx| !tx.is_closed() && !tx.same_channel(&out))
    {
        return false;
    }
    *owner = Some(out);
    true
}
fn put(
    payload: Value,
    reply: Option<oneshot::Sender<Result<Value, String>>>,
) -> Result<(), String> {
    let owner = LIVE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .ok_or("Pilot controls are not open")?;
    let nonce = if reply.is_some() {
        ID.fetch_add(1, Ordering::Relaxed)
    } else {
        0
    };
    if payload.to_string().len() > 54000 {
        return Err("Presentation is too large".into());
    }
    owner
        .try_send(Presentation {
            payload,
            nonce,
            reply,
        })
        .map_err(|_| "Pilot display unavailable or busy".to_string())
}
pub fn hint(item: Value) {
    let _ = put(json!([item]), None);
}
/// Sends the app a whole packet of its own, not a set of marks.
pub fn tell(packet: Value) {
    debug_assert!(packet.is_object());
    let _ = put(packet, None);
}
/// A slow application may spend seconds inside Accessibility. Only perform
/// reads on this worker. No timed-out operation can paint or send anything.
pub async fn inspect<T: Send + 'static>(
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let slot = SLOTS.try_acquire().map_err(|_| "Window lookup is busy")?;
    let task = crate::client::scoped_blocking(move || {
        let _slot = slot;
        read()
    });
    tokio::select! {
        biased;
        _=crate::interrupt::global().cancelled()=>Err("Guide cancelled".into()),
        r=tokio::time::timeout(Duration::from_millis(120),task)=>r.map_err(|_|"Window did not respond in time. No guide drawn.")?
            .map_err(|_|"Cannot verify the window")?
    }
}

/// Overlay metadata needs the active app and window title only. WindowServer
/// already gives us both in the common case. Check all windows for that PID,
/// and fall back to the full guard whenever metadata is incomplete.
pub fn visible(target: Option<u32>) -> Result<(), String> {
    use crate::mac::sys;
    let privacy = crate::privacy::global();
    let blocked = "Private window active. Guide hidden.";
    let Some(pid) = sys::front_pid() else {
        return Err("No active desktop".into());
    };
    let rows = sys::windows_cg_only();
    let mut checked = false;
    let mut missing = false;
    let mut found = target.is_none();
    for w in rows.iter().filter(|w| w.pid == pid || Some(w.id) == target) {
        if privacy.is_sensitive_app(&w.app) || privacy.is_sensitive_app(&w.title) {
            return Err(blocked.into());
        }
        if Some(w.id) == target {
            found = true
        }
        if w.pid == pid {
            checked = true;
            missing |= w.app.trim().is_empty() || w.title.trim().is_empty();
        }
    }
    if !found {
        return Err("Guide target is no longer visible".into());
    }
    if (!checked || missing || cfg!(test)) && privacy.check_frontmost_sensitive().is_some() {
        return Err(blocked.into());
    }
    if sys::front_pid() != Some(pid) {
        return Err("Focus changed. No guide drawn.".into());
    }
    Ok(())
}
pub async fn paint(items: Vec<Value>) -> Result<usize, String> {
    deliver(items, false).await.map(|(count, _)| count)
}

/// Paints, lets captures see the marks for a moment, and says where they are
/// and how long they take to finish drawing.
pub(crate) async fn paint_to_see(items: Vec<Value>) -> Result<Option<(super::sight::Area, Duration)>, String> {
    let (_, ack) = deliver(items, true).await?;
    let edge = |i: usize| ack["box"][i].as_f64();
    Ok(edge(0).zip(edge(1)).zip(edge(2).zip(edge(3))).map(|((x, y), (w, h))| {
        let settle = Duration::from_secs_f64(ack["settle"].as_f64().unwrap_or(0.4).clamp(0.0, 8.0));
        (super::sight::Area { x, y, w, h }, settle)
    }))
}

/// The words beside a marked thing name it. The answer goes in the reply.
const NAME: usize = 48;
/// A note that points at nothing in particular is the message itself.
const NOTE: usize = 200;

/// `text` within `max` letters, ending on a sentence, a clause or a word.
fn shorten(text: &str, max: usize) -> String {
    let text = text.trim();
    let Some((end, _)) = text.char_indices().nth(max) else {
        return text.into();
    };
    // A stop counts only with a space after it, so "1.5" and "a.txt" stay whole.
    let stop = |marks: &[char]| {
        text[..end]
            .char_indices()
            .rev()
            .find(|&(at, c)| {
                marks.contains(&c) && at >= max / 3 && text[at + c.len_utf8()..].starts_with(char::is_whitespace)
            })
            .map(|(at, _)| at)
    };
    if let Some(at) = stop(&['.', '!', '?']).or_else(|| stop(&[',', ';', ':'])) {
        return text[..at].into();
    }
    let at = text[..end].rfind(char::is_whitespace).unwrap_or(end);
    format!("{}…", text[..at].trim_end())
}

/// Keeps marks from covering the screen in prose. Pilot's own cards pass as sent.
fn tidy(mut items: Vec<Value>) -> Vec<Value> {
    for item in &mut items {
        if item["tag"].as_str().is_some_and(|tag| tag.starts_with("pilot.")) {
            continue;
        }
        let sized = |key: &str| item[key].as_f64().is_some_and(|v| v > 4.0);
        let limit = match item["shape"].as_str() {
            Some("rect" | "circle" | "arrow") => NAME,
            Some("callout") if sized("w") && sized("h") => NAME,
            Some("callout" | "text" | "bubble") => NOTE,
            _ => continue,
        };
        for (key, limit) in [("text", limit), ("title", limit.min(NAME) * 2 / 3)] {
            if let Some(short) = item[key].as_str().map(|words| shorten(words, limit)) {
                item[key] = short.into();
            }
        }
    }
    items
}

async fn deliver(items: Vec<Value>, see: bool) -> Result<(usize, Value), String> {
    if items.is_empty() {
        return Err("No targets resolved".into());
    }
    let items = tidy(items);
    let needed = items.iter().filter(|v| v["shape"] != "clear").count();
    let looked_at = mark_event(&items);
    if needed > 0 {
        crate::interrupt::check_interrupt()?;
        crate::pilot::availability::require_desktop()?;
    }
    let (send, receipt) = oneshot::channel();
    let payload = if see {
        json!({"phase":"guides","see":true,"items":items})
    } else {
        Value::Array(items)
    };
    put(payload, Some(send))?;
    let ack = tokio::time::timeout(Duration::from_millis(950), receipt)
        .await
        .map_err(|_| "No display acknowledgement")?
        .map_err(|_| "Display disconnected")??;
    let count = ack["drawn"].as_u64().unwrap_or(0) as usize;
    if count != needed {
        return Err(format!("Only {count} of {needed} guide marks were drawn"));
    }
    // A phone watching this screen should be looking at what was just marked.
    if let Some(event) = looked_at.filter(|_| crate::pilot::socket::follows_actions()) {
        crate::pilot::emit(event);
    }
    Ok((count, ack))
}

/// Where a batch of marks lands: `{"phase":"mark","rect":[x,y,w,h],"drawing":bool}`
/// in screen points. Bubbles, cards and clearing are nothing to look at.
fn mark_event(items: &[Value]) -> Option<Value> {
    let mut edges: Option<[f64; 4]> = None;
    let mut drawing = false;
    for item in items {
        let n = |key: &str| item[key].as_f64();
        let found = match item["shape"].as_str().unwrap_or_default() {
            "circle" => n("x").zip(n("y")).map(|(x, y)| {
                let r = n("radius").unwrap_or(28.0);
                [x - r, y - r, x + r, y + r]
            }),
            "arrow" => n("x").zip(n("y")).zip(n("x2").zip(n("y2")))
                .map(|((x, y), (x2, y2))| [x.min(x2), y.min(y2), x.max(x2), y.max(y2)]),
            "rect" => n("x").zip(n("y")).map(|(x, y)| [x, y, x + n("w").unwrap_or(0.0), y + n("h").unwrap_or(0.0)]),
            "text" | "callout" => n("x").zip(n("y")).map(|(x, y)| [x, y, x + 200.0, y + 40.0]),
            "draw" => {
                drawing = true;
                // Where the pen first touches is enough to find the screen.
                item["strokes"][0]["d"].as_str().and_then(|path| {
                    let mut numbers = path
                        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                        .filter_map(|part| part.parse::<f64>().ok());
                    Some((numbers.next()?, numbers.next()?)).map(|(x, y)| [x, y, x + 1.0, y + 1.0])
                })
            }
            _ => None,
        };
        if let Some(b) = found.filter(|b| b.iter().all(|v| v.is_finite())) {
            edges = Some(match edges {
                None => b,
                Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
            });
        }
    }
    edges.map(|[left, top, right, bottom]| {
        json!({"phase":"mark","rect":[left, top, (right - left).max(1.0), (bottom - top).max(1.0)],"drawing":drawing})
    })
}
pub fn bubble(card: Option<&crate::overlay_draw::HudCardSpec>) -> Value {
    let Some(card) = card else {
        return json!({"shape":"clear","clear_tag":"pilot.card"});
    };
    json!({"shape":"bubble","tag":"pilot.card","replace_tag":true,"title":card.title,"text":card.body,
           "ttl_ms":card.ttl_ms,"color":card.accent,"anchor":card.anchor})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_beside_a_thing_stays_short_and_never_breaks_a_word() {
        assert_eq!(shorten("Ticket board", NAME), "Ticket board");
        assert_eq!(
            shorten("This is the ticket board. It lists every open ticket by age and owner.", NAME),
            "This is the ticket board"
        );
        assert_eq!(
            shorten("Version 1.5 of report.txt is the newest file in this folder right now", NAME),
            "Version 1.5 of report.txt is the newest file in…"
        );
        let long = "Click here ".repeat(40);
        let items = tidy(vec![
            json!({"shape":"circle","x":1,"y":2,"radius":20,"text":long}),
            json!({"shape":"text","x":1,"y":2,"text":long}),
            json!({"shape":"bubble","tag":"pilot.reply","text":long}),
        ]);
        let size = |i: usize| items[i]["text"].as_str().unwrap().chars().count();
        assert!(size(0) <= NAME, "{}", size(0));
        assert!(size(1) > NAME && size(1) <= NOTE, "{}", size(1));
        assert_eq!(size(2), long.chars().count());
    }

    #[test]
    fn a_phone_is_told_where_marks_land() {
        let at = |items: Value| mark_event(items.as_array().unwrap());
        let found = at(json!([
            {"shape":"circle","x":100,"y":200,"radius":20},
            {"shape":"rect","x":300,"y":100,"w":50,"h":40},
        ]))
        .unwrap();
        assert_eq!(found["rect"], json!([80.0, 100.0, 270.0, 120.0]));
        assert_eq!(found["drawing"], false);
        let pen = at(json!([{"shape":"draw","strokes":[{"d":"M -1400 320 L -1300 400"}]}])).unwrap();
        assert_eq!((pen["rect"][0].as_f64(), pen["drawing"].as_bool()), (Some(-1400.0), Some(true)));
        assert_eq!(at(json!([{"shape":"bubble","text":"hi"},{"shape":"clear","clear_tag":"x"}])), None);
    }
    #[tokio::test]
    async fn blocked_app_does_not_stall_the_runtime_or_paint_late() {
        let before = std::time::Instant::now();
        let stuck = inspect(|| {
            std::thread::sleep(Duration::from_millis(350));
            Ok(9)
        });
        let sibling = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            before.elapsed()
        };
        let (out, elapsed) = tokio::join!(stuck, sibling);
        assert!(out.is_err());
        assert!(elapsed < Duration::from_millis(80));
        assert!(before.elapsed() < Duration::from_millis(crate::util::time_limit(300) as u64));
    }
    #[tokio::test]
    async fn unconfirmed_render_is_never_a_success() {
        let (sender, mut rx) = mpsc::channel(2);
        assert!(register(sender));
        let task = tokio::spawn(paint(vec![json!({"shape":"rect"})]));
        let item = rx.recv().await.unwrap();
        assert!(item.nonce > 0);
        item.reply.unwrap().send(Ok(json!({"drawn":0}))).unwrap();
        assert!(task.await.unwrap().is_err());
        drop(rx);
        assert!(paint(vec![json!({"shape":"rect"})]).await.is_err());
    }
}
