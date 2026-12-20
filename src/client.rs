//! UI references belong to a client, not to the most recent caller.
//! Keep one selection per stdio connection or authenticated HTTP session;
//! OS workers and concurrent Batch branches explicitly inherit it.
#[cfg(target_os = "macos")]
use crate::mac::ax::Label;
#[cfg(not(target_os = "macos"))]
use crate::worker::Label;
use std::collections::HashMap;
use std::{
    future::Future,
    sync::{
        atomic::{AtomicI32, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};
pub type Labels = Arc<RwLock<(Instant, Arc<Vec<Label>>)>>;
pub struct Client {
    pub id: String,
    pub labels: Labels,
    pub generation: AtomicU64,
    pub target: AtomicI32,
    /// Works beside another job: never brings a window forward.
    pub aside: std::sync::atomic::AtomicBool,
    /// Calls arrive from a linked computer.
    pub linked: std::sync::atomic::AtomicBool,
    /// Client declared itself as Claude / Anthropic during MCP `initialize`.
    pub anthropic_client: std::sync::atomic::AtomicBool,
    pub diff: crate::agent::SnapshotDiffState,
    #[cfg(target_os = "macos")]
    pub(crate) visual: Arc<crate::mac::look::VisualState>,
}
impl Client {
    pub fn fresh() -> Arc<Self> {
        let now = Instant::now();
        let client = Arc::new(Client {
            id: crate::util::rand_token(18),
            labels: Arc::new(RwLock::new((
                now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                Arc::new(Vec::new()),
            ))),
            generation: AtomicU64::new(1),
            target: AtomicI32::new(0),
            aside: Default::default(),
            linked: Default::default(),
            anthropic_client: Default::default(),
            diff: crate::agent::SnapshotDiffState::new(),
            #[cfg(target_os = "macos")]
            visual: Arc::new(crate::mac::look::VisualState::default()),
        });
        #[cfg(target_os = "macos")]
        {
            let mut slots = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            slots.retain(|weak| weak.strong_count() != 0);
            slots.push(Arc::downgrade(&client));
        }
        client
    }
}

/// True for a call that arrived from a linked computer.
pub fn linked() -> bool {
    current().is_some_and(|c| c.linked.load(std::sync::atomic::Ordering::Relaxed))
}

/// True when an MCP client name or User-Agent identifies Claude / Anthropic,
/// allowing Anthropic-only `_meta` hints without leaking them to Antigravity
/// or other MCP hosts.
pub fn is_anthropic_client_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("claude") || low.contains("anthropic")
}

/// True when the active MCP session declared itself as Claude / Anthropic.
pub fn is_anthropic_client() -> bool {
    current().is_some_and(|c| c.anthropic_client.load(Ordering::Relaxed))
}

/// The computers this call may be forwarded to. A linked computer's call stays here.
pub fn reach(st: &crate::AppState) -> Option<&Arc<crate::hub::Hub>> {
    st.hub.as_ref().filter(|_| !linked())
}

// Track only weak references. A privacy reset reaches inactive HTTP clients
// and concurrent stdio sessions without extending the lifetime of any client.
#[cfg(target_os = "macos")]
static ACTIVE: Mutex<Vec<std::sync::Weak<Client>>> = Mutex::new(Vec::new());
#[cfg(target_os = "macos")]
pub fn active() -> Vec<Arc<Client>> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect()
}
#[cfg(target_os = "macos")]
pub fn invalidate_desktop() {
    for client in active() {
        client.generation.fetch_add(1, Ordering::AcqRel);
        client.target.store(0, Ordering::Release);
        client.diff.clear();
        let mut labels = client.labels.write().unwrap_or_else(|e| e.into_inner());
        *labels = (Instant::now(), Arc::new(Vec::new()));
    }
}
pub fn scoped_blocking<R: Send + 'static>(
    f: impl FnOnce() -> R + Send + 'static,
) -> tokio::task::JoinHandle<R> {
    let owner = current();
    tokio::task::spawn_blocking(move || scope(owner, f))
}
tokio::task_local! {pub static CURRENT:Arc<Client>;}
pub fn current() -> Option<Arc<Client>> {
    CURRENT.try_with(Arc::clone).ok()
}
pub fn labels(fallback: &Labels) -> Labels {
    CURRENT
        .try_with(|c| c.labels.clone())
        .unwrap_or_else(|_| fallback.clone())
}
pub fn last_pid(backup: &AtomicI32) -> i32 {
    CURRENT
        .try_with(|c| c.target.load(Ordering::Acquire))
        .unwrap_or_else(|_| backup.load(Ordering::Acquire))
}
pub fn record_pid(backup: &AtomicI32, pid: i32) {
    if CURRENT
        .try_with(|c| c.target.store(pid, Ordering::Release))
        .is_err()
    {
        backup.store(pid, Ordering::Release);
    }
}
pub fn update(st: &crate::AppState, text: &str, diff: bool) -> String {
    CURRENT
        .try_with(|c| c.diff.update_and_diff(text, diff))
        .unwrap_or_else(|_| st.snap_diff.update_and_diff(text, diff))
}
pub fn since_last_look(st: &crate::AppState, text: &str) -> String {
    CURRENT
        .try_with(|c| c.diff.since_last_look(text))
        .unwrap_or_else(|_| st.snap_diff.since_last_look(text))
}
pub fn scope<R>(who: Option<Arc<Client>>, run: impl FnOnce() -> R) -> R {
    if let Some(c) = who {
        CURRENT.sync_scope(c, run)
    } else {
        run()
    }
}
pub fn spawn<R: Send + 'static>(
    jobs: &mut tokio::task::JoinSet<R>,
    task: impl Future<Output = R> + Send + 'static,
) {
    if let Some(owner) = current() {
        jobs.spawn(CURRENT.scope(owner, task));
    } else {
        jobs.spawn(task);
    }
}

#[derive(Default)]
pub struct Sessions {
    slots: Mutex<HashMap<String, (Instant, Arc<Client>)>>,
}
impl Sessions {
    fn put(items: &mut HashMap<String, (Instant, Arc<Client>)>, name: String, client: Arc<Client>) {
        if items.len() >= 128 {
            if let Some(old) = items
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
            {
                items.remove(&old);
            }
        }
        items.insert(name, (Instant::now(), client));
    }
    pub fn register(&self, id: String, c: Arc<Client>) {
        Self::put(
            &mut self.slots.lock().unwrap_or_else(|e| e.into_inner()),
            id,
            c,
        )
    }
    pub fn remove(&self, id: &str) {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }
    pub fn lookup(&self, key: &str, create: bool) -> Option<Arc<Client>> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((time, c)) = slots.get_mut(key) {
            *time = Instant::now();
            return Some(c.clone());
        }
        if !create {
            return None;
        }
        let client = Client::fresh();
        Self::put(&mut slots, key.into(), client.clone());
        Some(client)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn visual_references_follow_the_client_through_workers() {
        use crate::mac::look::*;
        let a = Client::fresh();
        let b = Client::fresh();
        for (client, label) in [(a.clone(), "alpha"), (b.clone(), "beta")] {
            CURRENT
                .scope(client, async move {
                    scoped_blocking(move || replace_visual_labels(vec![(label.into(), (42, 17))]))
                        .await
                        .unwrap();
                })
                .await;
        }
        for (client, label) in [(a.clone(), "alpha"), (b.clone(), "beta")] {
            scope(Some(client), || {
                assert_eq!(resolve_visual_label("#v1").unwrap().1, label)
            });
        }
        clear_ocr_cache();
        for client in [a, b] {
            scope(Some(client), || {
                assert!(resolve_visual_label("#v1").is_none())
            });
        }
    }
    #[tokio::test]
    async fn parallel_clients_cannot_retarget_one_another() {
        let sessions = Sessions::default();
        let a = sessions.lookup("a", true).unwrap();
        let b = sessions.lookup("b", true).unwrap();
        assert_ne!(a.id, b.id);
        let mut jobs = tokio::task::JoinSet::new();
        static FALLBACK: AtomicI32 = AtomicI32::new(0);
        for (id, pid) in [("a", 100), ("b", 200)] {
            let client = sessions.lookup(id, false).unwrap();
            CURRENT
                .scope(client, async {
                    record_pid(&FALLBACK, pid);
                    spawn(&mut jobs, async move {
                        tokio::task::yield_now().await;
                        assert_eq!(last_pid(&FALLBACK), pid);
                        let owner = current();
                        tokio::task::spawn_blocking(move || {
                            scope(owner, || assert_eq!(last_pid(&FALLBACK), pid))
                        })
                        .await
                        .unwrap();
                    });
                })
                .await;
        }
        while let Some(job) = jobs.join_next().await {
            job.unwrap();
        }
        assert_eq!(last_pid(&FALLBACK), 0);
        sessions.remove("a");
        assert!(sessions.lookup("a", false).is_none());
        assert!(Arc::ptr_eq(&b, &sessions.lookup("b", false).unwrap()))
    }
}
