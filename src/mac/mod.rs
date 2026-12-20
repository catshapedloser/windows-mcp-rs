//! macOS backend: Accessibility (AX) tree + actions, CGEvent input, shell tools.

pub mod ax;
pub(crate) mod document;
pub(crate) mod text;
pub mod excel;
pub mod ffi;
pub mod input;
pub mod media;
pub mod look;
pub mod overlay;
pub mod sys;
pub mod tools;
pub mod worker;

use serde_json::Value;

/// Non-prompting macOS Screen Recording TCC readiness check (`UF-04`).
pub fn screen_recording_granted() -> bool {
    unsafe { ffi::CGPreflightScreenCaptureAccess() }
}

/// Called once before serving: pre-warms Metal compute pipeline & continuous SCStream in the
/// background, logs permission state, and prompts for Accessibility access once if missing.
pub fn startup() {
    ax::set_global_timeout();
    std::thread::spawn(|| {
        if crate::vision_ring::prewarm_metal() {
            eprintln!("vision: Metal compute diff pipeline pre-warmed (0ms Call 1 overhead)");
        }
    });
    let desktop=std::env::var_os("PILOT_DESKTOP").is_some();
    if !desktop || unsafe { ffi::CGPreflightScreenCaptureAccess() } {
        ffi::start_sck_background_stream();
    }
    let exe = ax::exe_path();
    if ax::trusted() {
        eprintln!("accessibility: granted ({exe})");
        return;
    }
    eprintln!("accessibility: NOT granted. {}", ax::permission_hint());
    if desktop {return;}
    let marker = crate::config::config_dir().join(".ax-prompted");
    let stamp = std::fs::metadata(&exe)
        .and_then(|m| m.modified())
        .map(|t| format!("{exe} {:?}", t))
        .unwrap_or_else(|_| exe.clone());
    if std::fs::read_to_string(&marker).ok().as_deref() != Some(stamp.as_str()) {
        let _ = std::fs::write(&marker, &stamp);
        ax::request_trust();
    }
}

/// Same tool names and input schemas as on Windows; only some descriptions get a macOS note.
pub fn patch_tool_descriptions(v: &mut Value) {
    let Some(tools) = v.get_mut("tools").and_then(|t| t.as_array_mut()) else { return };
    for t in tools {
        let name = t["name"].as_str().unwrap_or("").to_string();
        let Some(d) = t.get_mut("description") else { continue };
        let Some(s) = d.as_str() else { continue };
        let note = match name.as_str() {
            "PowerShell" => " On this Mac: runs the command with pwsh if PowerShell is installed, otherwise with /bin/zsh -lc (macOS shell commands such as ls, open, osascript, defaults).",
            "Registry" => " On this Mac there is no registry: path is a `defaults` domain (e.g. com.apple.dock) and name a key; get/set/delete/list map to `defaults read/write/delete`.",
            "App" => " On this Mac: 'launch' opens an app from /Applications by name, 'switch' brings its window to the front, 'resize' moves/resizes it through Accessibility.",
            "Shortcut" => " On this Mac use cmd for the Command key (e.g. cmd+c, cmd+tab, cmd+space); 'win' also means Command, ctrl is Control, alt is Option.",
            "Notification" => " On this Mac app_id is ignored (shown via Notification Center).",
            "Look" => " record_seconds=N watches the window live and reports only what appeared, went or flashed by, with frames of the changed part. engine='full' adds a color map and layout sketch. engine='native' with file= hands a sound, picture, video or PDF file to a model that takes it.",
            "Snapshot" => " On this Mac the element list comes from the macOS Accessibility tree; coordinates are screen points.",
            _ => "",
        };
        if !note.is_empty() {
            let s = s.replace("Windows.Media.Ocr + color/layout/luminance analysis", "Apple Vision text reading");
            *d = Value::String(format!("{s}{note}"));
        }
    }
}
