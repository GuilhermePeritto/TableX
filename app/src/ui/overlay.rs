//! Floating toolbars over the remote screen (reference image 2). They are
//! separate borderless, always-on-top egui windows positioned over the native
//! viewer window, so the video path itself stays untouched (no added latency).

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, ViewportBuilder,
    ViewportId, pos2, vec2,
};
use egui_phosphor::regular as ph;

use super::widgets::{self, toggle};
use super::{App, Mode, format_duration, theme};
use crate::media::Snapshot;
use tablex_render::ViewControls;

const PILL_FILL: Color32 = Color32::from_rgba_premultiplied(20, 17, 36, 236);
pub const TOOLBAR: egui::Vec2 = egui::Vec2::new(926.0, 52.0);
pub const AUDIO: egui::Vec2 = egui::Vec2::new(210.0, 50.0);
pub const ZOOM: egui::Vec2 = egui::Vec2::new(250.0, 50.0);

fn pill(ui: &mut Ui, rect: Rect) {
    let r = CornerRadius::same((rect.height() / 2.0) as u8);
    ui.painter().rect_filled(rect, r, PILL_FILL);
    ui.painter().rect_stroke(
        rect,
        r,
        Stroke::new(1.0, theme::WINDOW_BORDER),
        egui::StrokeKind::Inside,
    );
}

/// The toolbar hangs from the top edge of the screen: square top, round bottom.
fn tab(ui: &mut Ui, rect: Rect) {
    let r = (rect.height() / 2.0) as u8;
    let corners = CornerRadius {
        nw: 0,
        ne: 0,
        sw: r,
        se: r,
    };
    ui.painter().rect_filled(rect, corners, PILL_FILL);
    ui.painter().rect_stroke(
        rect,
        corners,
        Stroke::new(1.0, theme::WINDOW_BORDER),
        egui::StrokeKind::Inside,
    );
}

fn row(ui: &mut Ui, rect: Rect, pad: f32) -> Ui {
    ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(vec2(pad, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    )
}

fn floating(id: &str, pos: egui::Pos2, size: egui::Vec2) -> (ViewportId, ViewportBuilder) {
    (
        ViewportId::from_hash_of(id),
        ViewportBuilder::default()
            .with_title("TableX")
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_has_shadow(false)
            .with_taskbar(false)
            .with_always_on_top()
            // Never take the focus from the remote screen: keys only go to
            // the remote while its window is focused.
            .with_active(false)
            .with_position(pos)
            .with_inner_size(size),
    )
}

/// Ids of the floating toolbars.
pub const OVERLAY_IDS: [&str; 3] = ["tablex-toolbar", "tablex-audio", "tablex-zoom"];

/// One of the toolbars has the keyboard focus (after a click on it).
pub fn overlay_focused(ctx: &egui::Context) -> bool {
    OVERLAY_IDS
        .iter()
        .any(|id| ctx.input_for(ViewportId::from_hash_of(*id), |i| i.focused))
}

fn separator(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(1.0, 26.0), Sense::hover());
    ui.painter()
        .rect_filled(r, CornerRadius::ZERO, theme::BORDER);
}

/// What the toolbar shows.
#[derive(Clone)]
pub struct ToolbarState {
    pub since: Instant,
    pub stats: Snapshot,
    pub remote_name: String,
    pub rtt: String,
    pub fullscreen: bool,
    pub pinned: bool,
    /// Keys typed now go to the remote.
    pub keyboard: bool,
    /// How many monitors this computer has (the item below needs 2+).
    pub monitors: usize,
    /// A "use only this monitor" choice is remembered for this setup.
    pub only_one_monitor: bool,
    /// This computer's microphone goes to the remote (a Mac): `Some(muted)`.
    pub mic: Option<bool>,
    /// The video has been slow or losing frames for a while.
    pub degraded: bool,
}

#[derive(Default)]
pub struct ToolbarActions {
    pub stop: bool,
    pub toggle_fullscreen: bool,
    /// Minimize the remote screens and use this computer.
    pub minimize: bool,
    pub toggle_pin: bool,
    /// Game mode was asked for.
    pub game: bool,
    /// "Usar só este monitor" / "Usar todos os monitores" was clicked.
    pub toggle_monitor: bool,
    /// The microphone button was clicked.
    pub toggle_mic: bool,
    /// The grip is being dragged this frame.
    pub dragging: bool,
    pub drag_started: bool,
}

pub fn toolbar_ui(
    ui: &mut Ui,
    rect: Rect,
    s: &ToolbarState,
    remote_cursor: &mut bool,
) -> ToolbarActions {
    let mut out = ToolbarActions::default();
    tab(ui, rect);
    let mut row = row(ui, rect, 12.0);
    let ui = &mut row;
    ui.spacing_mut().item_spacing.x = 14.0;
    // Grip: drag the bar along the top edge.
    let (grip, grip_resp) = ui.allocate_exact_size(vec2(18.0, 34.0), Sense::drag());
    let grip_resp = grip_resp
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text("Arraste para mover a barra");
    ui.painter().text(
        grip.center(),
        Align2::CENTER_CENTER,
        ph::DOTS_SIX_VERTICAL,
        theme::icon(18.0),
        if grip_resp.hovered() || grip_resp.dragged() {
            theme::TEXT
        } else {
            theme::MUTED
        },
    );
    out.drag_started = grip_resp.drag_started();
    out.dragging = grip_resp.dragged();
    let waiting = s.stats.fps == 0.0 && s.stats.p50_ms == 0.0;
    let (dot, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let (color, label) = if waiting {
        (theme::YELLOW, "Conectando…")
    } else if s.degraded {
        (theme::YELLOW, "Conexão instável")
    } else {
        (theme::GREEN, "Conexão ativa")
    };
    widgets::status_dot(ui.painter(), dot.center(), color);
    let details = format!(
        "{} · {:.0} fps · {:.1} Mbit/s · RTT {} · perdidos {}",
        s.remote_name, s.stats.fps, s.stats.mbps, s.rtt, s.stats.lost
    );
    ui.label(RichText::new(label).font(theme::medium(14.5)))
        .on_hover_text(if s.degraded && !waiting {
            format!("A imagem está chegando com atraso ou falhas.\n{details}")
        } else {
            details
        });
    separator(ui);
    ui.label(RichText::new(format_duration(s.since.elapsed())).font(theme::medium(14.5)));
    ui.label(
        RichText::new(format!("{:.0} ms", s.stats.p50_ms))
            .font(theme::regular(13.0))
            .color(theme::MUTED),
    )
    .on_hover_text(format!(
        "Latência da imagem: p50 {:.1} ms · p95 {:.1} ms",
        s.stats.p50_ms, s.stats.p95_ms
    ));
    widgets::icon_button(ui, ph::KEYBOARD, 34.0, s.keyboard).on_hover_text(if s.keyboard {
        format!("Teclado enviado para {}", s.remote_name)
    } else {
        "Teclado neste computador (clique na tela remota para digitar nela)".to_string()
    });
    if let Some(muted) = s.mic {
        let icon = if muted {
            ph::MICROPHONE_SLASH
        } else {
            ph::MICROPHONE
        };
        if widgets::icon_button(ui, icon, 34.0, !muted)
            .on_hover_text(if muted {
                "Microfone desligado (clique para enviá-lo ao Mac como microfone TableX)"
            } else {
                "Microfone enviado ao Mac como microfone TableX (clique para silenciar)"
            })
            .clicked()
        {
            out.toggle_mic = true;
        }
    }
    separator(ui);
    if widgets::icon_button(ui, ph::MINUS, 34.0, false)
        .on_hover_text(format!(
            "Minimizar e usar este computador (a sessão continua). Atalho: {}",
            super::main_view::HOTKEY_LABEL
        ))
        .clicked()
    {
        out.minimize = true;
    }
    let full_icon = if s.fullscreen {
        ph::CORNERS_IN
    } else {
        ph::CORNERS_OUT
    };
    if widgets::icon_button(ui, full_icon, 34.0, s.fullscreen)
        .on_hover_text(if s.fullscreen {
            "Sair da tela cheia"
        } else {
            "Tela cheia"
        })
        .clicked()
    {
        out.toggle_fullscreen = true;
    }
    if widgets::icon_button(ui, ph::CURSOR, 34.0, *remote_cursor)
        .on_hover_text(if *remote_cursor {
            "Teclado e mouse enviados ao dispositivo remoto (clique para só visualizar)"
        } else {
            "Só visualizando (clique para controlar teclado e mouse)"
        })
        .clicked()
    {
        *remote_cursor = !*remote_cursor;
    }
    if widgets::icon_button(ui, ph::GAME_CONTROLLER, 34.0, false)
        .on_hover_text(format!(
            "Modo jogo: prende o mouse para girar a câmera. Para ligar e sair: {}",
            super::main_view::GAME_HOTKEY_LABEL
        ))
        .clicked()
    {
        out.game = true;
    }
    let pin_icon = if s.pinned {
        ph::PUSH_PIN
    } else {
        ph::PUSH_PIN_SLASH
    };
    if widgets::icon_button(ui, pin_icon, 34.0, s.pinned)
        .on_hover_text(if s.pinned {
            "Barra fixada (clique para esconder automaticamente)"
        } else {
            "Fixar a barra (ela fica sempre visível; no Windows pode custar ~1 quadro de latência)"
        })
        .clicked()
    {
        out.toggle_pin = true;
    }
    if s.monitors >= 2 {
        let (icon, tip) = if s.only_one_monitor {
            (ph::MONITOR, "Usar todos os monitores")
        } else {
            (ph::MONITOR_PLAY, "Usar só este monitor")
        };
        if widgets::icon_button(ui, icon, 34.0, s.only_one_monitor)
            .on_hover_text(tip)
            .clicked()
        {
            out.toggle_monitor = true;
        }
    }
    separator(ui);
    if widgets::danger_button(ui, ph::X, "Encerrar").clicked() {
        out.stop = true;
    }
    out
}

pub fn audio_ui(ui: &mut Ui, rect: Rect, on: &mut bool) -> bool {
    pill(ui, rect);
    let mut row = row(ui, rect, 12.0);
    let (r, _) = row.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
    row.painter().circle_filled(r.center(), 16.0, theme::BUTTON);
    row.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        ph::SPEAKER_HIGH,
        theme::icon(17.0),
        theme::TEXT,
    );
    row.label(RichText::new("Áudio remoto").font(theme::medium(14.0)));
    toggle(&mut row, on)
        .on_hover_text("Áudio (em breve)")
        .changed()
}

pub fn zoom_ui(ui: &mut Ui, rect: Rect, controls: &ViewControls) {
    pill(ui, rect);
    let mut row = row(ui, rect, 10.0);
    let ui = &mut row;
    let zoom = controls.zoom();
    if widgets::icon_button(ui, ph::MINUS, 32.0, false).clicked() {
        controls.set_zoom(zoom - 0.25);
    }
    ui.add_sized(
        [62.0, 30.0],
        egui::Label::new(RichText::new(format!("{:.0}%", zoom * 100.0)).font(theme::medium(15.0))),
    );
    if widgets::icon_button(ui, ph::PLUS, 32.0, false).clicked() {
        controls.set_zoom(zoom + 0.25);
    }
    separator(ui);
    if widgets::icon_button(
        ui,
        ph::FRAME_CORNERS,
        32.0,
        (zoom - 1.0).abs() < f32::EPSILON,
    )
    .on_hover_text("Ajustar à janela")
    .clicked()
    {
        controls.set_zoom(1.0);
    }
}

/// Gap between the bottom pills and the screen edges.
const EDGE: f32 = 16.0;
/// Toolbars stay visible this long after the session (or full screen) starts.
const INTRO: Duration = Duration::from_secs(4);
/// Hidden after this long without the mouse over them (unless pinned).
const AUTO_HIDE: Duration = Duration::from_millis(2500);
/// Mouse this close to the screen edge brings the toolbar back.
const REVEAL_EDGE: f32 = 4.0;
/// …within this horizontal distance from the toolbar.
const REVEAL_SLACK: f32 = 80.0;
/// Mouse this close to a toolbar keeps it shown.
const HOVER_MARGIN: f32 = 12.0;

/// Show/hide state of one group of floating toolbars.
pub struct AutoHide {
    pub visible: bool,
    last_needed: Instant,
}

impl AutoHide {
    pub fn new(now: Instant) -> Self {
        Self {
            visible: true,
            last_needed: now,
        }
    }

    /// `keep`: pinned, intro, dragging or the mouse is over it (only counts
    /// while visible). `reveal`: the mouse reached the edge.
    pub fn update(&mut self, now: Instant, keep: bool, hovered: bool, reveal: bool) -> bool {
        if keep || reveal || (self.visible && hovered) {
            self.visible = true;
            self.last_needed = now;
        } else if self.visible && now.duration_since(self.last_needed) >= AUTO_HIDE {
            self.visible = false;
        }
        self.visible
    }
}

/// Toolbar's left edge for a position fraction along the top of `frame`.
pub fn toolbar_left(frame: &tablex_render::Rect, frac: f32) -> f32 {
    frame.x + frac.clamp(0.0, 1.0) * (frame.w - TOOLBAR.x).max(0.0)
}

/// Inverse of [`toolbar_left`]: fraction for a wanted left edge (clamped).
pub fn toolbar_frac(frame: &tablex_render::Rect, left: f32) -> f32 {
    let span = (frame.w - TOOLBAR.x).max(1.0);
    ((left - frame.x) / span).clamp(0.0, 1.0)
}

fn contains(r: &tablex_render::Rect, margin: f32, (x, y): (f32, f32)) -> bool {
    x >= r.x - margin && x <= r.x + r.w + margin && y >= r.y - margin && y <= r.y + r.h + margin
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    app.overlay_rects.clear();
    let Mode::Controlling { since } = app.mode else {
        return;
    };
    if app.game_mode {
        // The mouse is captured: nothing here could be clicked, and anything
        // over the video costs latency.
        app.toolbar_drag = None;
        if overlay_focused(ctx) {
            if let Some(v) = app.viewers.first() {
                v.window.focus();
            }
        }
        return;
    }
    // Poll the cursor even while the toolbars are hidden.
    ctx.request_repaint_after(Duration::from_millis(60));
    let Some(first) = app.viewers.first() else {
        return;
    };
    let cursor = first.window.cursor().unwrap_or((-1e6, -1e6));
    // The toolbar hangs from the screen the mouse is on (so the monitor
    // item always refers to the monitor the user is looking at).
    let Some(viewer) = app
        .viewers
        .iter()
        .filter(|v| v.window.is_active())
        .find(|v| v.window.frame().is_some_and(|f| contains(&f, 0.0, cursor)))
        .or_else(|| app.viewers.iter().find(|v| v.window.is_active()))
    else {
        app.toolbar_drag = None;
        return; // another app is in front: hide the toolbars
    };
    let Some(frame) = viewer.window.frame() else {
        return;
    };
    let now = Instant::now();
    let fullscreen = viewer.window.is_fullscreen();
    if fullscreen != app.overlay_fullscreen {
        app.overlay_fullscreen = fullscreen;
        app.overlay_since = now;
    }

    // Dragging the toolbar: follow the global cursor (egui's own deltas
    // jitter, since the window moves under the pointer).
    if let Some(grab) = app.toolbar_drag {
        app.settings.toolbar_x = toolbar_frac(&frame, cursor.0 - grab);
    }
    let rect_of = |p: egui::Pos2, size: egui::Vec2| tablex_render::Rect {
        x: p.x,
        y: p.y,
        w: size.x,
        h: size.y,
    };
    // The toolbar hangs from the very top; the pills sit in the bottom
    // corners of the screen the mouse is on.
    let top = pos2(toolbar_left(&frame, app.settings.toolbar_x), frame.y);
    let top_rect = rect_of(top, TOOLBAR);
    let bottom_viewer = viewer;
    let bframe = frame;
    let audio = pos2(bframe.x + EDGE, bframe.y + bframe.h - AUDIO.y - EDGE);
    let zoom = pos2(
        bframe.x + bframe.w - ZOOM.x - EDGE,
        bframe.y + bframe.h - ZOOM.y - EDGE,
    );
    let (audio_rect, zoom_rect) = (rect_of(audio, AUDIO), rect_of(zoom, ZOOM));

    // Hidden unless pinned, just started, hovered, or the mouse touches the
    // edge. Anything layered over the video keeps the compositor from
    // flipping it straight to the display (a frame of latency), so by
    // default nothing stays there.
    let keep = app.settings.toolbar_pinned || app.overlay_since.elapsed() < INTRO;
    let (cx, cy) = cursor;
    let reveal_top = cy >= frame.y
        && cy <= frame.y + REVEAL_EDGE
        && cx >= top_rect.x - REVEAL_SLACK
        && cx <= top_rect.x + top_rect.w + REVEAL_SLACK;
    let show_top = app.overlay_top.update(
        now,
        keep || app.toolbar_drag.is_some(),
        contains(&top_rect, HOVER_MARGIN, cursor),
        reveal_top,
    );
    let reveal_bottom = cx >= bframe.x
        && cx <= bframe.x + bframe.w
        && cy <= bframe.y + bframe.h
        && cy >= bframe.y + bframe.h - REVEAL_EDGE;
    let show_bottom = app.overlay_bottom.update(
        now,
        keep,
        contains(&audio_rect, HOVER_MARGIN, cursor) || contains(&zoom_rect, HOVER_MARGIN, cursor),
        reveal_bottom,
    );

    let controls = bottom_viewer.controls.clone();
    let stats = app.peer.stats.snapshot();
    let state = ToolbarState {
        since,
        stats,
        degraded: stats.degraded,
        remote_name: app
            .remote
            .as_ref()
            .map_or("remoto".to_string(), |r| r.0.name.clone()),
        rtt: app
            .peer
            .rtt_us
            .lock()
            .unwrap()
            .map_or("?".to_string(), |r| format!("{:.2} ms", r as f32 / 1000.0)),
        fullscreen,
        pinned: app.settings.toolbar_pinned,
        keyboard: app
            .remote_control
            .as_ref()
            .is_some_and(|rc| rc.keys_remote()),
        monitors: if app.extended_session {
            app.local_monitors.len()
        } else {
            0
        },
        // Also when one was left out for being off.
        only_one_monitor: app.extend_monitors.len() < app.local_monitors.len(),
        mic: app
            .remote
            .as_ref()
            .is_some_and(|r| r.0.os == tablex_proto::Os::MacOs)
            .then_some(app.mic_muted),
    };

    let mut actions = ToolbarActions::default();
    // A viewport not shown this frame is closed by egui.
    if show_top {
        app.overlay_rects.push(top_rect);
        let (id, builder) = floating("tablex-toolbar", top, TOOLBAR);
        super::floating::show_window(ctx, id, builder, |ui, _| {
            let rect = ui.max_rect();
            actions = toolbar_ui(ui, rect, &state, &mut app.input_enabled);
        });
    }
    if actions.drag_started {
        app.toolbar_drag = Some(cx - top.x);
    } else if app.toolbar_drag.is_some() && !actions.dragging {
        app.toolbar_drag = None;
        app.settings.save();
    }
    if actions.toggle_mic {
        app.toggle_mic();
    }
    if actions.toggle_pin {
        app.settings.toolbar_pinned = !app.settings.toolbar_pinned;
        app.settings.save();
    }
    if show_bottom {
        app.overlay_rects.push(audio_rect);
        app.overlay_rects.push(zoom_rect);
        let (id, builder) = floating("tablex-audio", audio, AUDIO);
        let mut audio_changed = false;
        super::floating::show_window(ctx, id, builder, |ui, _| {
            let rect = ui.max_rect();
            audio_changed = audio_ui(ui, rect, &mut app.settings.remote_audio);
        });
        if audio_changed {
            app.settings.save();
            app.send_audio();
        }
        let (id, builder) = floating("tablex-zoom", zoom, ZOOM);
        super::floating::show_window(ctx, id, builder, |ui, _| {
            let rect = ui.max_rect();
            zoom_ui(ui, rect, &controls);
        });
    }

    if actions.toggle_monitor {
        // The monitor this toolbar is on (the viewer's centre, in points).
        let (mx, my) = (frame.x + frame.w / 2.0, frame.y + frame.h / 2.0);
        let here = tablex_render::monitors()
            .into_iter()
            .find(|m| contains(&m.rect, 0.0, (mx, my)))
            .map(|m| m.id);
        let only = if state.only_one_monitor { None } else { here };
        if only.is_some() || state.only_one_monitor {
            app.choose_monitor(only);
            return;
        }
    }
    if actions.game {
        app.set_game_mode(true);
        return;
    }
    if actions.minimize {
        app.show_local(ctx);
        return;
    }
    if actions.toggle_fullscreen {
        for v in &app.viewers {
            v.window.set_fullscreen(!fullscreen);
        }
    }
    if actions.stop {
        app.end_control();
        return;
    }
    // A click on a toolbar focuses it; hand the focus back to the remote
    // screen once the click is over, so typing keeps going to the remote.
    let pressed = ctx.input(|i| i.pointer.any_down());
    if app.toolbar_drag.is_none() && !pressed && overlay_focused(ctx) {
        if let Some(v) = app.viewers.first() {
            v.window.focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_after_idle_and_comes_back_at_the_edge() {
        let t0 = Instant::now();
        let mut h = AutoHide::new(t0);
        assert!(h.update(t0, false, true, false));
        // Hovered keeps it.
        assert!(h.update(t0 + Duration::from_secs(10), false, true, false));
        let t1 = t0 + Duration::from_secs(10);
        assert!(h.update(t1 + Duration::from_secs(2), false, false, false));
        assert!(!h.update(t1 + Duration::from_secs(3), false, false, false));
        // Hidden: passing over where it was does not bring it back…
        assert!(!h.update(t1 + Duration::from_secs(4), false, true, false));
        // …touching the edge does, and hovering then keeps it.
        assert!(h.update(t1 + Duration::from_secs(5), false, false, true));
        assert!(h.update(t1 + Duration::from_secs(9), false, true, false));
        // Pinned never hides.
        assert!(h.update(t1 + Duration::from_secs(60), true, false, false));
    }

    #[test]
    fn toolbar_position_is_clamped_to_the_screen() {
        let f = tablex_render::Rect {
            x: 100.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
        };
        assert_eq!(toolbar_left(&f, 0.0), 100.0);
        assert_eq!(toolbar_left(&f, 1.0), 100.0 + 1920.0 - TOOLBAR.x);
        assert_eq!(toolbar_frac(&f, -500.0), 0.0);
        assert_eq!(toolbar_frac(&f, 5000.0), 1.0);
        let mid = toolbar_left(&f, 0.5);
        assert!((toolbar_frac(&f, mid) - 0.5).abs() < 1e-6);
    }
}
