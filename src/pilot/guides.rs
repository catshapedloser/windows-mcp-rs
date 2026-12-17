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

async fn deliver(items: Vec<Value>, see: bool) -> Result<(usize, Value), String> {
    if items.is_empty() {
        return Err("No targets resolved".into());
    }
    let needed = items.iter().filter(|v| v["shape"] != "clear").count();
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
    Ok((count, ack))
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
