//! Compact session windows: while this machine is being controlled
//! (reference image 3), and while it controls another one.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, pos2, vec2,
};
use egui_phosphor::regular as ph;

use super::widgets::{self, toggle};
use super::{App, Mode, SharingInfo, chrome_action, format_duration, theme};
use crate::peer::Command;

pub fn show(app: &mut App, ui: &mut Ui, rect: Rect) {
    let Some(SharingInfo { since, with }) = &app.sharing else {
        return;
    };
    let (since, with) = (*since, with.clone());
    let p = ui.painter().clone();
    let body = chrome(app, ui, rect, "Compartilhamento de Tela", ph::SCREENCAST);
    let split = body.left() + body.width() * 0.60;
    p.line_segment(
        [pos2(split, body.top()), pos2(split, body.bottom())],
        Stroke::new(1.0, theme::BORDER),
    );

    // Left: preview art + toggles.
    let left = Rect::from_min_max(
        body.min + vec2(36.0, 30.0),
        pos2(split - 36.0, body.bottom() - 30.0),
    );
    let art = Rect::from_min_max(left.min, pos2(left.right(), left.bottom() - 74.0));
    widgets::art_panel(&p, art, &app.gfx);
    let c = art.center() - vec2(0.0, 22.0);
    p.text(
        c,
        Align2::CENTER_CENTER,
        ph::SCREENCAST,
        theme::icon(76.0),
        Color32::from_rgb(0xE4, 0xDB, 0xFF),
    );
    p.text(
        art.center() + vec2(0.0, 44.0),
        Align2::CENTER_CENTER,
        format!("Sua tela está sendo compartilhada com {with}."),
        theme::regular(15.0),
        Color32::from_rgb(0xE4, 0xDB, 0xFF),
    );

    let bar_rect = Rect::from_min_max(pos2(left.left(), art.bottom() + 16.0), left.max);
    p.rect_filled(bar_rect, CornerRadius::same(12), theme::CARD);
    let mut toggles = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bar_rect.shrink2(vec2(16.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    toggles.spacing_mut().item_spacing.x = 8.0;
    let mut changed = false;
    changed |= toggle(&mut toggles, &mut app.settings.share_audio)
        .on_hover_text("Áudio do sistema (em breve)")
        .changed();
    toggles.label(RichText::new(ph::SPEAKER_HIGH).font(theme::icon(20.0)));
    toggles.label(RichText::new("Compartilhar áudio").font(theme::medium(13.5)));
    toggles.add_space(4.0);
    let (sep, _) = toggles.allocate_exact_size(vec2(1.0, 30.0), Sense::hover());
    toggles
        .painter()
        .rect_filled(sep, CornerRadius::ZERO, theme::BORDER);
    toggles.add_space(4.0);
    changed |= toggle(&mut toggles, &mut app.settings.allow_control).changed();
    toggles.label(RichText::new(ph::CURSOR).font(theme::icon(20.0)));
    toggles.label(RichText::new("Permitir controle").font(theme::medium(13.5)));
    if changed {
        app.settings_changed();
    }

    // Right: status, stop button, timer.
    let right = Rect::from_min_max(
        pos2(split + 36.0, body.top() + 30.0),
        pos2(body.right() - 36.0, body.bottom() - 30.0),
    );
    let pill = Rect::from_min_size(right.min, vec2(right.width(), 56.0));
    p.rect_filled(pill, CornerRadius::same(12), theme::CARD);
    widgets::status_dot(&p, pos2(pill.left() + 26.0, pill.center().y), theme::GREEN);
    p.text(
        pos2(pill.left() + 48.0, pill.center().y),
        Align2::LEFT_CENTER,
        "Conexão segura",
        theme::medium(15.0),
        theme::TEXT,
    );
    p.text(
        pos2(pill.right() - 26.0, pill.center().y),
        Align2::CENTER_CENTER,
        ph::LOCK_SIMPLE,
        theme::icon(20.0),
        theme::MUTED,
    );

    let mut col = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
        pos2(right.left(), pill.bottom() + 26.0),
        right.max,
    )));
    let w = col.available_width();
    if stop_button(&mut col, w, "Parar compartilhamento").clicked() {
        app.send(Command::StopSharing);
    }
    col.add_space(26.0);
    let (line, _) = col.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    col.painter()
        .rect_filled(line, CornerRadius::ZERO, theme::BORDER);
    col.add_space(22.0);
    col.vertical_centered(|ui| {
        ui.label(
            RichText::new(format!("{}  Duração da sessão", ph::CLOCK))
                .font(theme::regular(14.5))
                .color(theme::MUTED),
        );
        ui.label(RichText::new(format_duration(since.elapsed())).font(theme::semibold(36.0)));
    });
}

/// Title bar (drag area, traffic lights, title, settings/help) → body rect.
fn chrome(app: &mut App, ui: &mut Ui, rect: Rect, title_text: &str, icon: &str) -> Rect {
    let p = ui.painter().clone();

    // Title bar.
    let bar = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 64.0));
    widgets::drag_area(ui, bar);
    let action = widgets::traffic_lights(ui, rect.min + vec2(22.0, 25.0));
    chrome_action(ui.ctx(), action);
    let title = p.layout_no_wrap(title_text.into(), theme::medium(16.0), theme::TEXT);
    let icon_w = 34.0;
    let x0 = bar.center().x - (title.size().x + icon_w) / 2.0;
    p.text(
        pos2(x0 + 12.0, bar.center().y),
        Align2::CENTER_CENTER,
        icon,
        theme::icon(24.0),
        theme::TEXT,
    );
    p.galley(
        pos2(x0 + icon_w, bar.center().y - title.size().y / 2.0),
        title,
        theme::TEXT,
    );
    let mut header = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                pos2(bar.right() - 110.0, bar.top() + 12.0),
                pos2(bar.right() - 18.0, bar.bottom() - 12.0),
            ))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    if widgets::icon_button(&mut header, ph::QUESTION, 38.0, false)
        .on_hover_text("Ajuda")
        .clicked()
    {
        app.page = super::Page::About;
        app.show_settings_while_sharing = true;
    }
    if widgets::icon_button(&mut header, ph::GEAR_SIX, 38.0, false)
        .on_hover_text("Configurações")
        .clicked()
    {
        app.page = super::Page::General;
        app.show_settings_while_sharing = true;
    }
    p.line_segment(
        [
            pos2(rect.left(), bar.bottom()),
            pos2(rect.right(), bar.bottom()),
        ],
        Stroke::new(1.0, theme::BORDER),
    );

    Rect::from_min_max(pos2(rect.left(), bar.bottom()), rect.max)
}

/// Outlined, glowing stop button.
fn stop_button(ui: &mut Ui, width: f32, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 58.0), Sense::click());
    let p = ui.painter();
    let hovered = resp.hovered();
    for (grow, a) in [(6.0, 0.06), (3.0, 0.12)] {
        p.rect_filled(
            rect.expand(grow),
            CornerRadius::same(14 + grow as u8),
            theme::ACCENT.gamma_multiply(if hovered { a * 1.6 } else { a }),
        );
    }
    p.rect_filled(
        rect,
        CornerRadius::same(14),
        theme::ACCENT_DARK.gamma_multiply(if hovered { 0.75 } else { 0.55 }),
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.5, theme::ACCENT_LIGHT),
        egui::StrokeKind::Inside,
    );
    let text = p.layout_no_wrap(label.into(), theme::semibold(16.0), Color32::WHITE);
    let x = rect.center().x - (18.0 + 14.0 + text.size().x) / 2.0;
    let sq = egui::Rect::from_min_size(pos2(x, rect.center().y - 9.0), vec2(18.0, 18.0));
    p.rect_filled(sq, CornerRadius::same(3), Color32::WHITE);
    p.galley(
        pos2(sq.right() + 14.0, rect.center().y - text.size().y / 2.0),
        text,
        Color32::WHITE,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Session window while this machine controls another one. The remote
/// screen is in its own (usually full-screen) window; this keeps TableX
/// itself showing what is going on and how to get back.
pub fn show_controlling(app: &mut App, ui: &mut Ui, rect: Rect) {
    let Mode::Controlling { since } = app.mode else {
        return;
    };
    let remote = app
        .remote
        .as_ref()
        .map_or("o dispositivo remoto".to_string(), |r| r.0.name.clone());
    let p = ui.painter().clone();
    let body = chrome(app, ui, rect, "Acesso Remoto", ph::MONITOR_PLAY);
    let split = body.left() + body.width() * 0.60;
    p.line_segment(
        [pos2(split, body.top()), pos2(split, body.bottom())],
        Stroke::new(1.0, theme::BORDER),
    );

    // Left: art + what is happening + toggles.
    let left = Rect::from_min_max(
        body.min + vec2(36.0, 30.0),
        pos2(split - 36.0, body.bottom() - 30.0),
    );
    let art = Rect::from_min_max(left.min, pos2(left.right(), left.bottom() - 74.0));
    widgets::art_panel(&p, art, &app.gfx);
    let light = Color32::from_rgb(0xE4, 0xDB, 0xFF);
    p.text(
        art.center() - vec2(0.0, 40.0),
        Align2::CENTER_CENTER,
        ph::MONITOR_PLAY,
        theme::icon(68.0),
        light,
    );
    p.text(
        art.center() + vec2(0.0, 18.0),
        Align2::CENTER_CENTER,
        format!("Você está controlando {remote}."),
        theme::regular(15.0),
        light,
    );
    let hint = match &app.notice {
        Some(n) => n.clone(),
        None => format!(
            "{} alterna entre este computador e o remoto.",
            super::main_view::HOTKEY_LABEL
        ),
    };
    let galley = p.layout(
        hint,
        theme::regular(12.5),
        if app.notice.is_some() {
            theme::YELLOW
        } else {
            light.gamma_multiply(0.75)
        },
        art.width() - 48.0,
    );
    p.galley(
        pos2(
            art.center().x - galley.size().x / 2.0,
            art.center().y + 44.0,
        ),
        galley,
        light,
    );

    let bar_rect = Rect::from_min_max(pos2(left.left(), art.bottom() + 16.0), left.max);
    p.rect_filled(bar_rect, CornerRadius::same(12), theme::CARD);
    let mut toggles = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bar_rect.shrink2(vec2(16.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    toggles.spacing_mut().item_spacing.x = 8.0;
    toggle(&mut toggles, &mut app.input_enabled)
        .on_hover_text("Desligado: só visualizar a tela remota");
    toggles.label(RichText::new(ph::KEYBOARD).font(theme::icon(20.0)));
    toggles.label(RichText::new("Teclado e mouse").font(theme::medium(13.5)));
    toggles.add_space(4.0);
    let (sep, _) = toggles.allocate_exact_size(vec2(1.0, 30.0), Sense::hover());
    toggles
        .painter()
        .rect_filled(sep, CornerRadius::ZERO, theme::BORDER);
    toggles.add_space(4.0);
    if toggle(&mut toggles, &mut app.settings.sync_clipboard).changed() {
        app.settings_changed();
    }
    toggles.label(RichText::new(ph::CLIPBOARD_TEXT).font(theme::icon(20.0)));
    toggles.label(RichText::new("Área de transferência").font(theme::medium(13.5)));

    // Right: connection, actions, timer.
    let right = Rect::from_min_max(
        pos2(split + 36.0, body.top() + 30.0),
        pos2(body.right() - 36.0, body.bottom() - 30.0),
    );
    let pill = Rect::from_min_size(right.min, vec2(right.width(), 56.0));
    p.rect_filled(pill, CornerRadius::same(12), theme::CARD);
    let stats = app.peer.stats.snapshot();
    let waiting = stats.fps == 0.0;
    widgets::status_dot(
        &p,
        pos2(pill.left() + 26.0, pill.center().y),
        if waiting { theme::YELLOW } else { theme::GREEN },
    );
    p.text(
        pos2(pill.left() + 48.0, pill.center().y),
        Align2::LEFT_CENTER,
        if waiting {
            "Aguardando vídeo…".to_string()
        } else {
            format!("Conectado · {:.0} ms · {:.0} fps", stats.p50_ms, stats.fps)
        },
        theme::medium(15.0),
        theme::TEXT,
    );
    p.text(
        pos2(pill.right() - 26.0, pill.center().y),
        Align2::CENTER_CENTER,
        ph::LOCK_SIMPLE,
        theme::icon(20.0),
        theme::MUTED,
    );

    let mut col = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
        pos2(right.left(), pill.bottom() + 20.0),
        right.max,
    )));
    let w = col.available_width();
    if widgets::primary_button(
        &mut col,
        &app.gfx,
        ph::ARROW_SQUARE_OUT,
        "Mostrar tela remota",
        w,
        46.0,
    )
    .clicked()
    {
        app.show_remote();
    }
    col.add_space(14.0);
    if stop_button(&mut col, w, "Encerrar sessão").clicked() {
        app.send(Command::StopControl);
    }
    col.add_space(18.0);
    col.vertical_centered(|ui| {
        ui.label(
            RichText::new(format!("{}  Duração da sessão", ph::CLOCK))
                .font(theme::regular(14.5))
                .color(theme::MUTED),
        );
        ui.label(RichText::new(format_duration(since.elapsed())).font(theme::semibold(32.0)));
    });
}
