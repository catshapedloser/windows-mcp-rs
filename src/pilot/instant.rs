//! Commands that need no model: a whole sentence that means one key press, one
//! scroll, one volume step or one music control. Anything longer or less plain
//! goes to the model. Beside a running job, only the sound is changed.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::mac::ax::Rect;
use crate::mac::media;
use crate::mac::sys::{self, Display, Win};
use crate::AppState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quick {
    ScrollDown,
    ScrollUp,
    Back,
    Forward,
    NewTab,
    CloseTab,
    CloseWindow,
    NextTab,
    PreviousTab,
    Reload,
    Copy,
    Paste,
    Undo,
    Redo,
    SelectAll,
    Minimize,
    VolumeUp,
    VolumeDown,
    Mute,
    Unmute,
    Pause,
    Play,
    NextSong,
    PreviousSong,
    LeftHalf,
    RightHalf,
    Fill,
    OtherScreen,
    PutBack,
    Again,
}

#[derive(Debug, PartialEq, Eq)]
enum Move {
    Keys(&'static str),
    Scroll(&'static str),
    Sound(&'static str),
    Music(media::Key),
    Place(Spot),
    Restore,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    LeftHalf,
    RightHalf,
    Fill,
    OtherScreen,
}

/// The last command done, so "again" can repeat it for a short while.
static LAST: Mutex<Option<(Quick, Instant)>> = Mutex::new(None);
const AGAIN_FOR: Duration = Duration::from_secs(30);
/// Where a window was before Pilot moved it, so "put it back" can return it.
static MOVED: Mutex<Option<(u32, Rect)>> = Mutex::new(None);

/// Each command: what may be said for it, what it does, what to report.
const TABLE: &[(Quick, &[&str], Move, &str)] = &[
    (Quick::ScrollDown, &["scroll down", "scroll down a bit", "scroll down a little", "scroll down more", "scroll down some"], Move::Scroll("down"), "Scrolled down"),
    (Quick::ScrollUp, &["scroll up", "scroll up a bit", "scroll up a little", "scroll up more", "scroll back up"], Move::Scroll("up"), "Scrolled up"),
    (Quick::Back, &["go back", "go back a page"], Move::Keys("cmd+["), "Went back"),
    (Quick::Forward, &["go forward", "go forward a page"], Move::Keys("cmd+]"), "Went forward"),
    (Quick::NewTab, &["new tab", "open a new tab", "open new tab"], Move::Keys("cmd+t"), "New tab"),
    (Quick::CloseTab, &["close tab", "close the tab", "close this tab"], Move::Keys("cmd+w"), "Closed the tab"),
    (Quick::CloseWindow, &["close window", "close the window", "close this window"], Move::Keys("cmd+w"), "Closed the window"),
    (Quick::NextTab, &["next tab", "go to the next tab"], Move::Keys("ctrl+tab"), "Next tab"),
    (Quick::PreviousTab, &["previous tab", "go to the previous tab"], Move::Keys("ctrl+shift+tab"), "Previous tab"),
    (Quick::Reload, &["reload the page", "reload this page", "refresh the page", "refresh this page"], Move::Keys("cmd+r"), "Reloaded"),
    (Quick::Copy, &["copy", "copy this", "copy it"], Move::Keys("cmd+c"), "Copied"),
    (Quick::Paste, &["paste", "paste it", "paste that", "paste here", "paste it here"], Move::Keys("cmd+v"), "Pasted"),
    (Quick::Undo, &["undo", "undo that"], Move::Keys("cmd+z"), "Undone"),
    (Quick::Redo, &["redo", "redo that"], Move::Keys("cmd+shift+z"), "Redone"),
    (Quick::SelectAll, &["select all", "select everything"], Move::Keys("cmd+a"), "Selected all"),
    (Quick::Minimize, &["minimize", "minimize this", "minimize the window", "minimize this window"], Move::Keys("cmd+m"), "Minimized"),
    (Quick::VolumeUp, &["volume up", "turn the volume up", "turn up the volume"],
        Move::Sound("set volume output volume ((output volume of (get volume settings)) + 10) without output muted"), "Volume up"),
    (Quick::VolumeDown, &["volume down", "turn the volume down", "turn down the volume"],
        Move::Sound("set volume output volume ((output volume of (get volume settings)) - 10)"), "Volume down"),
    (Quick::Mute, &["mute the sound", "mute the volume", "mute the computer", "mute the mac"], Move::Sound("set volume with output muted"), "Muted"),
    (Quick::Unmute, &["unmute the sound", "unmute the volume", "unmute the computer", "unmute the mac"], Move::Sound("set volume without output muted"), "Sound on"),
    (Quick::Pause, &["pause the music", "pause music", "pause the song", "pause the video", "pause this video", "pause this song", "stop the music"],
        Move::Music(media::Key::PlayPause), "Paused"),
    (Quick::Play, &["play the music", "play music", "play some music", "resume the music", "resume music", "resume the song", "unpause the music", "unpause"],
        Move::Music(media::Key::PlayPause), "Playing"),
    (Quick::NextSong, &["next song", "next track", "skip this song", "skip the song", "skip song", "skip this track", "skip track", "play the next song"],
        Move::Music(media::Key::Next), "Next song"),
    (Quick::PreviousSong, &["previous song", "previous track", "play the previous song", "go back a song"],
        Move::Music(media::Key::Previous), "Previous song"),
    (Quick::LeftHalf, &["put this on the left", "put it on the left", "move this to the left", "snap this left", "snap left", "left half"],
        Move::Place(Spot::LeftHalf), "Left half"),
    (Quick::RightHalf, &["put this on the right", "put it on the right", "move this to the right", "snap this right", "snap right", "right half"],
        Move::Place(Spot::RightHalf), "Right half"),
    (Quick::Fill, &["maximize", "maximize this", "maximize the window", "maximize this window", "fill the screen", "make this fill the screen"],
        Move::Place(Spot::Fill), "Filled the screen"),
    (Quick::OtherScreen, &["move this to the other screen", "move this to the other monitor", "put this on the other screen", "put this on the other monitor", "other screen"],
        Move::Place(Spot::OtherScreen), "Moved to the other screen"),
    (Quick::PutBack, &["put it back", "put it back where it was", "move it back"], Move::Restore, "Put it back"),
    (Quick::Again, &["again", "do it again", "do that again", "once more", "one more time", "more", "a bit more"], Move::Repeat, "Again"),
];

/// The command a whole sentence asks for. `line` is lowercase without
/// punctuation; politeness around it is ignored.
pub(super) fn read(line: &str) -> Option<Quick> {
    let mut line = line.trim();
    for lead in ["please ", "can you ", "could you ", "please "] {
        line = line.strip_prefix(lead).unwrap_or(line);
    }
    for tail in [" please", " for me", " now"] {
        line = line.strip_suffix(tail).unwrap_or(line);
    }
    TABLE.iter().find(|(_, said, ..)| said.contains(&line)).map(|(quick, ..)| *quick)
}

/// A command that changes no window, so it can be done beside a running job
/// without steering it: the volume and the music.
pub(super) fn beside(line: &str) -> Option<Quick> {
    let line = line.strip_prefix("hey pilot ").or_else(|| line.strip_prefix("pilot ")).unwrap_or(line);
    read(line).filter(|quick| matches!(entry(*quick).0, Move::Sound(_) | Move::Music(_)))
}

/// Whether the app in front reads this key the way it was said. Elsewhere the
/// same keys do something else (Cmd+[ outdents a line in an editor), so the
/// sentence goes to the model instead.
fn fits(quick: Quick, front: &Win) -> bool {
    if front.app.contains("CircuitPaw") {
        return false;
    }
    match quick {
        Quick::Back | Quick::Forward => sys::is_browser(front) || ["Finder", "System Settings"].contains(&front.app.as_str()),
        Quick::NewTab | Quick::CloseTab | Quick::NextTab | Quick::PreviousTab => sys::is_browser(front) || front.app == "Finder",
        Quick::Reload => sys::is_browser(front),
        _ => true,
    }
}

fn last() -> Option<Quick> {
    LAST.lock().ok()?.filter(|(_, at)| at.elapsed() < AGAIN_FOR).map(|(quick, _)| quick)
}

fn moved() -> Option<(u32, Rect)> {
    *MOVED.lock().ok()?
}

/// Whether the command can be done here and now. Sound needs no window.
/// What cannot be done goes to the model, which can ask or find another way.
pub(super) fn ready(quick: Quick) -> bool {
    let front = |fit: &dyn Fn(&Win) -> bool| sys::focused_window_light().is_some_and(|window| fits(quick, &window) && fit(&window));
    match entry(quick).0 {
        Move::Sound(_) | Move::Music(_) => true,
        Move::Repeat => last().is_some_and(ready),
        Move::Restore => moved().is_some_and(|(id, _)| front(&|window| window.id == id)),
        Move::Place(Spot::OtherScreen) => sys::displays().len() > 1 && front(&|_| true),
        _ => front(&|_| true),
    }
}

/// Where a window goes: its new corner and size, on the screen that holds its
/// middle now, or on the next one along.
fn placed(spot: Spot, window: Rect, screens: &[Display]) -> Option<([i32; 2], [i32; 2])> {
    let middle = ((window.left + window.right) / 2, (window.top + window.bottom) / 2);
    let holds = |screen: &Display| {
        let r = screen.rect;
        middle.0 >= r.left && middle.0 < r.right && middle.1 >= r.top && middle.1 < r.bottom
    };
    let at = screens.iter().position(holds).unwrap_or(0);
    let here = screens.get(at)?.work;
    let (wide, tall) = (here.right - here.left, here.bottom - here.top);
    Some(match spot {
        Spot::LeftHalf => ([here.left, here.top], [wide / 2, tall]),
        Spot::RightHalf => ([here.left + wide / 2, here.top], [wide - wide / 2, tall]),
        Spot::Fill => ([here.left, here.top], [wide, tall]),
        Spot::OtherScreen => {
            if screens.len() < 2 {
                return None;
            }
            // The same place, in proportion, and no bigger than the new screen.
            let there = screens[(at + 1) % screens.len()].work;
            let (room_x, room_y) = (there.right - there.left, there.bottom - there.top);
            let size = [(window.right - window.left).min(room_x), (window.bottom - window.top).min(room_y)];
            let x = there.left + (window.left - here.left) * room_x / wide.max(1);
            let y = there.top + (window.top - here.top) * room_y / tall.max(1);
            ([x.clamp(there.left, there.right - size[0]), y.clamp(there.top, there.bottom - size[1])], size)
        }
    })
}

fn entry(quick: Quick) -> (&'static Move, &'static str) {
    let (_, _, step, done) = TABLE.iter().find(|(named, ..)| *named == quick).expect("every command is in the table");
    (step, done)
}

/// Do it to the window in front, and say what happened.
pub(super) async fn run(st: &Arc<AppState>, quick: Quick) -> (String, Value) {
    let quick = match quick {
        Quick::Again => match last() {
            Some(before) => before,
            None => return ("Nothing to repeat".into(), json!({"isError": true})),
        },
        other => other,
    };
    let (step, done) = entry(quick);
    let remember = || {
        if let Ok(mut last) = LAST.lock() {
            *last = Some((quick, Instant::now()));
        }
    };
    let failed = || (format!("{done}: that did not work"), json!({"isError": true}));
    if let Move::Sound(script) = step {
        let changed = tokio::process::Command::new("/usr/bin/osascript").args(["-e", script]).status().await;
        return match changed {
            Ok(status) if status.success() => {
                remember();
                (done.to_owned(), json!({"isError": false}))
            }
            _ => failed(),
        };
    }
    if let Move::Music(key) = *step {
        // The key is a toggle: with nothing playing, "pause" would start it.
        let pausing = quick == Quick::Pause;
        let pressed = tokio::task::spawn_blocking(move || {
            if pausing && media::sounding() == Some(false) {
                return Ok(false);
            }
            media::press(key).map(|()| true)
        })
        .await;
        return match pressed {
            Ok(Ok(true)) => {
                remember();
                (done.to_owned(), json!({"isError": false}))
            }
            Ok(Ok(false)) => ("Nothing is playing".into(), json!({"isError": false})),
            _ => failed(),
        };
    }
    // Aimed at the window the owner is looking at, not the last one Pilot used.
    let front = tokio::task::spawn_blocking(sys::focused_window_light).await.ok().flatten();
    let Some(window) = front.filter(|window| fits(quick, window)) else { return failed() };
    let reply = match step {
        Move::Keys(keys) => crate::tools::call(st, "Shortcut", json!({"shortcut": keys, "window_handle": window.id})).await,
        Move::Scroll(direction) => {
            let middle = [(window.rect.left + window.rect.right) / 2, (window.rect.top + window.rect.bottom) / 2];
            crate::tools::call(st, "Scroll", json!({"direction": direction, "wheel_times": 5, "loc": middle})).await
        }
        Move::Place(spot) => {
            let screens = tokio::task::spawn_blocking(sys::displays).await.unwrap_or_default();
            let Some((corner, size)) = placed(*spot, window.rect, &screens) else { return failed() };
            if let Ok(mut moved) = MOVED.lock() {
                *moved = Some((window.id, window.rect));
            }
            crate::tools::call(st, "App", json!({"mode": "resize", "window_handle": window.id, "window_loc": corner, "window_size": size})).await
        }
        Move::Restore => {
            let Some((_, was)) = moved().filter(|(id, _)| *id == window.id) else { return failed() };
            let restore = json!({"mode": "resize", "window_handle": window.id, "window_loc": [was.left, was.top], "window_size": [was.right - was.left, was.bottom - was.top]});
            crate::tools::call(st, "App", restore).await
        }
        Move::Sound(_) | Move::Music(_) | Move::Repeat => unreachable!("handled above"),
    };
    if reply["isError"] == true {
        return failed();
    }
    if !matches!(step, Move::Restore) {
        remember();
    }
    (done.to_owned(), reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_plain_sentence_is_a_command() {
        assert_eq!(read("scroll down"), Some(Quick::ScrollDown));
        assert_eq!(read("can you please close this tab please"), Some(Quick::CloseTab));
        assert_eq!(read("undo that now"), Some(Quick::Undo));
        for more in ["scroll down to the comments", "go back to the inbox", "copy that", "copy the address into notes",
            "close this", "mute", "send it", "delete that", "press enter", "zoom in", ""] {
            assert_eq!(read(more), None, "{more}");
        }
    }

    #[test]
    fn only_the_sound_is_changed_beside_a_running_job() {
        assert_eq!(beside("volume up"), Some(Quick::VolumeUp));
        assert_eq!(beside("skip this song"), Some(Quick::NextSong));
        assert_eq!(beside("hey pilot pause the music"), Some(Quick::Pause));
        // Bare "pause" still pauses the job, and longer asks go to the model.
        assert_eq!(beside("pause"), None);
        assert_eq!(beside("play the song from that playlist"), None);
        assert_eq!(beside("hey pilot mute the mac please"), Some(Quick::Mute));
        for other in ["scroll down", "close this tab", "maximize", "again", "turn the volume up on the second track"] {
            assert_eq!(beside(other), None, "{other}");
        }
    }

    #[test]
    fn page_commands_stay_out_of_apps_that_read_the_keys_differently() {
        let front = |app: &str| Win {
            id: 1, pid: 1, app: app.into(), title: String::new(), rect: Default::default(),
            depth: 0, status: "Normal", el: None,
        };
        assert!(fits(Quick::Back, &front("Google Chrome")));
        assert!(fits(Quick::Back, &front("Finder")));
        assert!(!fits(Quick::Back, &front("Code")));
        assert!(!fits(Quick::CloseTab, &front("Notes")));
        assert!(!fits(Quick::Reload, &front("Finder")));
        assert!(fits(Quick::Undo, &front("Code")));
        assert!(!fits(Quick::Paste, &front("CircuitPaw Pilot")));
    }

    #[test]
    fn a_window_goes_where_it_was_asked() {
        let rect = |left, top, right, bottom| Rect { left, top, right, bottom };
        let screen = |rect: Rect, work: Rect| Display {
            index: 0, id: 0, device: String::new(), primary: true, rect, work, scale: 2.0,
            pixels: (0, 0), refresh: 60.0, rotation: 0.0, builtin: false,
        };
        let main = screen(rect(0, 0, 1000, 800), rect(0, 25, 1000, 800));
        let side = screen(rect(1000, 0, 3000, 1200), rect(1000, 0, 3000, 1200));
        let window = rect(100, 125, 600, 525);
        let one = std::slice::from_ref(&main);
        assert_eq!(placed(Spot::LeftHalf, window, one), Some(([0, 25], [500, 775])));
        assert_eq!(placed(Spot::RightHalf, window, one), Some(([500, 25], [500, 775])));
        assert_eq!(placed(Spot::Fill, window, one), Some(([0, 25], [1000, 775])));
        assert_eq!(placed(Spot::OtherScreen, window, one), None);
        let both = [main, side];
        assert_eq!(placed(Spot::OtherScreen, window, &both), Some(([1200, 154], [500, 400])));
        // From the wide screen back to the narrow one it stays on screen.
        let far = rect(2600, 900, 3000, 1200);
        let (corner, size) = placed(Spot::OtherScreen, far, &both).unwrap();
        assert!(corner[0] + size[0] <= 1000 && corner[1] + size[1] <= 800, "{corner:?} {size:?}");
    }

    #[test]
    fn every_command_has_words_and_an_entry_and_nothing_sends_or_deletes() {
        let mut heard = std::collections::HashSet::new();
        for (quick, said, step, done) in TABLE {
            assert_eq!(entry(*quick), (step, *done));
            assert!(!said.is_empty() && !done.is_empty());
            for line in *said {
                assert!(heard.insert(*line), "said twice: {line}");
                assert_eq!(read(line), Some(*quick), "{line}");
            }
            if let Move::Keys(keys) = step {
                assert!(!["return", "enter", "delete", "backspace"].iter().any(|k| keys.contains(k)), "{keys}");
            }
        }
    }
}
