//! Controlling side of input: grabs the local keyboard and mouse while a
//! viewer has focus and forwards them to the remote machine.
//!
//! Keys are swallowed locally only while the viewer window has focus. The
//! mouse is normally not swallowed: the local cursor over the video *is* the
//! remote cursor (zero latency); its position is mapped into the remote
//! display. Exception: with extra screens, the remote has a screen that is
//! not shown here (the Mac's own). Pushing the cursor off the edge of this
//! desktop toward it captures the mouse and drives the remote cursor there
//! with relative motion, until it comes back onto a shown screen.
//!
//! Game mode also captures the mouse, sending only its motion: games turn the
//! camera by it, and a position would stop at the edge of the screen.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tablex_input::{GrabSwitch, Hid, InputGrabber, LocalInput};
use tablex_proto::{Control, InputEvent, MouseButton};

/// Where one remote display is shown on the local desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewArea {
    pub display_id: u32,
    /// Viewer window content (logical points, global coordinates).
    pub window: tablex_render::Rect,
    /// Remote frame size (for letterbox/zoom mapping).
    pub frame: (u32, u32),
    pub zoom: f32,
    /// Floating toolbars over the video: clicks there stay local.
    pub blocked: Vec<tablex_render::Rect>,
    /// Where this display sits on the remote desktop (remote points).
    pub remote: Option<tablex_render::Rect>,
}

/// Remote screens that are not shown here, and this desktop's monitors:
/// what the mouse can cross to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Surroundings {
    /// (display id, area on the remote desktop in remote points).
    pub remote_screens: Vec<(u32, tablex_render::Rect)>,
    /// Local monitors (logical points).
    pub local_monitors: Vec<tablex_render::Rect>,
}

/// The remote cursor is on a remote screen that is not shown here.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Away {
    display_id: u32,
    /// Remote desktop coordinates (points).
    x: f32,
    y: f32,
}

/// Result of moving the remote cursor while it is away.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// Still on a hidden screen: send this position.
    Remote { display_id: u32, nx: f32, ny: f32 },
    /// Back on shown screen `view`: put the local cursor at `local`.
    Back {
        view: usize,
        local: (f32, f32),
        nx: f32,
        ny: f32,
    },
}

/// Distance (points) used to probe "just past the edge".
const PROBE: f32 = 2.0;
const DIRECTIONS: [(f32, f32); 4] = [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)];

#[derive(Default)]
struct Shared {
    views: Vec<ViewArea>,
    /// Translate Ctrl ⇄ Cmd (Win ⇄ Mac shortcuts).
    swap_ctrl_cmd: bool,
    /// View under the pointer, and the last position sent there.
    inside: Option<(usize, f32, f32)>,
    /// Buttons pressed inside the video (their release always goes remote,
    /// even if the pointer left the video while dragging).
    pressed: Vec<MouseButton>,
    around: Surroundings,
    away: Option<Away>,
    /// Crossing re-arms once the cursor leaves the desktop edge (no
    /// ping-pong right after coming back).
    disarmed: bool,
    /// Game mode, and the fraction of a point not sent yet.
    game: bool,
    game_rest: (f32, f32),
}

fn contains(r: &tablex_render::Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

impl Shared {
    /// Motion in game mode → whole points to send now, if any.
    fn game_motion(&mut self, dx: f32, dy: f32) -> Option<(i32, i32)> {
        let (x, y) = (self.game_rest.0 + dx, self.game_rest.1 + dy);
        self.game_rest = (x.fract(), y.fract());
        let whole = (x.trunc() as i32, y.trunc() as i32);
        (whole != (0, 0)).then_some(whole)
    }

    /// Pointer → (view index, normalised remote position).
    fn locate(&self, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        self.views.iter().enumerate().find_map(|(i, v)| {
            if !contains(&v.window, x, y) || v.blocked.iter().any(|b| contains(b, x, y)) {
                return None;
            }
            let (nx, ny) = tablex_render::to_frame(
                (v.frame.0 as f64, v.frame.1 as f64),
                (v.window.w as f64, v.window.h as f64),
                v.zoom as f64,
                ((x - v.window.x) as f64, (y - v.window.y) as f64),
            )?;
            Some((i, nx, ny))
        })
    }

    /// Normalised position in view `i` → remote desktop point.
    fn remote_point(&self, i: usize, nx: f32, ny: f32) -> Option<(f32, f32)> {
        let r = self.views.get(i)?.remote?;
        Some((r.x + nx * r.w, r.y + ny * r.h))
    }

    /// Is the local point at the outer edge of this desktop, in `dir`?
    fn at_desktop_edge(&self, x: f32, y: f32, (dx, dy): (f32, f32)) -> bool {
        let m = &self.around.local_monitors;
        !m.is_empty()
            && m.iter().any(|r| contains(r, x, y))
            && !m
                .iter()
                .any(|r| contains(r, x + dx * PROBE, y + dy * PROBE))
    }

    /// The cursor at (x, y) maps to view `i` at (nx, ny): does pushing it
    /// off this desktop's edge land on a hidden remote screen?
    fn cross_out(&self, x: f32, y: f32, i: usize, nx: f32, ny: f32) -> Option<Away> {
        let (rx, ry) = self.remote_point(i, nx, ny)?;
        DIRECTIONS.iter().find_map(|&dir| {
            if !self.at_desktop_edge(x, y, dir) {
                return None;
            }
            let (px, py) = (rx + dir.0 * PROBE, ry + dir.1 * PROBE);
            let (id, r) = self
                .around
                .remote_screens
                .iter()
                .find(|(_, r)| contains(r, px, py))?;
            Some(Away {
                display_id: *id,
                x: inside(px, r.x, r.w),
                y: inside(py, r.y, r.h),
            })
        })
    }

    /// Not touching any edge of this desktop (crossing may re-arm).
    fn off_edges(&self, x: f32, y: f32) -> bool {
        !DIRECTIONS.iter().any(|&d| {
            let m = &self.around.local_monitors;
            !m.iter()
                .any(|r| contains(r, x + d.0 * PROBE * 2.0, y + d.1 * PROBE * 2.0))
        })
    }

    /// Moves the away cursor by (dx, dy).
    fn move_away(&mut self, dx: f32, dy: f32) -> Option<Step> {
        let a = self.away?;
        let (x, y) = (a.x + dx, a.y + dy);
        // Back onto a screen shown here?
        for (i, v) in self.views.iter().enumerate() {
            let Some(r) = v.remote else { continue };
            if contains(&r, x, y) {
                let (nx, ny) = ((x - r.x) / r.w, (y - r.y) / r.h);
                let (lx, ly) = tablex_render::from_frame(
                    (v.frame.0 as f64, v.frame.1 as f64),
                    (v.window.w as f64, v.window.h as f64),
                    v.zoom as f64,
                    (nx, ny),
                )?;
                self.away = None;
                return Some(Step::Back {
                    view: i,
                    local: (v.window.x + lx as f32, v.window.y + ly as f32),
                    nx,
                    ny,
                });
            }
        }
        // Another hidden screen, or stay inside the current one.
        let (id, r) = self
            .around
            .remote_screens
            .iter()
            .find(|(_, r)| contains(r, x, y))
            .or_else(|| {
                self.around
                    .remote_screens
                    .iter()
                    .find(|(id, _)| *id == a.display_id)
            })?;
        let (x, y) = (inside(x, r.x, r.w), inside(y, r.y, r.h));
        self.away = Some(Away {
            display_id: *id,
            x,
            y,
        });
        Some(Step::Remote {
            display_id: *id,
            nx: (x - r.x) / r.w.max(1.0),
            ny: (y - r.y) / r.h.max(1.0),
        })
    }

    /// While dragging out of the video, keep sending the clamped edge.
    fn clamp_to(&self, i: usize, x: f32, y: f32) -> Option<(f32, f32)> {
        let v = self.views.get(i)?;
        let cx = inside(x, v.window.x, v.window.w);
        let cy = inside(y, v.window.y, v.window.h);
        let p = tablex_render::to_frame(
            (v.frame.0 as f64, v.frame.1 as f64),
            (v.window.w as f64, v.window.h as f64),
            v.zoom as f64,
            ((cx - v.window.x) as f64, (cy - v.window.y) as f64),
        )?;
        Some(p)
    }
}

/// What was sent to the remote, for the periodic log.
#[derive(Default)]
struct SentCounts {
    keys: u64,
    mouse: u64,
    buttons: u64,
    scroll: u64,
}

pub struct RemoteControl {
    grabber: Box<dyn InputGrabber>,
    grab: GrabSwitch,
    shared: Arc<Mutex<Shared>>,
    hotkey: Arc<AtomicBool>,
    game_hotkey: Arc<AtomicBool>,
    was_grabbing: bool,
    send: Arc<dyn Fn(Control) + Send + Sync>,
    sent: Arc<Mutex<SentCounts>>,
    last_log: std::time::Instant,
    last_keys: (u64, u64, u64, u64),
}

impl RemoteControl {
    /// `send` delivers a control message to the remote; `wake` repaints the UI.
    pub fn start(
        send: impl Fn(Control) + Send + Sync + 'static,
        wake: impl Fn() + Send + 'static,
        swap_ctrl_cmd: bool,
    ) -> Result<Self, tablex_input::InputError> {
        let send: Arc<dyn Fn(Control) + Send + Sync> = Arc::new(send);
        let shared = Arc::new(Mutex::new(Shared {
            swap_ctrl_cmd,
            ..Default::default()
        }));
        let hotkey = Arc::new(AtomicBool::new(false));
        let game_hotkey = Arc::new(AtomicBool::new(false));
        let ghk = game_hotkey.clone();
        let grab = GrabSwitch::default();
        let mut grabber = tablex_input::grabber()?;
        tablex_render::set_viewer_keys(tablex_input::viewer_key);
        let (sh, hk, tx, sw) = (shared.clone(), hotkey.clone(), send.clone(), grab.clone());
        let sent = Arc::new(Mutex::new(SentCounts::default()));
        let counts = sent.clone();
        let input = move |ev: InputEvent| {
            if let Ok(mut c) = counts.lock() {
                match ev {
                    InputEvent::Key { .. } => c.keys += 1,
                    InputEvent::MouseAbs { .. } | InputEvent::MouseRel { .. } => c.mouse += 1,
                    InputEvent::Button { .. } => c.buttons += 1,
                    InputEvent::Scroll { .. } => c.scroll += 1,
                    InputEvent::ReleaseAll => {}
                }
            }
            tx(Control::Input(ev))
        };
        grabber.start(
            grab.clone(),
            Box::new(move |local| {
                let mut s = sh.lock().unwrap();
                match local {
                    LocalInput::Hotkey => {
                        hk.store(true, Ordering::Relaxed);
                        wake();
                    }
                    LocalInput::GameHotkey => {
                        ghk.store(true, Ordering::Relaxed);
                        wake();
                    }
                    LocalInput::Key { hid, down } => {
                        let hid = if s.swap_ctrl_cmd {
                            tablex_input::keymap::remap(hid, true, false)
                        } else {
                            hid
                        };
                        let Hid { page, usage } = hid;
                        input(InputEvent::Key { page, usage, down });
                    }
                    LocalInput::MouseMove { x, y } => {
                        if s.away.is_some() || s.game {
                            return; // captured: motion arrives as deltas
                        }
                        if s.disarmed && s.off_edges(x, y) {
                            s.disarmed = false;
                        }
                        let at = match s.locate(x, y) {
                            Some(p) => Some(p),
                            // Dragging: follow along the edge of that view.
                            None if !s.pressed.is_empty() => s
                                .inside
                                .and_then(|(i, _, _)| s.clamp_to(i, x, y).map(|(a, b)| (i, a, b))),
                            None => None,
                        };
                        // Off the edge of this desktop, toward a remote screen
                        // not shown here: capture the mouse and go there.
                        if let (Some((i, nx, ny)), false, true) =
                            (at, s.disarmed, s.pressed.is_empty())
                        {
                            if let Some(away) = s.cross_out(x, y, i, nx, ny) {
                                s.away = Some(away);
                                s.inside = None;
                                sw.set_mouse(true);
                                if let Some(Step::Remote { display_id, nx, ny }) =
                                    s.move_away(0.0, 0.0)
                                {
                                    input(InputEvent::MouseAbs {
                                        display_id,
                                        x: nx,
                                        y: ny,
                                    });
                                }
                                return;
                            }
                        }
                        if let Some((i, nx, ny)) = at {
                            if s.inside != Some((i, nx, ny)) {
                                let display_id = s.views[i].display_id;
                                input(InputEvent::MouseAbs {
                                    display_id,
                                    x: nx,
                                    y: ny,
                                });
                            }
                        }
                        s.inside = at;
                    }
                    LocalInput::MouseDelta { dx, dy } if s.game => {
                        if let Some((dx, dy)) = s.game_motion(dx, dy) {
                            input(InputEvent::MouseRel { dx, dy });
                        }
                    }
                    LocalInput::MouseDelta { dx, dy } => match s.move_away(dx, dy) {
                        Some(Step::Remote { display_id, nx, ny }) => {
                            input(InputEvent::MouseAbs {
                                display_id,
                                x: nx,
                                y: ny,
                            });
                        }
                        Some(Step::Back {
                            view,
                            local,
                            nx,
                            ny,
                        }) => {
                            sw.set_mouse(false);
                            s.disarmed = true;
                            tablex_input::warp_cursor(local.0, local.1);
                            let display_id = s.views[view].display_id;
                            input(InputEvent::MouseAbs {
                                display_id,
                                x: nx,
                                y: ny,
                            });
                            s.inside = Some((view, nx, ny));
                        }
                        None => {
                            // Layout gone (session changing): let go.
                            s.away = None;
                            sw.set_mouse(false);
                        }
                    },
                    LocalInput::Button { button, down } => {
                        let was_pressed = s.pressed.contains(&button);
                        if down && (s.inside.is_some() || s.away.is_some() || s.game) {
                            s.pressed.push(button);
                            input(InputEvent::Button { button, down });
                        } else if !down && was_pressed {
                            s.pressed.retain(|b| *b != button);
                            input(InputEvent::Button { button, down });
                        }
                    }
                    LocalInput::Scroll { dx, dy, precise } => {
                        if s.inside.is_some() || s.away.is_some() || s.game {
                            input(InputEvent::Scroll { dx, dy, precise });
                        }
                    }
                }
            }),
        )?;
        Ok(Self {
            grabber,
            grab,
            shared,
            hotkey,
            game_hotkey,
            was_grabbing: false,
            send,
            sent,
            last_log: std::time::Instant::now(),
            last_keys: tablex_input::stats::snapshot(),
        })
    }

    /// Called every UI frame with the current viewer geometry and focus.
    pub fn update(
        &mut self,
        views: Vec<ViewArea>,
        around: Surroundings,
        viewer_focused: bool,
        swap_ctrl_cmd: bool,
    ) {
        {
            let mut s = self.shared.lock().unwrap();
            if s.views != views {
                s.views = views;
            }
            if s.around != around {
                s.around = around;
            }
            s.swap_ctrl_cmd = swap_ctrl_cmd;
            if (s.away.is_some() || s.game) && (!viewer_focused || s.views.is_empty()) {
                // Switched away (hotkey, Alt+Tab): give the mouse back.
                s.away = None;
                s.game = false;
                self.grab.set_mouse(false);
            }
        }
        self.grab.set(viewer_focused);
        if self.was_grabbing != viewer_focused {
            tracing::info!(
                "keyboard → {}",
                if viewer_focused { "remote" } else { "local" }
            );
        }
        if self.was_grabbing && !viewer_focused {
            // Keys held when focus left would stay down on the remote.
            (self.send)(Control::Input(InputEvent::ReleaseAll));
            self.shared.lock().unwrap().pressed.clear();
        }
        self.was_grabbing = viewer_focused;
        self.log_activity(viewer_focused);
    }

    /// Windows showing the remote screen (native ids): keys go remote while
    /// one of them is in front, decided by the hook at each key.
    pub fn set_key_targets(&self, enabled: bool, targets: Vec<u64>) {
        self.grab.set_targets(enabled, targets);
    }

    /// Keys are going to the remote right now.
    pub fn keys_remote(&self) -> bool {
        self.grab.wants_keys(tablex_render::foreground_id())
    }

    /// Every 2 s with activity: what the hooks saw and what was sent (which
    /// keys is never logged).
    fn log_activity(&mut self, grabbing: bool) {
        if self.last_log.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        self.last_log = std::time::Instant::now();
        let now = tablex_input::stats::snapshot();
        let (g, p, u) = (
            now.0 - self.last_keys.0,
            now.1 - self.last_keys.1,
            now.2 - self.last_keys.2,
        );
        self.last_keys = now;
        let sent = std::mem::take(&mut *self.sent.lock().unwrap());
        if g + p + u + sent.keys + sent.mouse + sent.buttons + sent.scroll > 0 {
            tracing::info!(
                "input: keyboard → {}; hook keys grabbed {g}, left local {p}, unmapped {u}; \
                 sent {} keys, {} mouse moves, {} buttons, {} scrolls",
                if grabbing { "remote" } else { "local" },
                sent.keys,
                sent.mouse,
                sent.buttons,
                sent.scroll
            );
        }
    }

    /// Game mode on/off (it also ends by itself when the focus leaves).
    pub fn set_game(&self, on: bool) {
        let mut s = self.shared.lock().unwrap();
        s.game = on;
        s.game_rest = (0.0, 0.0);
        self.grab.set_mouse(on || s.away.is_some());
    }

    pub fn game(&self) -> bool {
        self.shared.lock().unwrap().game
    }

    /// The game mode hotkey was pressed since the last call.
    pub fn take_game_hotkey(&self) -> bool {
        self.game_hotkey.swap(false, Ordering::Relaxed)
    }

    /// The switch hotkey was pressed since the last call.
    pub fn take_hotkey(&self) -> bool {
        self.hotkey.swap(false, Ordering::Relaxed)
    }
}

impl Drop for RemoteControl {
    fn drop(&mut self) {
        self.grab.set(false);
        self.grab.set_mouse(false);
        self.grabber.stop();
        (self.send)(Control::Input(InputEvent::ReleaseAll));
    }
}

/// `v` kept within `len` points from `start`. Never panics: a minimised window
/// or a bad area from the remote is empty.
fn inside(v: f32, start: f32, len: f32) -> f32 {
    v.max(start).min((start + len - 1.0).max(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablex_render::Rect;

    fn view() -> Shared {
        Shared {
            views: vec![ViewArea {
                display_id: 7,
                window: Rect {
                    x: 100.0,
                    y: 50.0,
                    w: 1600.0,
                    h: 1200.0,
                },
                frame: (1920, 1080),
                zoom: 1.0,
                blocked: vec![Rect {
                    x: 600.0,
                    y: 200.0,
                    w: 600.0,
                    h: 52.0,
                }],
                remote: None,
            }],
            ..Default::default()
        }
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Windows PC with two 1920×1080 monitors showing two extra screens of a
    /// Mac, placed left of the Mac's own 1512×982 screen.
    fn extended() -> Shared {
        let view = |i: u32, x: f32, rx: f32| ViewArea {
            display_id: 10 + i,
            window: rect(x, 0.0, 1920.0, 1080.0),
            frame: (1920, 1080),
            zoom: 1.0,
            blocked: vec![],
            remote: Some(rect(rx, 0.0, 1920.0, 1080.0)),
        };
        Shared {
            views: vec![view(0, 0.0, -3840.0), view(1, 1920.0, -1920.0)],
            around: Surroundings {
                remote_screens: vec![(1, rect(0.0, 0.0, 1512.0, 982.0))],
                local_monitors: vec![
                    rect(0.0, 0.0, 1920.0, 1080.0),
                    rect(1920.0, 0.0, 1920.0, 1080.0),
                ],
            },
            ..Default::default()
        }
    }

    #[test]
    fn crosses_to_the_hidden_screen_at_the_desktop_edge() {
        let mut s = extended();
        // Right edge of the right monitor = right edge of the last extra
        // screen, which touches the Mac's own screen.
        let (i, nx, ny) = s.locate(3839.5, 500.0).unwrap();
        let away = s.cross_out(3839.5, 500.0, i, nx, ny).expect("crosses");
        assert_eq!(away.display_id, 1);
        assert!(away.x >= 0.0 && away.x < 3.0);
        // Between the two local monitors: no crossing.
        let (i, nx, ny) = s.locate(1919.5, 500.0).unwrap();
        assert_eq!(s.cross_out(1919.5, 500.0, i, nx, ny), None);
        // Left edge: nothing on the remote there.
        let (i, nx, ny) = s.locate(0.0, 500.0).unwrap();
        assert_eq!(s.cross_out(0.0, 500.0, i, nx, ny), None);
        // Below the Mac's screen height: nothing to cross to.
        let (i, nx, ny) = s.locate(3839.5, 1050.0).unwrap();
        assert_eq!(s.cross_out(3839.5, 1050.0, i, nx, ny), None);

        // Moving on the Mac's screen, then back onto the extra screen.
        s.away = Some(away);
        match s.move_away(300.0, 10.0) {
            Some(Step::Remote {
                display_id: 1, nx, ..
            }) => assert!(nx > 0.19 && nx < 0.21),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            s.move_away(10_000.0, 0.0),
            Some(Step::Remote { display_id: 1, .. })
        ));
        match s.move_away(-1600.0, 0.0) {
            Some(Step::Back { view: 1, local, .. }) => {
                assert!(local.0 > 3700.0 && local.0 < 3840.0, "{local:?}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(s.away, None);
    }

    #[test]
    fn crossing_rearms_only_after_leaving_the_edge() {
        let s = extended();
        assert!(!s.off_edges(3839.0, 500.0));
        assert!(s.off_edges(3800.0, 500.0));
        assert!(
            s.off_edges(1919.0, 500.0),
            "between monitors is not an edge"
        );
    }

    #[test]
    fn pointer_maps_into_the_remote_display() {
        let s = view();
        assert_eq!(s.locate(900.0, 650.0), Some((0, 0.5, 0.5)));
        assert_eq!(s.locate(900.0, 100.0), None, "letterbox");
        assert_eq!(s.locate(800.0, 220.0), None, "over the toolbar");
        assert_eq!(s.locate(50.0, 650.0), None, "outside the window");
    }

    /// `f32::clamp` panics on an empty range, and a minimised window is one.
    #[test]
    fn empty_areas_do_not_panic() {
        assert_eq!(inside(50.0, 10.0, 0.0), 10.0);
        assert_eq!(inside(50.0, 10.0, -5.0), 10.0);
        assert_eq!(inside(f32::NAN, 10.0, 100.0), 10.0);
        assert_eq!(inside(500.0, 10.0, 100.0), 109.0);
        assert_eq!(inside(50.0, 10.0, 100.0), 50.0);
    }

    #[test]
    fn game_motion_keeps_the_fractions() {
        let mut s = view();
        assert_eq!(s.game_motion(0.6, -0.6), None);
        assert_eq!(s.game_motion(0.6, -0.6), Some((1, -1)));
        assert_eq!(s.game_motion(5000.0, 0.0), Some((5000, 0)), "no edge");
    }

    #[test]
    fn drag_outside_clamps_to_the_edge() {
        let s = view();
        let (x, _) = s.clamp_to(0, 5000.0, 650.0).unwrap();
        assert!(x > 0.99);
    }
}
