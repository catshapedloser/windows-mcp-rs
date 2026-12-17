//! The Mac's media keys, and whether anything is making sound. A media key goes
//! to whichever app is playing, so it needs no window and takes no focus.

use std::ffi::c_void;

use super::ffi::{self, CGPoint, Id};

/// The key codes of the top row of the keyboard (`NX_KEYTYPE_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    VolumeUp = 0,
    VolumeDown = 1,
    Mute = 7,
    PlayPause = 16,
    Next = 17,
    Previous = 18,
}

/// The media key a shortcut names, if it names one. The names match the ones
/// the Windows side takes.
pub fn key(spec: &str) -> Option<Key> {
    Some(match spec.trim().to_ascii_lowercase().as_str() {
        "playpause" => Key::PlayPause,
        "nexttrack" => Key::Next,
        "prevtrack" | "previoustrack" => Key::Previous,
        "volumeup" => Key::VolumeUp,
        "volumedown" => Key::VolumeDown,
        "volumemute" | "mute" => Key::Mute,
        _ => return None,
    })
}

/// What the event carries: the key, and whether it went down or came up.
fn data(key: Key, down: bool) -> isize {
    ((key as isize) << 16) | (if down { 0xa } else { 0xb } << 8)
}

pub fn press(key: Key) -> Result<(), String> {
    super::input::check_input()?;
    crate::interrupt::global().mark_synthetic_input();
    for down in [true, false] {
        unsafe {
            let pool = ffi::objc_autoreleasePoolPush();
            let posted = post(key, down);
            ffi::objc_autoreleasePoolPop(pool);
            posted?;
        }
    }
    Ok(())
}

/// A media key is not a keyboard event: it is a "system defined" NSEvent.
unsafe fn post(key: Key, down: bool) -> Result<(), String> {
    type Make = unsafe extern "C" fn(Id, Id, usize, CGPoint, usize, f64, isize, Id, i16, isize, isize) -> Id;
    let make: Make = std::mem::transmute(ffi::objc_msgSend as unsafe extern "C" fn());
    const SYSTEM_DEFINED: usize = 14;
    const AUX_BUTTONS: i16 = 8;
    let event = make(
        ffi::objc_getClass(c"NSEvent".as_ptr()),
        ffi::sel(c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:"),
        SYSTEM_DEFINED,
        CGPoint::default(),
        if down { 0xa00 } else { 0xb00 },
        0.0,
        0,
        std::ptr::null_mut(),
        AUX_BUTTONS,
        data(key, down),
        -1,
    );
    if event.is_null() {
        return Err("the media key could not be made".into());
    }
    let native = ffi::msg_id(event, c"CGEvent") as ffi::CGEventRef;
    if native.is_null() {
        return Err("the media key could not be made".into());
    }
    ffi::CGEventSetIntegerValueField(native, ffi::kCGEventSourceUserData, super::input::SYNTHETIC_EVENT_TAG);
    ffi::CGEventPost(0, native);
    Ok(())
}

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(object: u32, address: *const Address, extra: u32, data: *const c_void, size: *mut u32) -> i32;
    fn AudioObjectGetPropertyData(object: u32, address: *const Address, extra: u32, data: *const c_void, size: *mut u32, out: *mut c_void) -> i32;
}

/// The 32 bit numbers one audio property holds.
fn numbers(object: u32, name: &[u8; 4]) -> Option<Vec<u32>> {
    let address = Address { selector: u32::from_be_bytes(*name), scope: u32::from_be_bytes(*b"glob"), element: 0 };
    let mut size = 0u32;
    unsafe {
        if AudioObjectGetPropertyDataSize(object, &address, 0, std::ptr::null(), &mut size) != 0 {
            return None;
        }
        let mut out = vec![0u32; size as usize / 4];
        if AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, out.as_mut_ptr().cast()) != 0 {
            return None;
        }
        out.truncate(size as usize / 4);
        Some(out)
    }
}

/// Whether any app other than Pilot is playing sound right now. `None` when
/// this macOS cannot say.
pub fn sounding() -> Option<bool> {
    const SYSTEM: u32 = 1;
    let ours = [std::process::id(), std::os::unix::process::parent_id()];
    let players = numbers(SYSTEM, b"prs#")?;
    Some(players.into_iter().any(|player| {
        numbers(player, b"piro").is_some_and(|on| on.first() == Some(&1))
            && !numbers(player, b"ppid").and_then(|pid| pid.first().copied()).is_some_and(|pid| ours.contains(&pid))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_media_names_are_media_keys() {
        assert_eq!(key("PlayPause"), Some(Key::PlayPause));
        assert_eq!(key(" nexttrack "), Some(Key::Next));
        assert_eq!(key("volumeup"), Some(Key::VolumeUp));
        for other in ["p", "cmd+p", "cmd+mute", "play", "next", "pause"] {
            assert_eq!(key(other), None, "{other}");
        }
    }

    #[test]
    fn the_event_data_names_the_key_and_the_direction() {
        assert_eq!(data(Key::PlayPause, true), 0x10_0a00);
        assert_eq!(data(Key::Next, false), 0x11_0b00);
    }

    /// Asks the real audio system. It only checks that this Mac can answer.
    #[test]
    fn this_mac_can_say_whether_something_is_playing() {
        assert!(sounding().is_some());
    }
}
