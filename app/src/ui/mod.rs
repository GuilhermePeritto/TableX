//! The TableX interface. Identical on every OS: custom window chrome,
//! embedded fonts and icons, everything painted by the app.
//!
//! Screens:
//! - main window: settings (sidebar pages) + "access another device" panel;
//! - compact session window: shown while this machine is being controlled,
//!   or while it controls another one;
//! - floating viewer toolbars: shown over the remote screen while controlling;
//! - floating windows: access request (always on top) and the "being
//!   controlled" badge.

mod floating;
mod main_view;
mod overlay;
mod sharing_view;
#[cfg(test)]
mod snapshots;
mod theme;
mod widgets;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Stroke, StrokeKind, Vec2};
use egui_phosphor::regular as ph;
use tablex_proto::{PeerInfo, RejectReason};
use tablex_render::{ViewControls, ViewerWindow};

use crate::control::{RemoteControl, Surroundings, ViewArea};
use crate::peer::{Command, Event, PeerHandle};
use crate::permissions::{self, Permission};
use crate::settings::Settings;
use theme::Gfx;

const MAIN_SIZE: Vec2 = Vec2::new(1160.0, 720.0);
const SHARING_SIZE: Vec2 = Vec2::new(940.0, 440.0);

pub fn run(handle: PeerHandle, settings: Settings) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("TableX")
            .with_icon(std::sync::Arc::new(
                eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon/icon.png"))
                    .unwrap_or_default(),
            ))
            .with_inner_size(MAIN_SIZE)
            .with_min_inner_size([760.0, 420.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(true)
            .with_resizable(true),
        ..Default::default()
    };
    eframe::run_native(
        "TableX",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let _ = handle.repaint.set(Box::new(move || ctx.request_repaint()));
            theme::setup(&cc.egui_ctx);
            let gfx = Gfx::new(&cc.egui_ctx);
            Ok(Box::new(App::new(handle, settings, gfx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    General,
    Security,
    Notifications,
    About,
}

/// The "controlling" direction (this machine views another one).
enum Mode {
    Idle,
    Connecting,
    Controlling { since: Instant },
}

/// The "sharing" direction (another machine views this one). Independent of
/// [`Mode`]: both can be active at once.
struct SharingInfo {
    since: Instant,
    with: String,
}

enum Dialog {
    Incoming {
        from: String,
        code: String,
    },
    NeedCode {
        addr: SocketAddr,
        /// Device code of the machine that asked for it (checked on retry).
        device: String,
        wrong: bool,
        code: String,
    },
    SetCode {
        code: String,
    },
    /// Missing OS permissions, explained once at startup.
    Permissions,
}

struct Viewer {
    window: Box<dyn ViewerWindow>,
    controls: Arc<ViewControls>,
    display_id: u32,
    /// Remote frame size.
    size: (u32, u32),
    /// Where it sits on the remote desktop (points).
    area: Option<tablex_render::Rect>,
}

/// A self-test running on a worker thread (or finished), shared with the UI.
#[derive(Default)]
pub(crate) struct SelfTestShared {
    /// Latest message from the probes.
    message: std::sync::Mutex<String>,
    /// (done, total)
    progress: std::sync::Mutex<(usize, usize)>,
    /// Report and where it was saved (or why it was not).
    result: std::sync::Mutex<Option<(crate::selftest::Report, Result<std::path::PathBuf, String>)>>,
    /// Microphone driver installation from the result window.
    pub(crate) install: DriverInstall,
}

/// A microphone driver installation: `Some(None)` while it runs, then its
/// outcome.
pub(crate) type DriverInstall = Arc<std::sync::Mutex<Option<Option<Result<(), String>>>>>;

/// Installs the bundled "TableX" driver on a worker thread (macOS asks for
/// the password meanwhile), reporting into `slot`.
fn install_driver(slot: &DriverInstall, ctx: &egui::Context) {
    let Some(bundled) = crate::selftest::bundled_driver() else {
        return;
    };
    {
        let mut install = slot.lock().unwrap();
        if matches!(*install, Some(None)) {
            return;
        }
        *install = Some(None);
    }
    let slot = slot.clone();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let outcome = tablex_audio::driver::install(&bundled).map_err(|e| e.to_string());
        if let Err(e) = &outcome {
            tracing::warn!("driver install: {e}");
        }
        *slot.lock().unwrap() = Some(Some(outcome));
        ctx.request_repaint();
    });
}

impl SelfTestShared {
    pub(crate) fn install_driver(&self, ctx: &egui::Context) {
        install_driver(&self.install, ctx);
    }
}

struct UiPrompt {
    shared: Arc<SelfTestShared>,
    ctx: egui::Context,
}

impl crate::selftest::Prompt for UiPrompt {
    fn say(&self, text: &str) {
        *self.shared.message.lock().unwrap() = text.to_string();
        self.ctx.request_repaint();
    }
}

pub struct App {
    peer: PeerHandle,
    gfx: Gfx,
    settings: Settings,
    page: Page,
    target: String,
    /// Remote peer, its address and its (TLS-verified) device code.
    remote: Option<(PeerInfo, SocketAddr, String)>,
    mode: Mode,
    sharing: Option<SharingInfo>,
    /// (is_error, message)
    status: Option<(bool, String)>,
    dialog: Option<Dialog>,
    viewers: Vec<Viewer>,
    show_settings_while_sharing: bool,
    show_devices: bool,
    /// Keyboard and mouse go to the remote (off = view only).
    input_enabled: bool,
    remote_control: Option<RemoteControl>,
    /// This machine's monitors (logical points), refreshed every second.
    local_monitors: Vec<tablex_render::Rect>,
    /// `tablex_render::fingerprint` of the monitors above.
    local_fingerprint: String,
    /// Monitors asked to become Mac screens for the session being opened
    /// (index = `StreamParams::local_monitor`).
    extend_monitors: Vec<tablex_render::Monitor>,
    /// Connect again to the last target once the current session is over.
    pending_reconnect: bool,
    /// Follows the monitors during a session with extra screens.
    monitor_watch: crate::screens::Watch,
    /// Screens already worked out for the reconnect (DDC/CI runs once).
    prepared_screens: Option<Vec<tablex_render::Monitor>>,
    /// The Mac is showing this computer's monitors as its extra screens.
    extended_session: bool,
    /// Last remote pointer shape (applied to new viewer windows too).
    cursor_shape: Option<tablex_render::Cursor>,
    /// Viewer toolbars on screen this frame (clicks there stay local).
    overlay_rects: Vec<tablex_render::Rect>,
    overlay_fullscreen: bool,
    overlay_since: Instant,
    overlay_top: overlay::AutoHide,
    overlay_bottom: overlay::AutoHide,
    /// This user ended the session (no "the other side ended it" message).
    ending_locally: bool,
    /// Floating message and when it appeared.
    toast: Option<(String, Instant)>,
    /// Last logged (input enabled, viewer focused, toolbar focused).
    focus_logged: Option<(bool, bool, bool)>,
    /// When the pending access request arrived.
    request_since: Instant,
    /// Dragging the toolbar: cursor offset from its left edge.
    toolbar_drag: Option<f32>,
    /// The KVM hotkey handed the screen back to the local desktop.
    kvm_local: bool,
    /// The mouse is captured and only its motion is sent (games).
    game_mode: bool,
    /// Informational message about the session (e.g. input unavailable).
    notice: Option<String>,
    missing_permissions: Vec<Permission>,
    permissions_checked: Instant,
    /// Screen Recording was requested: macOS applies it after a relaunch.
    screen_permission_requested: bool,
    applied_size: Option<Vec2>,
    last_log: Instant,
    pub(crate) updater: crate::update::Updater,
    started: Instant,
    /// Version already announced with a toast.
    update_announced: Option<String>,
    /// The self-test window (running or showing its result).
    selftest: Option<Arc<SelfTestShared>>,
    /// This machine's microphone is muted (sent to a controlled Mac).
    mic_muted: bool,
    /// Showing the offer to install the "TableX" microphone (this Mac is
    /// controlled by a Windows PC).
    mic_offer: bool,
    /// Installation started from that offer.
    mic_install: DriverInstall,
}

impl App {
    fn poll_updates(&mut self, ctx: &egui::Context) {
        use crate::update::State;
        self.updater.tick(self.settings.check_updates, self.started);
        match self.updater.state() {
            State::Checking | State::Downloading { .. } => {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
            State::Available(r) if self.update_announced.as_ref() != Some(&r.version) => {
                self.update_announced = Some(r.version.clone());
                self.toast(format!(
                    "TableX {} disponível. Atualize em Configurações › Sobre.",
                    r.version
                ));
            }
            _ => {}
        }
        if self.started.elapsed() < Duration::from_secs(12) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Runs the downloaded update and quits (it reopens on the new version).
    pub(crate) fn install_update(&mut self, ctx: &egui::Context) {
        match self.updater.install() {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.status = Some((true, e)),
        }
    }

    fn new(peer: PeerHandle, settings: Settings, gfx: Gfx) -> Self {
        let target = settings.last_target.clone();
        peer.send(Command::SetClipboardSync(settings.sync_clipboard));
        peer.send(Command::SetAudio {
            share: settings.share_audio,
            play: settings.remote_audio,
        });
        Self {
            peer,
            gfx,
            settings,
            page: Page::General,
            target,
            remote: None,
            mode: Mode::Idle,
            sharing: None,
            status: None,
            dialog: None,
            viewers: Vec::new(),
            show_settings_while_sharing: false,
            show_devices: true,
            input_enabled: true,
            remote_control: None,
            local_monitors: Vec::new(),
            local_fingerprint: String::new(),
            extend_monitors: Vec::new(),
            pending_reconnect: false,
            monitor_watch: Default::default(),
            prepared_screens: None,
            extended_session: false,
            cursor_shape: None,
            overlay_rects: Vec::new(),
            overlay_fullscreen: false,
            overlay_since: Instant::now(),
            overlay_top: overlay::AutoHide::new(Instant::now()),
            overlay_bottom: overlay::AutoHide::new(Instant::now()),
            toolbar_drag: None,
            request_since: Instant::now(),
            ending_locally: false,
            updater: crate::update::Updater::new(),
            started: Instant::now(),
            update_announced: None,
            selftest: None,
            mic_muted: false,
            mic_offer: false,
            mic_install: DriverInstall::default(),
            focus_logged: None,
            toast: None,
            kvm_local: false,
            game_mode: false,
            notice: None,
            missing_permissions: Vec::new(),
            permissions_checked: Instant::now() - Duration::from_secs(10),
            screen_permission_requested: false,
            applied_size: None,
            last_log: Instant::now(),
        }
    }

    /// Starts the self-test on a worker thread. Monitors are read here, on the
    /// UI thread, because macOS only allows that on the main thread.
    pub(crate) fn start_selftest(&mut self, ctx: &egui::Context) {
        if !matches!(self.mode, Mode::Idle) || self.sharing.is_some() || self.selftest.is_some() {
            return;
        }
        crate::selftest::capture_monitors();
        let shared = Arc::new(SelfTestShared::default());
        self.selftest = Some(shared.clone());
        let prompt = UiPrompt {
            shared,
            ctx: ctx.clone(),
        };
        std::thread::spawn(move || {
            let report = crate::selftest::run(&prompt, |done, total| {
                *prompt.shared.progress.lock().unwrap() = (done, total);
                prompt.ctx.request_repaint();
            });
            let saved = report.save().map_err(|e| e.to_string());
            *prompt.shared.result.lock().unwrap() = Some((report, saved));
            prompt.ctx.request_repaint();
        });
    }

    /// Re-reads the OS permission state (cheap) about once a second.
    fn refresh_permissions(&mut self) {
        if self.permissions_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        let first = self.permissions_checked.elapsed() > Duration::from_secs(5);
        self.permissions_checked = Instant::now();
        let monitors = tablex_render::monitors();
        self.local_monitors = monitors.iter().map(|m| m.rect).collect();
        self.local_fingerprint = tablex_render::fingerprint(&monitors);
        let before = self.missing_permissions.clone();
        self.missing_permissions = permissions::missing();
        if first && !self.missing_permissions.is_empty() && self.dialog.is_none() {
            self.dialog = Some(Dialog::Permissions);
        }
        // Accessibility granted mid-session: start sending input now.
        if before.contains(&Permission::Accessibility)
            && !self
                .missing_permissions
                .contains(&Permission::Accessibility)
        {
            self.notice = None;
        }
    }

    /// Starts forwarding keyboard/mouse for the viewers just opened.
    fn start_remote_control(&mut self, ctx: &egui::Context) {
        let commands = self.peer.commands.clone();
        let wake = ctx.clone();
        match RemoteControl::start(
            move |msg| {
                let _ = commands.send(Command::SendControl(msg));
            },
            move || wake.request_repaint(),
            self.settings.swap_ctrl_cmd,
        ) {
            Ok(rc) => self.remote_control = Some(rc),
            Err(tablex_input::InputError::PermissionDenied) => {
                self.notice = Some(
                    "Para enviar teclado e mouse, permita o TableX em Ajustes do Sistema → Privacidade e Segurança → Acessibilidade."
                        .into(),
                );
                self.dialog = Some(Dialog::Permissions);
            }
            Err(e) => self.notice = Some(format!("Teclado e mouse indisponíveis: {e}")),
        }
    }

    /// Feeds the viewer geometry and focus to the input grabber.
    fn update_remote_control(&mut self, ctx: &egui::Context) {
        if self.remote_control.is_none()
            && !self.viewers.is_empty()
            && !self
                .missing_permissions
                .contains(&Permission::Accessibility)
            && self.notice.is_some()
        {
            // Permission granted after the session started.
            self.notice = None;
            self.start_remote_control(ctx);
        }
        for v in &self.viewers {
            v.window.refresh_cursor();
        }
        let Some(rc) = self.remote_control.as_mut() else {
            return;
        };
        let views: Vec<ViewArea> = if self.input_enabled {
            self.viewers
                .iter()
                .filter(|v| v.window.is_active())
                .filter_map(|v| {
                    Some(ViewArea {
                        display_id: v.display_id,
                        window: v.window.frame()?,
                        frame: v.size,
                        zoom: v.controls.zoom(),
                        blocked: self.overlay_rects.clone(),
                        remote: v.area,
                    })
                })
                .collect()
        } else {
            vec![]
        };
        rc.set_key_targets(
            self.input_enabled,
            self.viewers
                .iter()
                .map(|v| v.window.native_id())
                .filter(|&id| id != 0)
                .collect(),
        );
        let viewer_focus = self.viewers.iter().any(|v| v.window.has_focus());
        let overlay_focus = overlay::overlay_focused(ctx);
        let focused = self.input_enabled && (viewer_focus || overlay_focus);
        let why = (self.input_enabled, viewer_focus, overlay_focus);
        if self.focus_logged != Some(why) {
            self.focus_logged = Some(why);
            tracing::info!(
                "focus: input enabled {}, remote screen focused {}, toolbar focused {}, foreground window {:?}",
                why.0,
                why.1,
                why.2,
                tablex_render::foreground_window_title()
            );
        }
        // Remote screens not shown here (the Mac's own screen when this
        // machine's monitors are its extra screens): the mouse crosses there.
        let shown: Vec<u32> = self.viewers.iter().map(|v| v.display_id).collect();
        let remote_screens = if self.viewers.iter().any(|v| v.area.is_some()) {
            self.remote.as_ref().map_or(vec![], |r| {
                r.0.displays
                    .iter()
                    .filter(|d| !shown.contains(&d.id) && !d.virtual_display)
                    .map(|d| {
                        let s = d.scale.max(1.0);
                        (
                            d.id,
                            tablex_render::Rect {
                                x: d.x as f32,
                                y: d.y as f32,
                                w: d.width as f32 / s,
                                h: d.height as f32 / s,
                            },
                        )
                    })
                    .collect()
            })
        } else {
            vec![]
        };
        let around = Surroundings {
            remote_screens,
            local_monitors: self.local_monitors.clone(),
        };
        rc.update(views, around, focused, self.settings.swap_ctrl_cmd);
        let (switch, game) = (rc.take_hotkey(), rc.take_game_hotkey());
        // It ends by itself when the remote screen loses the focus.
        let ended = self.game_mode && !rc.game();
        if ended {
            self.set_game_mode(false);
        } else if game {
            self.set_game_mode(!self.game_mode);
        }
        if switch {
            self.toggle_kvm(ctx);
        }
    }

    /// Game mode: the mouse is captured and only its motion is sent, so the
    /// camera of a game turns without stopping at the edge of the screen. The
    /// local cursor is hidden meanwhile (it does not move).
    pub(super) fn set_game_mode(&mut self, on: bool) {
        let Some(rc) = &self.remote_control else {
            return;
        };
        if on == self.game_mode || (on && !self.input_enabled) {
            return;
        }
        rc.set_game(on);
        self.game_mode = on;
        tracing::info!("game mode {}", if on { "on" } else { "off" });
        let hidden = tablex_render::Cursor {
            width: 32,
            height: 32,
            hot_x: 0,
            hot_y: 0,
            scale: 1.0,
            rgba: vec![0; 32 * 32 * 4],
        };
        let shape = if on {
            Some(&hidden)
        } else {
            self.cursor_shape.as_ref()
        };
        for v in &self.viewers {
            v.window.set_cursor(shape);
        }
        self.toast(if on {
            format!(
                "Modo jogo ligado. Para sair: {}",
                main_view::GAME_HOTKEY_LABEL
            )
        } else {
            "Modo jogo desligado.".into()
        });
    }

    fn set_fullscreen_all(&self, on: bool) {
        for v in &self.viewers {
            v.window.set_fullscreen(on);
        }
    }

    /// Ctrl+Alt+Shift+F12: switch between the remote screen and this one.
    fn toggle_kvm(&mut self, ctx: &egui::Context) {
        if self.kvm_local {
            self.show_remote();
        } else {
            self.show_local(ctx);
        }
    }

    /// Minimizes the remote screens: this computer's own desktop is back,
    /// with the session (and its sound and microphone) still on.
    pub(super) fn show_local(&mut self, ctx: &egui::Context) {
        if self.viewers.is_empty() {
            return;
        }
        self.kvm_local = true;
        for v in &self.viewers {
            v.window.set_fullscreen(false);
            v.window.set_minimized(true);
        }
        // The session window has the way back ("Mostrar tela remota").
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::Minimized(false),
        );
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
    }

    /// Brings the remote screens back.
    pub(super) fn show_remote(&mut self) {
        if self.viewers.is_empty() {
            return;
        }
        let was_local = std::mem::take(&mut self.kvm_local);
        for v in &self.viewers {
            v.window.set_minimized(false);
        }
        self.viewers[0].window.focus();
        if was_local
            && (self.settings.start_fullscreen || self.extended_session || self.viewers.len() > 1)
        {
            self.set_fullscreen_all(true);
        }
    }

    fn send(&self, cmd: Command) {
        self.peer.send(cmd);
    }

    fn settings_changed(&mut self) {
        self.settings.save();
        self.send(Command::SetPolicy(self.settings.policy()));
        self.send(Command::SetQuality(self.settings.quality));
        self.send(Command::SetClipboardSync(self.settings.sync_clipboard));
        self.send_audio();
    }

    pub(crate) fn send_audio(&self) {
        self.send(Command::SetAudio {
            share: self.settings.share_audio,
            play: self.settings.remote_audio,
        });
    }

    /// Mutes / unmutes the microphone sent to a controlled Mac.
    pub(crate) fn toggle_mic(&mut self) {
        self.mic_muted = !self.mic_muted;
        self.send(Command::SetMic {
            muted: self.mic_muted,
        });
    }

    /// The "TableX" microphone offer while a Windows PC controls this Mac,
    /// then how its installation went. "Agora não" holds for the session.
    fn mic_driver_offer(&mut self, ctx: &egui::Context) {
        if self.mic_offer {
            match floating::mic_offer_window(ctx, &self.gfx) {
                Some(true) => {
                    self.mic_offer = false;
                    install_driver(&self.mic_install, ctx);
                }
                Some(false) => {
                    self.mic_offer = false;
                    self.send(Command::DeclineMicDriver);
                }
                None => {}
            }
        }
        let done = {
            let mut slot = self.mic_install.lock().unwrap();
            match &*slot {
                Some(Some(_)) => slot.take().flatten(),
                _ => None,
            }
        };
        match done {
            Some(Ok(())) => self.toast("Microfone TableX instalado.".into()),
            Some(Err(e)) => self.toast(format!("O microfone TableX não foi instalado: {e}")),
            None => {}
        }
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.status = Some((true, msg.into()));
    }

    /// "Conectar": resolves an IP or a device name/code found on the LAN.
    fn connect(&mut self) {
        let target = self.target.trim().to_string();
        if target.is_empty() {
            return self.error("Digite o nome, código ou IP do dispositivo");
        }
        // Picked by name/code from the LAN list: the remote must prove it
        // owns that code (TLS certificate fingerprint), or we refuse it.
        let found = parse_addr(&target).map(|a| (a, None)).or_else(|| {
            let d = self.peer.discovery.as_ref()?.find(&target)?;
            Some((d.addr, Some(d.code)))
        });
        let Some((addr, expect)) = found else {
            return self.error(format!("“{target}” não foi encontrado na rede local"));
        };
        self.settings.last_target = target;
        self.settings.save();
        let extend = self.extend_request();
        self.send(Command::SetExtend(extend));
        self.mode = Mode::Connecting;
        self.status = Some((false, format!("Conectando a {addr}…")));
        self.send(Command::Control {
            addr,
            access_code: None,
            expect,
        });
    }

    /// Asks the same computer again, over the connection already open (it
    /// does not ask its user again).
    fn reconnect(&mut self) {
        let Some((addr, code)) = self.remote.as_ref().map(|r| (r.1, r.2.clone())) else {
            self.target = self.settings.last_target.clone();
            return self.connect();
        };
        let extend = self.extend_request();
        self.send(Command::SetExtend(extend));
        self.mode = Mode::Connecting;
        self.send(Command::Control {
            addr,
            access_code: None,
            expect: Some(code),
        });
    }

    /// The monitors that become Mac screens: powered-on ones, or the one the
    /// user picked for this set of monitors. Logs each decision.
    fn screens_to_extend(&mut self) -> Vec<tablex_render::Monitor> {
        let mut all = tablex_render::monitors();
        for m in &mut all {
            m.power = tablex_render::monitor_power(&m.id);
        }
        let used = self.pick_screens(&mut all);
        for m in &all {
            tracing::info!(
                "monitor {} {}x{} escala {} energia {} → {}",
                m.id,
                m.width,
                m.height,
                m.scale,
                m.power.label(),
                if used.iter().any(|u| u.id == m.id) {
                    "usar"
                } else {
                    "ignorar"
                }
            );
        }
        self.hint_silent_monitor(&all, &used);
        used
    }

    /// The monitors of a reading to use, by the remembered choice or by which
    /// ones are on.
    fn pick_screens(&mut self, all: &mut [tablex_render::Monitor]) -> Vec<tablex_render::Monitor> {
        if crate::screens::settle_power(all, &mut self.settings.monitors_answering) {
            self.settings.save();
        }
        let choice = self
            .settings
            .monitor_choice
            .get(&tablex_render::fingerprint(all));
        crate::screens::screens_for(all, choice.map(Vec::as_slice))
    }

    /// A monitor was turned on or off, plugged or unplugged during a session:
    /// the Mac gets that many extra screens.
    fn follow_monitors(&mut self) {
        // Not while the person is using this computer: it would bring the
        // remote screens to the front.
        if !self.extended_session || self.pending_reconnect || self.ending_locally || self.kvm_local
        {
            self.monitor_watch = Default::default();
            return;
        }
        let Some(mut all) = self.monitor_watch.poll() else {
            return;
        };
        let wanted = self.pick_screens(&mut all);
        if self
            .monitor_watch
            .changed(&all, &self.extend_monitors, &wanted)
        {
            tracing::info!(
                "monitors changed: {} → {} extra screen(s)",
                self.extend_monitors.len(),
                wanted.len()
            );
            self.restart_with(wanted);
        }
    }

    /// Says once per monitor that it cannot be told on from off, and what to
    /// do if the guess is wrong.
    fn hint_silent_monitor(
        &mut self,
        all: &[tablex_render::Monitor],
        used: &[tablex_render::Monitor],
    ) {
        if all.len() < 2 {
            return;
        }
        let chosen = self
            .settings
            .monitor_choice
            .contains_key(&tablex_render::fingerprint(all));
        let silent = all.iter().enumerate().find_map(|(i, m)| {
            let out = !used.iter().any(|u| u.id == m.id);
            // Left out and used are different messages: one hint for each.
            let key = format!(
                "{}{}",
                tablex_render::fingerprint(std::slice::from_ref(m)),
                if out { ":fora" } else { "" }
            );
            (m.power == tablex_render::Power::Unknown
                && !(out && chosen)
                && !self.settings.monitors_hinted.contains(&key))
            .then_some((i + 1, out, key))
        });
        let Some((number, out, key)) = silent else {
            return;
        };
        self.settings.monitors_hinted.insert(key);
        self.settings.save();
        self.toast(if out {
            format!(
                "O monitor {number} parece desligado e ficou de fora. Se estiver ligado, clique em “Usar todos os monitores” na barra."
            )
        } else {
            format!(
                "O monitor {number} não informa se está ligado. Se estiver desligado, clique em “Usar só este monitor” na barra."
            )
        });
    }

    /// "Use my monitors as extra screens": one per usable local monitor.
    /// Always asked for (a non-Mac sharer simply ignores it); only a remote
    /// already known not to be a Mac is skipped.
    fn extend_request(&mut self) -> Option<tablex_proto::ExtendRequest> {
        if self
            .remote
            .as_ref()
            .is_some_and(|r| r.0.os != tablex_proto::Os::MacOs)
        {
            return None;
        }
        self.extend_monitors = self
            .prepared_screens
            .take()
            .unwrap_or_else(|| self.screens_to_extend());
        let monitors: Vec<_> = self
            .extend_monitors
            .iter()
            .map(|m| tablex_proto::VirtualSpec {
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
                scale: m.scale,
            })
            .collect();
        (!monitors.is_empty()).then_some(tablex_proto::ExtendRequest {
            monitors,
            side: self.settings.extend_side,
        })
    }

    /// "Usar só este monitor" / "Usar todos os monitores" in the session
    /// bar: remembers the choice for this set of monitors and reconnects.
    pub(super) fn choose_monitor(&mut self, only: Option<String>) {
        let key = self.local_fingerprint.clone();
        match only {
            Some(id) => {
                self.settings.monitor_choice.insert(key, vec![id]);
            }
            // Back to automatic, unless it was automatic already and left a
            // monitor out: then the person wants that one too.
            None => {
                if self.settings.monitor_choice.remove(&key).is_none() {
                    let all = tablex_render::monitors().into_iter().map(|m| m.id);
                    self.settings.monitor_choice.insert(key, all.collect());
                }
            }
        }
        self.settings.save();
        let screens = self.screens_to_extend();
        self.restart_with(screens);
    }

    /// Restarts the session with these monitors as the Mac's extra screens.
    fn restart_with(&mut self, screens: Vec<tablex_render::Monitor>) {
        let count = screens.len();
        self.prepared_screens = Some(screens);
        self.toast(format!(
            "Ajustando para {count} tela{}…",
            if count == 1 { "" } else { "s" }
        ));
        self.pending_reconnect = true;
        self.end_control();
    }

    /// This user ends the session in which this machine controls another.
    pub fn end_control(&mut self) {
        self.ending_locally = true;
        self.send(Command::StopControl);
    }

    /// This user stops being controlled.
    pub fn end_sharing(&mut self) {
        self.ending_locally = true;
        self.send(Command::StopSharing);
    }

    fn remote_name(&self) -> String {
        self.remote
            .as_ref()
            .map_or("O outro dispositivo".to_string(), |r| r.0.name.clone())
    }

    /// Floating message on screen (seen even with TableX in the background).
    fn toast(&mut self, text: String) {
        self.status = Some((false, text.clone()));
        self.toast = Some((text, Instant::now()));
    }

    fn cancel_connect(&mut self) {
        self.pending_reconnect = false;
        self.send(Command::CancelConnect);
        self.mode = Mode::Idle;
        self.status = None;
    }

    fn close_viewers(&mut self) {
        self.extended_session = false;
        self.remote_control = None;
        self.cursor_shape = None;
        self.kvm_local = false;
        self.game_mode = false;
        for v in self.viewers.drain(..) {
            v.window.close();
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.peer.events.try_recv() {
            match ev {
                Event::Connected { info, addr, code } => {
                    if matches!(self.mode, Mode::Connecting) {
                        self.status = Some((
                            false,
                            format!("Conectado a {} · código {code}. Aguardando…", info.name),
                        ));
                    }
                    self.remote = Some((info, addr, code));
                }
                Event::Disconnected => {
                    let active = !matches!(self.mode, Mode::Idle) || self.sharing.is_some();
                    let name = self.remote_name();
                    self.remote = None;
                    self.pending_reconnect = false;
                    self.close_viewers();
                    self.mode = Mode::Idle;
                    self.sharing = None;
                    self.mic_offer = false;
                    if active && !std::mem::take(&mut self.ending_locally) {
                        self.toast(format!("{name} se desconectou. A sessão foi encerrada."));
                    }
                }
                Event::Controlling(streams) => {
                    self.mode = Mode::Controlling {
                        since: Instant::now(),
                    };
                    self.pending_reconnect = false;
                    self.status = None;
                    self.notice = None;
                    self.show_settings_while_sharing = false;
                    self.overlay_since = Instant::now();
                    let is_mac = self
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.0.os == tablex_proto::Os::MacOs);
                    self.extended_session =
                        is_mac && streams.iter().any(|s| s.local_monitor.is_some());
                    if is_mac && streams.iter().all(|s| s.local_monitor.is_none()) {
                        self.notice = Some(
                            "O Mac não conseguiu criar as telas extras; mostrando a tela dele."
                                .into(),
                        );
                    }
                    self.open_viewers(&streams);
                    if !self.viewers.is_empty() {
                        self.start_remote_control(ctx);
                    }
                }
                Event::Sharing { with } => {
                    self.sharing = Some(SharingInfo {
                        since: Instant::now(),
                        with,
                    });
                    self.show_settings_while_sharing = false;
                }
                Event::StoppedViewing => {
                    self.close_viewers();
                    let was = matches!(self.mode, Mode::Controlling { .. });
                    if was || matches!(self.mode, Mode::Connecting) {
                        self.mode = Mode::Idle;
                    }
                    if std::mem::take(&mut self.pending_reconnect) {
                        self.ending_locally = false;
                        self.reconnect();
                        continue;
                    }
                    if was && !std::mem::take(&mut self.ending_locally) {
                        let name = self.remote_name();
                        self.toast(format!("{name} encerrou a sessão."));
                    }
                    self.ending_locally = false;
                }
                Event::StoppedSharing => {
                    self.mic_offer = false;
                    let was = self.sharing.take();
                    if let Some(info) = was {
                        if !std::mem::take(&mut self.ending_locally) {
                            self.toast(format!("{} encerrou a sessão.", info.with));
                        } else if self.settings.notify_session_end {
                            self.status = Some((false, "O compartilhamento foi encerrado".into()));
                        }
                    }
                    self.ending_locally = false;
                }
                Event::IncomingRequest { from, code } => {
                    if self.settings.notify_requests {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            egui::UserAttentionType::Critical,
                        ));
                    }
                    self.request_since = Instant::now();
                    self.dialog = Some(Dialog::Incoming { from, code });
                }
                Event::DismissRequest => {
                    if matches!(self.dialog, Some(Dialog::Incoming { .. })) {
                        self.dialog = None;
                    }
                }
                Event::Rejected(reason) => {
                    self.pending_reconnect = false;
                    if matches!(self.mode, Mode::Connecting) {
                        self.mode = Mode::Idle;
                    }
                    match (reason, self.remote.as_ref().map(|r| (r.1, r.2.clone()))) {
                        (RejectReason::AccessCode { wrong }, Some((addr, device))) => {
                            self.status = None;
                            self.dialog = Some(Dialog::NeedCode {
                                addr,
                                device,
                                wrong,
                                code: String::new(),
                            });
                        }
                        (reason, _) => self.error(reason.to_string()),
                    }
                }
                Event::Error(e) => {
                    self.pending_reconnect = false;
                    if matches!(self.mode, Mode::Connecting) {
                        self.mode = Mode::Idle;
                    }
                    self.error(e);
                }
                Event::Cursor(c) => {
                    if !self.game_mode {
                        for v in &self.viewers {
                            v.window.set_cursor(Some(&c));
                        }
                    }
                    self.cursor_shape = Some(c);
                }
                // Only sent during a sharing session; its end clears it.
                Event::OfferMicDriver => self.mic_offer = true,
                Event::Notice(msg) => {
                    self.notice = Some(msg.clone());
                    if self.controlling() || self.sharing.is_some() {
                        // The main window is usually behind the session.
                        self.toast(msg.clone());
                    }
                    self.status = Some((false, msg));
                }
            }
        }
    }

    /// Viewer windows must be created on the UI (main) thread.
    fn open_viewers(&mut self, streams: &[tablex_proto::StreamParams]) {
        let remote = self
            .remote
            .as_ref()
            .map_or("remoto".to_string(), |r| r.0.name.clone());
        let mut attach = Vec::new();
        let monitors = tablex_render::monitors();
        for (i, s) in streams.iter().enumerate() {
            match tablex_render::open_viewer(&format!("TableX — {remote}"), s.width, s.height) {
                Ok(v) => {
                    attach.push((v.presenter, v.controls.clone()));
                    self.viewers.push(Viewer {
                        window: v.window,
                        controls: v.controls,
                        display_id: s.display_id,
                        size: (s.width, s.height),
                        area: s.area.map(|[x, y, w, h]| tablex_render::Rect {
                            x: x as f32,
                            y: y as f32,
                            w: w as f32,
                            h: h as f32,
                        }),
                    });
                    let v = self.viewers.last().expect("just pushed");
                    if let Some(c) = &self.cursor_shape {
                        v.window.set_cursor(Some(c));
                    }
                    // Several screens (or extra screens): each on its own monitor.
                    if streams.len() > 1 || s.local_monitor.is_some() {
                        let index = s.local_monitor.map_or(i, |m| m as usize);
                        let target = if s.local_monitor.is_some() {
                            self.extend_monitors.get(index)
                        } else {
                            monitors.get(index)
                        };
                        if let Some(m) = target {
                            v.window.place_on(m);
                        }
                    }
                }
                Err(e) => {
                    self.error(format!("Não foi possível abrir o visualizador: {e}"));
                    self.end_control();
                    self.close_viewers();
                    return;
                }
            }
        }
        self.send(Command::AttachViewers(attach));
        // The remote screen takes this whole screen; the toolbars hang from
        // its edges. Extra screens are always full screen.
        let extended = streams.iter().any(|s| s.local_monitor.is_some());
        if self.settings.start_fullscreen || extended {
            self.set_fullscreen_all(true);
        }
        if let Some(v) = self.viewers.first() {
            v.window.focus();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        // The access request has its own always-on-top window, so it is seen
        // even when TableX is hidden behind other apps.
        if let Some(Dialog::Incoming { from, code }) = &self.dialog {
            let (from, code) = (from.clone(), code.clone());
            if let Some(accept) =
                floating::request_window(ctx, &self.gfx, &from, &code, self.request_since)
            {
                self.send(Command::Answer(accept));
                self.dialog = None;
            }
            return;
        }
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut action: Option<Command> = None;
        let mut save_code: Option<Option<String>> = None;
        let frame = widgets::card_frame()
            .inner_margin(egui::Margin::same(24))
            .fill(theme::CARD);
        let modal = egui::Modal::new(egui::Id::unique("tablex-dialog"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(140));
        let resp = modal.show(ctx, |ui| {
            ui.set_width(380.0);
            match dialog {
                Dialog::Incoming { .. } => {}
                Dialog::Permissions => {
                    ui.label(
                        egui::RichText::new(ph::SHIELD_WARNING)
                            .font(theme::icon(36.0))
                            .color(theme::ACCENT_SOFT),
                    );
                    ui.label(
                        egui::RichText::new("Permissões necessárias").font(theme::semibold(20.0)),
                    );
                    ui.label(
                        egui::RichText::new(
                            "O macOS pede sua autorização para o TableX compartilhar a tela e usar teclado e mouse.",
                        )
                        .color(theme::MUTED),
                    );
                    ui.add_space(10.0);
                    main_view::permission_rows(
                        ui,
                        &self.missing_permissions,
                        &mut self.screen_permission_requested,
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if widgets::secondary_button(ui, "Agora não").clicked() {
                            close = true;
                        }
                        if self.missing_permissions.is_empty()
                            && widgets::primary_button(ui, &self.gfx, ph::CHECK, "Pronto", 150.0, 40.0)
                                .clicked()
                        {
                            close = true;
                        }
                    });
                }
                Dialog::NeedCode {
                    addr,
                    device,
                    wrong,
                    code,
                } => {
                    ui.label(
                        egui::RichText::new(ph::KEY)
                            .font(theme::icon(36.0))
                            .color(theme::ACCENT_SOFT),
                    );
                    ui.label(egui::RichText::new("Código de acesso").font(theme::semibold(20.0)));
                    let msg = if *wrong {
                        "Código incorreto. Tente novamente."
                    } else {
                        "Este dispositivo exige um código para permitir o acesso."
                    };
                    ui.label(egui::RichText::new(msg).color(if *wrong {
                        theme::RED_HOVER
                    } else {
                        theme::MUTED
                    }));
                    ui.add_space(8.0);
                    let r = widgets::text_input(ui, ph::KEY, code, "Digite o código", 44.0);
                    r.request_focus();
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if widgets::secondary_button(ui, "Cancelar").clicked() {
                            close = true;
                        }
                        if widgets::primary_button(ui, &self.gfx, ph::PLAY, "Conectar", 150.0, 40.0)
                            .clicked()
                            || enter
                        {
                            action = Some(Command::Control {
                                addr: *addr,
                                access_code: Some(code.clone()),
                                // The code goes only to the device that asked.
                                expect: Some(device.clone()),
                            });
                            close = true;
                        }
                    });
                }
                Dialog::SetCode { code } => {
                    ui.label(
                        egui::RichText::new(ph::KEY)
                            .font(theme::icon(36.0))
                            .color(theme::ACCENT_SOFT),
                    );
                    ui.label(
                        egui::RichText::new("Definir código de acesso").font(theme::semibold(20.0)),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Quem se conectar a este dispositivo precisará digitar este código.",
                        )
                        .color(theme::MUTED),
                    );
                    ui.add_space(8.0);
                    widgets::text_input(
                        ui,
                        ph::KEY,
                        code,
                        "Novo código (deixe vazio para remover)",
                        44.0,
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if widgets::secondary_button(ui, "Cancelar").clicked() {
                            close = true;
                        }
                        if widgets::primary_button(ui, &self.gfx, ph::CHECK, "Salvar", 150.0, 40.0)
                            .clicked()
                        {
                            let c = code.trim().to_string();
                            save_code = Some((!c.is_empty()).then_some(c));
                            close = true;
                        }
                    });
                }
            }
        });
        if resp.should_close() && !matches!(dialog, Dialog::Incoming { .. }) {
            close = true;
        }
        if let Some(cmd) = action {
            if let Command::Control { .. } = cmd {
                self.mode = Mode::Connecting;
            }
            self.send(cmd);
        }
        if let Some(code) = save_code {
            self.settings.access_code = code;
            self.settings_changed();
        }
        if close {
            self.dialog = None;
        }
    }

    fn controlling(&self) -> bool {
        matches!(self.mode, Mode::Controlling { .. })
    }

    fn wanted_size(&self) -> Vec2 {
        if (self.sharing.is_some() || self.controlling()) && !self.show_settings_while_sharing {
            SHARING_SIZE
        } else {
            MAIN_SIZE
        }
    }
}

pub fn parse_addr(s: &str) -> Option<SocketAddr> {
    let s = s.trim();
    s.parse::<SocketAddr>().ok().or_else(|| {
        s.parse::<std::net::IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, tablex_proto::DEFAULT_PORT))
    })
}

pub fn format_duration(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Tell the other machine before going away.
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(Command::Shutdown(tx));
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0] // transparent: the window shape is painted by us
    }

    /// Runs even while the main window is minimized or covered (eframe then
    /// skips `ui`): session events must still be handled, and the floating
    /// windows (access request, badge, toolbar) and keyboard forwarding live
    /// in `ui`, so painting is forced while any of them is needed.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);
        self.refresh_permissions();
        self.follow_monitors();
        self.poll_updates(ctx);
        let floating = matches!(self.dialog, Some(Dialog::Incoming { .. }))
            || self.sharing.is_some()
            || !self.viewers.is_empty()
            || self.remote_control.is_some()
            || self.toast.is_some();
        if floating {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            if ctx.input(|i| i.viewport().visible() == Some(false)) {
                // Hidden: eframe paints only on request (throttled to 10 Hz).
                ctx.request_repaint();
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Resize the window when switching between the main and compact views.
        let want = self.wanted_size();
        if self.applied_size != Some(want) {
            if self.applied_size.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(want));
            }
            self.applied_size = Some(want);
        }

        // Closing a viewer window ends the control session.
        if !self.viewers.is_empty() && self.viewers.iter().any(|v| !v.window.is_open()) {
            self.end_control();
            self.close_viewers();
        }
        if !matches!(self.mode, Mode::Idle) || self.sharing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // Window body.
        let rect = ui.max_rect();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let radius = if maximized {
            CornerRadius::ZERO
        } else {
            CornerRadius::same(14)
        };
        ui.painter().rect_filled(rect, radius, theme::BG);

        if self.sharing.is_some() && !self.show_settings_while_sharing {
            sharing_view::show(self, ui, rect)
        } else if self.controlling() && !self.show_settings_while_sharing {
            sharing_view::show_controlling(self, ui, rect)
        } else {
            main_view::show(self, ui, rect)
        }

        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, theme::WINDOW_BORDER),
            StrokeKind::Inside,
        );
        if !maximized {
            widgets::resize_edges(&ctx, rect);
        }

        self.dialogs(&ctx);
        main_view::selftest_window(self, &ctx);
        overlay::show(self, &ctx);
        self.update_remote_control(&ctx);
        if let Some(info) = &self.sharing {
            if floating::sharing_badge(&ctx, &info.with, info.since) {
                self.end_sharing();
            }
        }
        self.mic_driver_offer(&ctx);
        if let Some((text, since)) = &self.toast {
            if since.elapsed() < Duration::from_secs(6) && self.settings.notify_session_end {
                if floating::toast(&ctx, text) {
                    self.toast = None;
                }
            } else {
                self.toast = None;
            }
        }

        if !self.viewers.is_empty() && self.last_log.elapsed() > Duration::from_secs(2) {
            self.last_log = Instant::now();
            let s = self.peer.stats.snapshot();
            tracing::info!(
                "viewer: latency p50 {:.2} ms p95 {:.2} ms, {:.0} fps, {:.1} Mbit/s, lost {}",
                s.p50_ms,
                s.p95_ms,
                s.fps,
                s.mbps,
                s.lost
            );
        }
    }
}

/// Applies a traffic-light click to the main window.
fn chrome_action(ctx: &egui::Context, action: Option<widgets::ChromeAction>) {
    match action {
        Some(widgets::ChromeAction::Close) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        Some(widgets::ChromeAction::Minimize) => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true))
        }
        Some(widgets::ChromeAction::Zoom) => {
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        None => {}
    }
}
