//! Does each permission actually work? macOS answers "granted" from a list, but a
//! reinstall or a re-sign can leave an entry that says yes while every real call fails.
//! The doctor reads one live thing per permission and this file judges what it saw.
//! No OS calls here: the caller passes in what it measured, so every case is testable.

/// What one live read came back with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Worked,
    Failed,
    /// There was nothing to read, for example no other app had a window open.
    NotTried,
}

/// Everything the doctor measured, flags first, live reads second.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub ax_flag: bool,
    pub ax_read: Probe,
    pub screen_flag: bool,
    /// Other apps' window titles are visible only with Screen Recording.
    pub names: Probe,
    /// A captured corner of the screen held more than one colour.
    pub frame: Probe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grade {
    Ready,
    /// The list does not allow it. One toggle fixes it.
    FixNow,
    /// The list says yes but the live read failed. A stale entry.
    DeadGrant,
    CannotTell,
}

impl Grade {
    pub fn label(self) -> &'static str {
        match self {
            Grade::Ready => "ready",
            Grade::FixNow => "needs a toggle",
            Grade::DeadGrant => "allowed but not working",
            Grade::CannotTell => "could not check",
        }
    }
    pub fn broken(self) -> bool {
        matches!(self, Grade::FixNow | Grade::DeadGrant)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub what: &'static str,
    pub grade: Grade,
    pub say: String,
}

const RESET_STEPS: &str = "In System Settings, Privacy and Security, select CircuitPaw Pilot, press the minus button, add it again with the plus button, then quit and reopen Pilot.";

pub fn judge(s: &Seen) -> Vec<Finding> {
    vec![accessibility(s), screen(s)]
}

fn accessibility(s: &Seen) -> Finding {
    let what = "Accessibility";
    let (grade, say) = match (s.ax_flag, s.ax_read) {
        (false, _) => (Grade::FixNow, "Open System Settings, Privacy and Security, Accessibility, and turn on CircuitPaw Pilot.".to_string()),
        (true, Probe::Worked) => (Grade::Ready, "Read a live control from the front app.".to_string()),
        (true, Probe::Failed) => (Grade::DeadGrant, RESET_STEPS.to_string()),
        (true, Probe::NotTried) => (Grade::CannotTell, "No app was in front to read. Click any app and run the check again.".to_string()),
    };
    Finding { what, grade, say }
}

fn screen(s: &Seen) -> Finding {
    let what = "Screen Recording";
    let (grade, say) = if !s.screen_flag {
        (Grade::FixNow, "Open System Settings, Privacy and Security, Screen Recording, and turn on CircuitPaw Pilot, then reopen it.".to_string())
    } else {
        match (s.names, s.frame) {
            (Probe::Failed, _) => (Grade::DeadGrant, RESET_STEPS.to_string()),
            (Probe::Worked, Probe::Failed) => (Grade::DeadGrant, RESET_STEPS.to_string()),
            (Probe::Worked, _) => (Grade::Ready, "Read another app's window title and captured the screen.".to_string()),
            (Probe::NotTried, _) => (Grade::CannotTell, "No other app had a window open. Open one and run the check again.".to_string()),
        }
    };
    Finding { what, grade, say }
}

/// One verdict for the exit code: 0 all fine or unknown, 2 when something needs fixing.
pub fn exit_code(findings: &[Finding]) -> i32 {
    if findings.iter().any(|f| f.grade.broken()) {
        2
    } else {
        0
    }
}

/// A captured BGRA corner counts as real when it holds at least `NEEDED` different
/// colours among a spread of samples. A blank or denied capture is one flat colour.
pub fn frame_has_content(bgra: &[u8]) -> Probe {
    const NEEDED: usize = 8;
    if bgra.len() < 4 * 16 {
        return Probe::NotTried;
    }
    let pixels = bgra.len() / 4;
    let step = (pixels / 4096).max(1);
    let mut seen: Vec<u32> = Vec::with_capacity(NEEDED);
    let mut i = 0;
    while i < pixels {
        let p = u32::from_le_bytes([bgra[i * 4], bgra[i * 4 + 1], bgra[i * 4 + 2], 0]);
        if !seen.contains(&p) {
            seen.push(p);
            if seen.len() >= NEEDED {
                return Probe::Worked;
            }
        }
        i += step;
    }
    Probe::Failed
}

/// Count other apps' ordinary windows, and how many of them show a title.
/// `rows` is (is_ordinary_window, owned_by_someone_else, title).
pub fn names_visible(rows: &[(bool, bool, &str)]) -> Probe {
    let mut others = 0;
    let mut named = 0;
    for (ordinary, other, title) in rows {
        if *ordinary && *other {
            others += 1;
            if !title.trim().is_empty() {
                named += 1;
            }
        }
    }
    if others == 0 {
        Probe::NotTried
    } else if named > 0 {
        Probe::Worked
    } else {
        Probe::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(ax_flag: bool, ax_read: Probe, screen_flag: bool, names: Probe, frame: Probe) -> Seen {
        Seen { ax_flag, ax_read, screen_flag, names, frame }
    }

    fn grades(s: Seen) -> (Grade, Grade) {
        let f = judge(&s);
        (f[0].grade, f[1].grade)
    }

    #[test]
    fn everything_working_is_ready() {
        let g = grades(seen(true, Probe::Worked, true, Probe::Worked, Probe::Worked));
        assert_eq!(g, (Grade::Ready, Grade::Ready));
    }

    #[test]
    fn a_missing_flag_is_one_toggle_whatever_the_reads_say() {
        let g = grades(seen(false, Probe::Failed, false, Probe::Failed, Probe::Failed));
        assert_eq!(g, (Grade::FixNow, Grade::FixNow));
    }

    #[test]
    fn a_yes_in_the_list_that_fails_live_is_a_dead_grant_not_ready() {
        let g = grades(seen(true, Probe::Failed, true, Probe::Failed, Probe::Worked));
        assert_eq!(g, (Grade::DeadGrant, Grade::DeadGrant));
    }

    #[test]
    fn readable_titles_with_a_blank_frame_is_still_a_dead_screen_grant() {
        let g = grades(seen(true, Probe::Worked, true, Probe::Worked, Probe::Failed));
        assert_eq!(g.1, Grade::DeadGrant);
    }

    #[test]
    fn nothing_to_look_at_is_could_not_check_never_a_pass() {
        let g = grades(seen(true, Probe::NotTried, true, Probe::NotTried, Probe::Worked));
        assert_eq!(g, (Grade::CannotTell, Grade::CannotTell));
    }

    #[test]
    fn dead_grant_text_names_the_exact_steps() {
        let f = judge(&seen(true, Probe::Failed, true, Probe::Worked, Probe::Worked));
        assert!(f[0].say.contains("minus button"));
        assert!(f[0].say.contains("quit and reopen"));
    }

    #[test]
    fn exit_code_is_two_only_when_something_needs_fixing() {
        assert_eq!(exit_code(&judge(&seen(true, Probe::Worked, true, Probe::Worked, Probe::Worked))), 0);
        assert_eq!(exit_code(&judge(&seen(true, Probe::NotTried, true, Probe::NotTried, Probe::NotTried))), 0);
        assert_eq!(exit_code(&judge(&seen(false, Probe::Failed, true, Probe::Worked, Probe::Worked))), 2);
    }

    #[test]
    fn a_flat_frame_fails_and_a_busy_one_works() {
        let flat = vec![0u8; 4 * 1024];
        assert_eq!(frame_has_content(&flat), Probe::Failed);
        let mut busy = vec![0u8; 4 * 1024];
        for (i, px) in busy.chunks_mut(4).enumerate() {
            px[0] = (i % 16) as u8 * 11;
            px[1] = (i % 7) as u8 * 30;
        }
        assert_eq!(frame_has_content(&busy), Probe::Worked);
    }

    #[test]
    fn a_tiny_buffer_is_not_judged() {
        assert_eq!(frame_has_content(&[1, 2, 3, 4]), Probe::NotTried);
    }

    #[test]
    fn window_titles_decide_the_screen_recording_read() {
        let hidden = [(true, true, ""), (true, true, "  "), (false, true, "Dock"), (true, false, "Pilot")];
        assert_eq!(names_visible(&hidden), Probe::Failed);
        let shown = [(true, true, ""), (true, true, "Untitled")];
        assert_eq!(names_visible(&shown), Probe::Worked);
        assert_eq!(names_visible(&[(true, false, "Pilot")]), Probe::NotTried);
        assert_eq!(names_visible(&[]), Probe::NotTried);
    }
}
