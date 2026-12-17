//! Holds off idle sleep while an agent is using this computer. A MacBook on
//! battery sleeps after a minute of quiet, which a thinking model can outlast.
//!
//! Each hold ends by itself, so nothing has to remember to let go, and the
//! screen still sleeps and locks as the owner set it.

use std::sync::atomic::{AtomicUsize, Ordering};

static CALLS: AtomicUsize = AtomicUsize::new(0);

/// Held for the length of a tool call: the computer stays awake, and the engine
/// is known to be busy.
pub struct Working;

pub fn working() -> Working {
    CALLS.fetch_add(1, Ordering::SeqCst);
    stay();
    Working
}

impl Drop for Working {
    fn drop(&mut self) {
        CALLS.fetch_sub(1, Ordering::SeqCst);
        // Counts the time from the end of a long call, not from its start.
        stay();
    }
}

#[cfg(unix)]
pub fn idle() -> bool {
    CALLS.load(Ordering::SeqCst) == 0
}

/// Called for every tool call.
#[cfg(target_os = "macos")]
pub fn stay() {
    use crate::mac::ffi::{cfstr, CFStringRef};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const HOLD: Duration = Duration::from_secs(300);
    const RENEW: Duration = Duration::from_secs(30);

    extern "C" {
        fn IOPMAssertionCreateWithDescription(kind: CFStringRef, name: CFStringRef, details: CFStringRef, reason: CFStringRef, bundle: CFStringRef, timeout: f64, action: CFStringRef, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    static HELD: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_some_and(|(_, since)| since.elapsed() < RENEW) {
        return;
    }
    let (kind, name, action) = (cfstr("PreventUserIdleSystemSleep"), cfstr("Pilot is working"), cfstr("TimeoutActionRelease"));
    let none = std::ptr::null();
    let mut id = 0;
    let failed = unsafe { IOPMAssertionCreateWithDescription(kind.get(), name.get(), none, none, none, HOLD.as_secs_f64(), action.get(), &mut id) };
    if failed != 0 {
        return;
    }
    // The new hold first, so there is never a gap between the two.
    if let Some((old, _)) = held.replace((id, Instant::now())) {
        if old != id {
            unsafe { IOPMAssertionRelease(old) };
        }
    }
}

#[cfg(windows)]
pub fn stay() {
    // Without ES_CONTINUOUS this only restarts the idle timer, as a key press would.
    const ES_SYSTEM_REQUIRED: u32 = 1;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }
    unsafe { SetThreadExecutionState(ES_SYSTEM_REQUIRED) };
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn stay() {}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn a_call_in_flight_is_not_idle() {
        let call = super::working();
        assert!(!super::idle());
        drop(call);
        assert!(super::idle());
    }

    #[test]
    fn the_system_lists_one_hold_however_often_it_is_asked() {
        super::stay();
        super::stay();
        let list = std::process::Command::new("/usr/bin/pmset").args(["-g", "assertions"]).output().unwrap();
        let mine = format!("pid {}(", std::process::id());
        let held = String::from_utf8_lossy(&list.stdout).lines().filter(|l| l.contains(&mine) && l.contains("Pilot is working")).count();
        assert_eq!(held, 1);
    }
}
