//! A second job, asked for while the first is still working. It runs on its own
//! model lane and stays behind: it never brings a window forward.

use super::codex::Sink;
use serde_json::Value;

/// Ways of asking for both at once, matched as whole words.
const ALONGSIDE: &[&str] = &[
    "in the background",
    "in background",
    "in the terminal",
    "meanwhile",
    "in the meantime",
    "at the same time",
    "in parallel",
    "on the side",
    "while you do that",
    "while you are doing that",
    "while youre doing that",
    "while you work",
    "while that runs",
    "while thats running",
    "while that is running",
];

pub fn asked(text: &str) -> bool {
    let plain: String = text
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '\u{2019}'))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let said = format!(" {} ", plain.split_whitespace().collect::<Vec<_>>().join(" "));
    ALONGSIDE.iter().any(|phrase| said.contains(&format!(" {phrase} ")))
}

/// Told to the model on the second lane with every turn.
pub const NOTE: &str = "This is a second job. Another of the owner's jobs is still working on screen, so stay behind it: use the shell, files and background app actions, open apps with `open -g`, and never bring a window forward, move the real pointer or type into the app in front.";

/// Marks everything the second lane says, so the app can show it beside the
/// main job without touching that job's status.
pub(super) fn tagged(main: Sink) -> Sink {
    let (lane, mut said) = tokio::sync::mpsc::channel::<(u64, Value)>(32);
    tokio::spawn(async move {
        while let Some((to, mut packet)) = said.recv().await {
            if let Some(fields) = packet.as_object_mut() {
                fields.insert("lane".into(), "side".into());
            }
            if main.send((to, packet)).await.is_err() {
                break;
            }
        }
    });
    lane
}

/// Per-window lease helper delegating to `AF-29` `window_lease::LaneLeaseScheduler`
/// (`30 s` TTL, canonical deadlock-free multi-resource leases, monotonic fencing tokens).
struct WindowLeases {
    sched: super::window_lease::LaneLeaseScheduler,
}

impl Default for WindowLeases {
    fn default() -> Self {
        Self {
            sched: super::window_lease::LaneLeaseScheduler::new(Self::TTL.as_millis() as u64),
        }
    }
}

impl WindowLeases {
    const TTL: std::time::Duration = std::time::Duration::from_secs(30);

    fn try_acquire(
        &mut self,
        window_id: u32,
        lane_id: &str,
        now_ms: u64,
    ) -> Result<u64, String> {
        match self.sched.try_acquire_all(
            lane_id,
            &[super::window_lease::ResourceKey::Window(window_id)],
            now_ms,
        ) {
            super::window_lease::AcquireOutcome::Granted { fence_token, .. } => Ok(fence_token),
            super::window_lease::AcquireOutcome::Conflict { held_by_lane, .. } => Err(format!(
                "Window {window_id} is leased by active lane '{held_by_lane}'; wait or use a different window."
            )),
            super::window_lease::AcquireOutcome::InvalidRequest { reason } => {
                Err(format!("Invalid window lease request: {reason}"))
            }
        }
    }

    fn release_lane(&mut self, lane_id: &str) {
        let _ = self.sched.release_lane(lane_id);
    }
}

/// Acquires or refreshes a fenced lease on `window_id` for `lane_id` via `AF-29` `LaneLeaseScheduler`.
pub fn try_acquire_window(window_id: u32, lane_id: &str) -> Result<(), String> {
    match super::window_lease::try_acquire_global(
        lane_id,
        &[super::window_lease::ResourceKey::Window(window_id)],
    ) {
        super::window_lease::AcquireOutcome::Granted { .. } => Ok(()),
        super::window_lease::AcquireOutcome::Conflict { held_by_lane, .. } => Err(format!(
            "Window {window_id} is leased by active lane '{held_by_lane}'; wait or use a different window."
        )),
        super::window_lease::AcquireOutcome::InvalidRequest { reason } => {
            Err(format!("Invalid window lease request: {reason}"))
        }
    }
}

/// Releases all resource leases held by `lane_id` when its request completes.
pub fn release_lane_windows(lane_id: &str) {
    let _ = super::window_lease::release_lane_global(lane_id);
}

/// Host memory pressure tier used to scale concurrent execution lanes (`AF-15`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryPressure {
    Nominal,
    Warning,
    Critical,
}

impl MemoryPressure {
    pub const fn max_lanes(self, configured_cap: usize) -> usize {
        let cap = if configured_cap < 1 {
            1
        } else if configured_cap > 4 {
            4
        } else {
            configured_cap
        };
        match self {
            Self::Nominal => cap,
            Self::Warning => {
                if cap > 2 {
                    2
                } else {
                    cap
                }
            }
            Self::Critical => 1,
        }
    }
}

/// Reads the live macOS VM memory pressure level (`kern.memorystatus_vm_pressure_level`),
/// degrading gracefully to `Nominal` if unavailable.
pub fn current_memory_pressure() -> MemoryPressure {
    let out = std::process::Command::new("sysctl")
        .args(["-n", "kern.memorystatus_vm_pressure_level"])
        .output();
    let Ok(out) = out else {
        return MemoryPressure::Nominal;
    };
    match String::from_utf8_lossy(&out.stdout).trim() {
        "4" => MemoryPressure::Critical,
        "2" => MemoryPressure::Warning,
        _ => MemoryPressure::Nominal,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    pub id: String,
    pub window_id: Option<u32>,
    pub uses_foreground: bool,
}

/// Bounded multi-lane execution pool (`<= 4` total lanes, at most 1 foreground lane,
/// per-window lease isolation, automatic cap reduction under memory pressure).
pub struct LanePool {
    configured_cap: usize,
    active: std::collections::HashMap<String, Lane>,
    window_leases: std::collections::HashMap<u32, String>,
    foreground_owner: Option<String>,
}

impl LanePool {
    pub fn new(configured_cap: usize) -> Self {
        Self {
            configured_cap: configured_cap.clamp(1, 4),
            active: std::collections::HashMap::new(),
            window_leases: std::collections::HashMap::new(),
            foreground_owner: None,
        }
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn admit(
        &mut self,
        lane_id: &str,
        window_id: Option<u32>,
        uses_foreground: bool,
        pressure: MemoryPressure,
    ) -> Result<(), &'static str> {
        if self.active.contains_key(lane_id) {
            return Err("lane id already active");
        }
        let limit = pressure.max_lanes(self.configured_cap);
        if self.active.len() >= limit {
            return Err("lane pool at capacity for current memory pressure");
        }
        if uses_foreground && self.foreground_owner.is_some() {
            return Err("foreground lane already occupied");
        }
        if let Some(wid) = window_id {
            if let Some(owner) = self.window_leases.get(&wid) {
                if owner != lane_id {
                    return Err("target window leased by another active lane");
                }
            }
            self.window_leases.insert(wid, lane_id.to_owned());
        }
        if uses_foreground {
            self.foreground_owner = Some(lane_id.to_owned());
        }
        self.active.insert(
            lane_id.to_owned(),
            Lane {
                id: lane_id.to_owned(),
                window_id,
                uses_foreground,
            },
        );
        Ok(())
    }

    pub fn release(&mut self, lane_id: &str) {
        if let Some(lane) = self.active.remove(lane_id) {
            if let Some(wid) = lane.window_id {
                if self.window_leases.get(&wid).map(String::as_str) == Some(lane_id) {
                    self.window_leases.remove(&wid);
                }
            }
            if self.foreground_owner.as_deref() == Some(lane_id) {
                self.foreground_owner = None;
            }
        }
    }

    pub fn clear(&mut self) {
        self.active.clear();
        self.window_leases.clear();
        self.foreground_owner = None;
    }

    pub fn leased_windows(&self) -> std::collections::HashSet<u32> {
        self.window_leases.keys().copied().collect()
    }
}

pub fn global_lane_pool() -> &'static std::sync::Mutex<LanePool> {
    static POOL: std::sync::OnceLock<std::sync::Mutex<LanePool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| std::sync::Mutex::new(LanePool::new(4)))
}

pub fn active_lane_count() -> u8 {
    global_lane_pool()
        .lock()
        .map(|p| p.active_count().min(u8::MAX as usize) as u8)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_that_ask_for_both_start_a_second_job() {
        for said in [
            "In the background, check how full my disk is",
            "Meanwhile draft a reply to Sam",
            "and while you're doing that look up the part number",
            "run it in the terminal",
            "open my calendar at the same time",
        ] {
            assert!(asked(said), "{said}");
        }
        for said in [
            "change the background color to blue",
            "actually open Notes instead",
            "wait, use the other window",
            "what time is it",
        ] {
            assert!(!asked(said), "{said}");
        }
    }

    #[tokio::test]
    async fn the_second_lane_says_which_lane_it_is() {
        let (main, mut heard) = tokio::sync::mpsc::channel(4);
        tagged(main).send((7, serde_json::json!({"phase":"codex_text"}))).await.unwrap();
        let (to, packet) = heard.recv().await.unwrap();
        assert_eq!((to, packet["lane"].as_str()), (7, Some("side")));
    }

    #[test]
    fn window_leases_prevent_cross_lane_collisions_and_release_cleanly() {
        let mut table = WindowLeases::default();
        let now = 1_000u64;
        let tok1 = table.try_acquire(101, "lane-main", now).unwrap();
        let tok2 = table.try_acquire(101, "lane-main", now + 10).unwrap();
        assert!(tok2 > tok1, "re-entrant same lane refreshes with strictly monotonic fence token");
        assert!(table.try_acquire(101, "lane-side-1", now + 20).is_err(), "other lane blocked");
        assert!(table.try_acquire(202, "lane-side-1", now + 30).is_ok(), "different window allowed");
        table.release_lane("lane-main");
        assert!(table.try_acquire(101, "lane-side-1", now + 40).is_ok(), "released window available");
        let later = now + WindowLeases::TTL.as_millis() as u64 + 1_000;
        assert!(table.try_acquire(101, "lane-side-2", later).is_ok(), "expired lease auto-released");
    }

    #[test]
    fn lane_pool_enforces_4_lane_cap_window_leases_and_memory_pressure_scaling() {
        let mut pool = LanePool::new(4);
        assert!(pool.admit("main", Some(101), true, MemoryPressure::Nominal).is_ok());
        assert_eq!(
            pool.admit("fg2", Some(202), true, MemoryPressure::Nominal),
            Err("foreground lane already occupied")
        );
        assert_eq!(
            pool.admit("bg1", Some(101), false, MemoryPressure::Nominal),
            Err("target window leased by another active lane")
        );
        assert!(pool.admit("bg1", Some(202), false, MemoryPressure::Nominal).is_ok());
        assert!(pool.admit("bg2", Some(303), false, MemoryPressure::Nominal).is_ok());
        assert!(pool.admit("bg3", None, false, MemoryPressure::Nominal).is_ok());
        assert_eq!(pool.active_count(), 4);
        assert!(pool.leased_windows().contains(&101));
        assert_eq!(
            pool.admit("bg4", Some(404), false, MemoryPressure::Nominal),
            Err("lane pool at capacity for current memory pressure")
        );

        pool.release("bg2");
        pool.release("bg3");
        assert_eq!(pool.active_count(), 2);
        assert_eq!(
            pool.admit("bg2", Some(303), false, MemoryPressure::Warning),
            Err("lane pool at capacity for current memory pressure")
        );

        pool.release("main");
        assert!(pool.admit("bg_reclaim", Some(101), true, MemoryPressure::Warning).is_ok());
        pool.clear();
        assert_eq!(pool.active_count(), 0);
    }
}
