//! Linux overlay handle scaffold (Wayland layer-shell / X11 ARGB foundation).

use std::sync::Arc;

use crate::control::AgentControl;

#[derive(Clone, Copy, Debug)]
pub enum ActionKind {
    Scan,
    Click,
    Type,
    Scroll,
    Window,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct OverlayEvent {
    pub kind: ActionKind,
    pub target_hwnd: Option<isize>,
    pub point: Option<(i32, i32)>,
    pub caption: String,
    pub step: String,
    pub next_step: Option<String>,
    pub highlight_rect: Option<(i32,i32,i32,i32)>,
    pub theme_override: Option<String>,
}

impl OverlayEvent {
    pub fn simple(
        kind: ActionKind,
        target_hwnd: Option<isize>,
        point: Option<(i32, i32)>,
        caption: String,
        step: String,
    ) -> Self {
        Self {
            kind,
            target_hwnd,
            point,
            caption,
            step,
            next_step: None,
            highlight_rect: None,
            theme_override: None,
        }
    }
}

#[derive(Clone)]
pub struct OverlayHandle {
    _enabled: bool,
    _control: Option<Arc<AgentControl>>,
}

impl OverlayHandle {
    pub fn disabled() -> OverlayHandle {
        OverlayHandle {
            _enabled: false,
            _control: None,
        }
    }

    pub fn start(enabled: bool, _ui_scale: f32, control: Arc<AgentControl>) -> OverlayHandle {
        OverlayHandle {
            _enabled: enabled,
            _control: Some(control),
        }
    }

    pub fn notify_move_pill(&self, spec: PillPositionSpec) {
        crate::pilot::emit(serde_json::json!({"phase":"move_pill","position":spec}));
    }
    pub fn notify(&self, ev: OverlayEvent) {
        if self._enabled {
            crate::pilot::emit(serde_json::json!({"phase":"caption","detail":ev.caption,"point":ev.point,"rect":ev.highlight_rect}));
        }
    }

    pub fn notify_status_badge(
        &self,
        _kind: ActionKind,
        _caption: String,
        _step: String,
        _badge: String,
    ) {
    }

    pub fn notify_teach(&self, _step: Option<crate::overlay_draw::TeachStep>) {}
    pub fn notify_safety_gate(&self, _info: Option<crate::safety_gate::SafetyGateOverlayInfo>) {}
    pub fn notify_hud_card(&self, _card: Option<crate::overlay_draw::HudCardSpec>) {}
    pub fn notify_speed_sync(&self, _mode: &str) {}

    /// `[W35-02]` / `[W38-01]` Clears the active status badge / flight-plan banner on Linux overlay
    /// while respecting `LINUX_PILL_STICKY`.
    pub fn clear_status_badge(&self) {
        if is_linux_pill_sticky() {
            return;
        }
        self.notify(OverlayEvent::simple(
            ActionKind::Scan,
            None,
            None,
            String::new(),
            String::new(),
        ));
    }
}

/// `[W36-UX]` Persistent sticky pill flag on Linux (`true` keeps overlay pill active until dismissed).
static LINUX_PILL_STICKY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_linux_pill_sticky(sticky: bool) {
    LINUX_PILL_STICKY.store(sticky, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_linux_pill_sticky() -> bool {
    LINUX_PILL_STICKY.load(std::sync::atomic::Ordering::Relaxed)
}

/// `[W39-02]` Specification for agent/context-aware floating pill repositioning.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PillPositionSpec {
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub avoid_rect: Option<[f64; 4]>,
    #[serde(default)]
    pub force: bool,
}
