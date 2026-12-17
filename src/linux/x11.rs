//! Native X11 path. Connections, shape and keyboard map live on the owning
//! worker thread. The damage stream is an explicit, in-memory subscription.
use std::{
    cell::RefCell,
    sync::Arc,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        damage::{self, ConnectionExt as _},
        xproto::*,
        Event,
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

type R<T> = Result<T, Box<dyn std::error::Error>>;
pub struct Screen {
    conn: RustConnection,
    root: u32,
    names: [u32; 3],
    damage: Option<u32>,
    last: Option<Instant>,
    keyboard: Vec<(u8, u32, bool)>,
}
thread_local! {
    static LOCAL:RefCell<Option<Screen>>=const{RefCell::new(None)};
}

fn use_screen<T>(f: impl FnOnce(&mut Screen) -> R<T>) -> Option<T> {
    if super::display_server() != "x11" {
        return None;
    }
    LOCAL.with(|cell| {
        let mut local = cell.try_borrow_mut().ok()?;
        if local.is_none() {
            *local = Screen::open().ok();
        }
        let result = f(local.as_mut()?);
        if result.is_err() {
            *local = None;
        }
        result.ok()
    })
}
impl Screen {
    fn open() -> R<Self> {
        let (conn, n) = x11rb::connect(None)?;
        let setup = conn.setup();
        let root = &setup.roots[n];
        let visual = root
            .allowed_depths
            .iter()
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.visual_id == root.root_visual)
            .ok_or("No X11 visual")?;
        let layout = setup
            .pixmap_formats
            .iter()
            .find(|p| p.depth == root.root_depth)
            .ok_or("No X11 format")?;
        if layout.bits_per_pixel != 32
            || setup.image_byte_order != ImageOrder::LSB_FIRST
            || (visual.red_mask, visual.green_mask, visual.blue_mask) != (0xff0000, 0xff00, 0xff)
        {
            return Err("Unsupported X11 pixel layout".into());
        }
        let root = root.root;
        let atom = |name: &[u8]| -> R<u32> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let names = [
            atom(b"_NET_WM_NAME")?,
            atom(b"_NET_CLIENT_LIST_STACKING")?,
            atom(b"_NET_ACTIVE_WINDOW")?,
        ];
        let first = setup.min_keycode;
        let map = conn
            .get_keyboard_mapping(first, setup.max_keycode - first + 1)?
            .reply()?;
        let mut keyboard = vec![];
        for (index, symbols) in map
            .keysyms
            .chunks(usize::from(map.keysyms_per_keycode).max(1))
            .enumerate()
        {
            for (n, &sym) in symbols.iter().take(2).enumerate() {
                if sym != 0 {
                    keyboard.push((first + index as u8, sym, n != 0));
                }
            }
        }
        Ok(Self {
            conn,
            root,
            names,
            damage: None,
            last: None,
            keyboard,
        })
    }
    fn key(&self, sym: u32) -> Option<(u8, bool)> {
        self.keyboard
            .iter()
            .find(|v| v.1 == sym)
            .map(|v| (v.0, v.2))
    }
    fn track(&mut self) -> R<()> {
        self.conn.damage_query_version(1, 1)?.reply()?;
        let id = self.conn.generate_id()?;
        self.conn
            .damage_create(id, self.root, damage::ReportLevel::NON_EMPTY)?
            .check()?;
        self.damage = Some(id);
        Ok(())
    }
    fn pixels(&self, region: Option<[i32; 4]>) -> R<(u32, u32, Vec<u8>)> {
        let root = self.conn.get_geometry(self.root)?.reply()?;
        let w = i32::from(root.width);
        let h = i32::from(root.height);
        let [x, y, rw, rh] = region.unwrap_or([0, 0, w, h]);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let width = x.saturating_add(rw).min(w) - x0;
        let height = y.saturating_add(rh).min(h) - y0;
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 65_000_000 {
            return Err("Invalid X11 crop".into());
        }
        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x0.try_into()?,
                y0.try_into()?,
                width.try_into()?,
                height.try_into()?,
                u32::MAX,
            )?
            .reply()?;
        if reply.data.len() != width as usize * height as usize * 4 {
            return Err("Invalid X11 stride".into());
        }
        Ok((width as u32, height as u32, reply.data))
    }
    fn text(&self, win: u32, property: u32) -> String {
        let Ok(cookie) = self
            .conn
            .get_property(false, win, property, AtomEnum::ANY, 0, 512)
        else {
            return String::new();
        };
        let Ok(reply) = cookie.reply() else {
            return String::new();
        };
        String::from_utf8_lossy(&reply.value)
            .replace(['\0', '\n', '\r'], " ")
            .trim()
            .to_owned()
    }
    fn title(&self, win: u32) -> String {
        let name = self.text(win, self.names[0]);
        if name.is_empty() {
            self.text(win, AtomEnum::WM_NAME.into())
        } else {
            name
        }
    }
    fn active(&self) -> R<u32> {
        let reply = self
            .conn
            .get_property(false, self.root, self.names[2], AtomEnum::WINDOW, 0, 1)?
            .reply()?;
        if let Some(w) = reply
            .value32()
            .and_then(|mut v| v.next())
            .filter(|w| *w != NONE)
        {
            return Ok(w);
        }
        Ok(self.conn.get_input_focus()?.reply()?.focus)
    }
    fn rect(&self, id: u32) -> R<[i32; 4]> {
        let g = self.conn.get_geometry(id)?.reply()?;
        let p = self
            .conn
            .translate_coordinates(id, self.root, 0, 0)?
            .reply()?;
        Ok([
            p.dst_x.into(),
            p.dst_y.into(),
            g.width.into(),
            g.height.into(),
        ])
    }
    /// The application's own window under a manager's frame: the first, at most
    /// two levels down, that says which application it is.
    fn client(&self, id: u32, depth: u8) -> Option<u32> {
        if !self.text(id, AtomEnum::WM_CLASS.into()).is_empty() {
            return Some(id);
        }
        if depth == 0 {
            return None;
        }
        let tree = self.conn.query_tree(id).ok()?.reply().ok()?;
        tree.children.iter().rev().find_map(|&child| self.client(child, depth - 1))
    }
    /// Any one window, listed or not. A dialog, or a toolkit's inner focus
    /// window, takes its name from the nearest parent that has one.
    fn named(&self, id: u32) -> R<Option<App>> {
        let mut at = id;
        for _ in 0..8 {
            if at == NONE || at == self.root {
                break;
            }
            let class = self.text(at, AtomEnum::WM_CLASS.into());
            if !class.is_empty() {
                let shown = self.conn.get_window_attributes(at)?.reply()?.map_state == MapState::VIEWABLE;
                return Ok(if shown {
                    Some(App { id, rect: self.rect(at)?, title: self.title(at), class })
                } else {
                    None
                });
            }
            at = self.conn.query_tree(at)?.reply()?.parent;
        }
        Ok(None)
    }
    fn apps(&self) -> R<Vec<App>> {
        let root = self
            .conn
            .get_property(false, self.root, self.names[1], AtomEnum::WINDOW, 0, 4096)?
            .reply()?;
        let mut ids: Vec<u32> = root.value32().into_iter().flatten().collect();
        if ids.is_empty() {
            let older = self.conn.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
            let list = self.conn.get_property(false, self.root, older, AtomEnum::WINDOW, 0, 4096)?.reply()?;
            ids = list.value32().into_iter().flatten().collect();
        }
        if ids.is_empty() {
            // No list at all: a frame stands for the application window in it.
            let frames = self.conn.query_tree(self.root)?.reply()?.children;
            ids = frames.into_iter().map(|frame| self.client(frame, 2).unwrap_or(frame)).collect();
        }
        let mut out = vec![];
        for id in ids.into_iter().rev().take(512) {
            let Ok(state) = self.conn.get_window_attributes(id)?.reply() else {
                continue;
            };
            if state.map_state != MapState::VIEWABLE {
                continue;
            }
            if let Ok(rect) = self.rect(id) {
                out.push(App {
                    id,
                    rect,
                    title: self.title(id),
                    class: self.text(id, AtomEnum::WM_CLASS.into()),
                });
            }
        }
        Ok(out)
    }
    fn next(&mut self, force: bool) -> R<Option<(u32, u32, Vec<u8>)>> {
        if self.last.is_none() {
            let _ = self.track();
        }
        if let Some(id) = self.damage {
            let mut changed = force || self.last.is_none();
            while let Some(ev) = self.conn.poll_for_event()? {
                if matches!(ev, Event::DamageNotify(_)) {
                    changed = true;
                }
            }
            if !changed
                && self
                    .last
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(750))
            {
                return Ok(None);
            }
            self.conn.damage_subtract(id, NONE, NONE)?.check()?;
        }
        self.last = Some(Instant::now());
        self.pixels(None).map(Some)
    }
}

pub struct App {
    pub id: u32,
    pub title: String,
    pub class: String,
    pub rect: [i32; 4],
}
pub fn applications() -> Option<Vec<App>> {
    use_screen(|s| s.apps())
}
pub fn window(id: u32) -> Option<App> {
    use_screen(|s| s.named(id)).flatten()
}
pub fn active() -> Option<(u32, String)> {
    use_screen(|s| {
        let w = s.active()?;
        Ok((w, s.title(w)))
    })
}
pub fn pointer() -> Option<(i32, i32)> {
    use_screen(|s| {
        let p = s.conn.query_pointer(s.root)?.reply()?;
        Ok((p.root_x.into(), p.root_y.into()))
    })
}
pub fn dimensions() -> Option<[u32; 2]> {
    use_screen(|s| {
        let g = s.conn.get_geometry(s.root)?.reply()?;
        Ok([g.width.into(), g.height.into()])
    })
}
pub fn capture(region: Option<[i32; 4]>) -> Option<(u32, u32, Vec<u8>)> {
    use_screen(|s| s.pixels(region))
}
pub fn next_frame(force: bool) -> Option<(u32, u32, Vec<u8>)> {
    use_screen(|s| s.next(force)).flatten()
}

/// Deliver key events only to the requested view. An application may reject
/// SendEvent. Its rejection must never trigger a system-wide key fallback.
pub fn type_to(id: u32, text: &str) -> Result<(), String> {
    if id == 0 || text.is_empty() {
        return Err("Select a window and text".into());
    }
    let s = Screen::open().map_err(|_| "X11 connection failed")?;
    let window = s
        .apps()
        .map_err(|_| "X11 window list unavailable")?
        .into_iter()
        .find(|w| w.id == id)
        .ok_or("Target window is unavailable")?;
    if crate::privacy::global()
        .match_sensitive_name(&window.title)
        .is_some()
        || crate::privacy::global()
            .match_sensitive_name(&window.class)
            .is_some()
    {
        return Err("Private window".into());
    }
    let keys: Vec<_> = text
        .chars()
        .map(|c| {
            if c.is_ascii_control() {
                return Err("Use a separate shortcut for control keys");
            }
            s.key(c as u32).ok_or("No physical key for text")
        })
        .collect::<Result<_, _>>()?;
    for (code, shift) in keys {
        crate::interrupt::check_interrupt()?;
        for press in [true, false] {
            let ev = KeyPressEvent {
                response_type: if press {
                    KEY_PRESS_EVENT
                } else {
                    KEY_RELEASE_EVENT
                },
                detail: code,
                sequence: 0,
                time: CURRENT_TIME,
                root: s.root,
                event: id,
                child: NONE,
                root_x: 0,
                root_y: 0,
                event_x: 1,
                event_y: 1,
                state: if shift {
                    KeyButMask::SHIFT
                } else {
                    KeyButMask::default()
                },
                same_screen: true,
            };
            let mask = if press {
                EventMask::KEY_PRESS
            } else {
                EventMask::KEY_RELEASE
            };
            s.conn
                .send_event(false, id, mask, ev)
                .map_err(|_| "X11 event unavailable")?
                .check()
                .map_err(|_| "Window closed during typing")?;
        }
    }
    s.conn.flush().map_err(|_| "X11 write failed".into())
}

pub fn start_hotkeys(control: Arc<crate::control::AgentControl>) {
    if super::display_server() != "x11" {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("pilot-hotkeys".into())
        .spawn(move || {
            let Ok(s) = Screen::open() else {
                return;
            };
            let codes = [0xff1b, 0xffe3, 0xffe4, 0x20].map(|sym| s.key(sym).map(|v| v.0));
            let mut detector = crate::interrupt::HotkeyDetector::new();
            let flag = crate::interrupt::global();
            flag.set_event_tap_active(true);
            loop {
                let Ok(cookie) = s.conn.query_keymap() else {
                    break;
                };
                let Ok(state) = cookie.reply() else {
                    break;
                };
                let pressed = |slot: usize| {
                    codes[slot]
                        .is_some_and(|key| state.keys[key as usize / 8] & (1 << (key % 8)) != 0)
                };
                if let Some(reason) = detector.poll_keys(
                    pressed(0),
                    pressed(1) || pressed(2),
                    pressed(3),
                    Instant::now(),
                ) {
                    flag.trigger_abort(reason);
                    control.set_state(crate::control::RunState::Stopped);
                    crate::safety_gate::global_gate().cancel(None);
                    crate::pilot::emit(
                        serde_json::json!({"phase":"interrupted","detail":"Stopped"}),
                    );
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            flag.set_event_tap_active(false);
        });
}
