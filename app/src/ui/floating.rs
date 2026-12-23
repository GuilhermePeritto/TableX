//! Small always-on-top windows outside the main window: the access request
//! (seen even when TableX is behind other apps or minimised), the offer to
//! install the "TableX" microphone, and the badge that tells the person at
//! this machine it is being controlled.

use std::time::Instant;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, RichText, Stroke, Ui, ViewportBuilder, ViewportId,
    pos2, vec2,
};
use egui_phosphor::regular as ph;

use super::theme::{self, Gfx};
use super::{format_duration, widgets};

const REQUEST: egui::Vec2 = egui::Vec2::new(460.0, 360.0);
const REQUEST_TITLE: &str = "TableX — Pedido de acesso";
const BADGE_TITLE: &str = "TableX — Sessão ativa";
const TOAST_TITLE: &str = "TableX — Aviso";
const MIC_OFFER: egui::Vec2 = egui::Vec2::new(460.0, 250.0);
const MIC_OFFER_TITLE: &str = "TableX — Microfone";
pub const BADGE: egui::Vec2 = egui::Vec2::new(440.0, 52.0);

fn builder(title: &str, pos: egui::Pos2, size: egui::Vec2) -> ViewportBuilder {
    ViewportBuilder::default()
        .with_active(false)
        .with_title(title)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_position(pos)
        .with_inner_size(size)
}

/// Shows a floating window. On Windows a new window would be on screen, black
/// and empty, until its first frame is drawn: it flashed like a terminal every
/// time a toolbar or notice came up. There it is created hidden and shown once
/// drawn. (Not on macOS: showing a hidden window takes the keyboard focus.)
pub fn show_window<T>(
    ctx: &egui::Context,
    id: ViewportId,
    builder: ViewportBuilder,
    content: impl FnMut(&mut Ui, egui::ViewportClass) -> T,
) -> T {
    let builder = if cfg!(target_os = "windows") {
        hidden_until_drawn(ctx, id, builder)
    } else {
        builder
    };
    ctx.show_viewport_immediate(id, builder, content)
}

fn hidden_until_drawn(
    ctx: &egui::Context,
    id: ViewportId,
    builder: ViewportBuilder,
) -> ViewportBuilder {
    // Listed: the window exists, so a previous frame drew it.
    let drawn = ctx.input(|i| i.raw.viewports.contains_key(&id));
    if !drawn {
        ctx.request_repaint();
    }
    builder.with_visible(drawn)
}

/// Size of the screen the main window is on (primary screen fallback).
fn screen(ctx: &egui::Context) -> egui::Vec2 {
    ctx.input(|i| i.viewport().monitor_size)
        .filter(|s| s.x > 0.0)
        .unwrap_or(vec2(1440.0, 900.0))
}

fn card(ui: &mut Ui, rect: Rect) {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(18), theme::BG);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(18),
        Stroke::new(1.0, theme::WINDOW_BORDER),
        egui::StrokeKind::Inside,
    );
}

/// "X wants to control this device": returns the answer once clicked.
/// `since`: when the request arrived (the window grabs the focus at first,
/// even with TableX behind other apps).
pub fn request_window(
    ctx: &egui::Context,
    gfx: &Gfx,
    from: &str,
    code: &str,
    since: Instant,
) -> Option<bool> {
    let pos = ((screen(ctx) - REQUEST) / 2.0).to_pos2();
    let id = ViewportId::from_hash_of("tablex-request");
    let mut answer = None;
    // In front of everything (other apps, full-screen Spaces), focused,
    // for the first seconds; then it stays on top without stealing focus.
    let fresh = since.elapsed() < std::time::Duration::from_millis(2500);
    if fresh && !ctx.input_for(id, |i| i.focused) {
        tablex_render::raise_window(REQUEST_TITLE, true);
        ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
        ctx.send_viewport_cmd_to(
            id,
            egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Critical),
        );
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    } else {
        tablex_render::raise_window(REQUEST_TITLE, false);
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }
    show_window(
        ctx,
        id,
        builder(REQUEST_TITLE, pos, REQUEST).with_active(true),
        |ui, _| {
            let rect = ui.max_rect();
            card(ui, rect);
            widgets::drag_area(ui, Rect::from_min_size(rect.min, vec2(rect.width(), 48.0)));
            let mut col = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect.shrink2(vec2(30.0, 26.0)))
                    .layout(egui::Layout::top_down(egui::Align::Center)),
            );
            let ui = &mut col;
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(
                RichText::new(ph::SHIELD_CHECK)
                    .font(theme::icon(40.0))
                    .color(theme::ACCENT_SOFT),
            );
            ui.label(RichText::new("Pedido de acesso").font(theme::semibold(21.0)));
            ui.label(
                RichText::new(format!("“{from}” quer ver e controlar este dispositivo."))
                    .font(theme::regular(14.5))
                    .color(theme::MUTED),
            );
            ui.add_space(6.0);
            // The name is self-declared; the code is proven by TLS.
            ui.label(
                RichText::new(format!("Código do dispositivo: {code}"))
                    .font(theme::medium(14.5))
                    .color(theme::TEXT),
            );
            ui.label(
                RichText::new("Confira com o código na tela Segurança da outra máquina.")
                    .font(theme::regular(12.5))
                    .color(theme::MUTED),
            );
            ui.add_space(8.0);
            for (icon, text) in [
                (ph::MONITOR, "Ver sua tela"),
                (ph::KEYBOARD, "Usar teclado e mouse"),
                (ph::CLIPBOARD_TEXT, "Sincronizar a área de transferência"),
            ] {
                ui.label(
                    RichText::new(format!("{icon}  {text}"))
                        .font(theme::regular(13.5))
                        .color(theme::TEXT),
                );
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let w = 150.0 * 2.0 + 12.0;
                ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                let (decline, _) = ui.allocate_exact_size(vec2(150.0, 42.0), egui::Sense::hover());
                let mut d = ui.new_child(egui::UiBuilder::new().max_rect(decline));
                if widgets::secondary_button(&mut d, "Recusar").clicked()
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    answer = Some(false);
                }
                ui.add_space(12.0);
                if widgets::primary_button(ui, gfx, ph::CHECK, "Permitir", 150.0, 42.0).clicked() {
                    answer = Some(true);
                }
            });
        },
    );
    answer
}

/// "Install the TableX microphone?" while a Windows PC controls this Mac:
/// `Some(true)` for [Instalar], `Some(false)` for [Agora não].
pub fn mic_offer_window(ctx: &egui::Context, gfx: &Gfx) -> Option<bool> {
    let pos = ((screen(ctx) - MIC_OFFER) / 2.0).to_pos2();
    let mut answer = None;
    show_window(
        ctx,
        ViewportId::from_hash_of("tablex-mic-offer"),
        builder(MIC_OFFER_TITLE, pos, MIC_OFFER),
        |ui, _| {
            let rect = ui.max_rect();
            card(ui, rect);
            widgets::drag_area(ui, Rect::from_min_size(rect.min, vec2(rect.width(), 48.0)));
            let mut col = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect.shrink2(vec2(30.0, 26.0)))
                    .layout(egui::Layout::top_down(egui::Align::Center)),
            );
            let ui = &mut col;
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(
                RichText::new(ph::MICROPHONE)
                    .font(theme::icon(40.0))
                    .color(theme::ACCENT_SOFT),
            );
            ui.label(RichText::new("Microfone TableX").font(theme::semibold(21.0)));
            ui.label(
                RichText::new(
                    "Instalar o microfone TableX para usar o microfone de quem controla?",
                )
                .font(theme::regular(14.5))
                .color(theme::MUTED),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let w = 150.0 * 2.0 + 12.0;
                ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                let (later, _) = ui.allocate_exact_size(vec2(150.0, 42.0), egui::Sense::hover());
                let mut l = ui.new_child(egui::UiBuilder::new().max_rect(later));
                if widgets::secondary_button(&mut l, "Agora não").clicked() {
                    answer = Some(false);
                }
                ui.add_space(12.0);
                if widgets::primary_button(ui, gfx, ph::DOWNLOAD_SIMPLE, "Instalar", 150.0, 42.0)
                    .clicked()
                {
                    answer = Some(true);
                }
            });
        },
    );
    tablex_render::raise_window(MIC_OFFER_TITLE, false);
    ctx.request_repaint_after(std::time::Duration::from_millis(500));
    answer
}

/// Shown on this machine while someone controls it. Returns true when
/// "Encerrar" is clicked.
pub fn sharing_badge(ctx: &egui::Context, with: &str, since: Instant) -> bool {
    let s = screen(ctx);
    // Bottom-right, above the Windows taskbar / macOS Dock area.
    let pos = pos2(s.x - BADGE.x - 24.0, s.y - BADGE.y - 96.0);
    let mut stop = false;
    show_window(
        ctx,
        ViewportId::from_hash_of("tablex-badge"),
        builder(BADGE_TITLE, pos, BADGE),
        |ui, _| {
            if badge_ui(ui, with, since) {
                stop = true;
            }
        },
    );
    tablex_render::raise_window(BADGE_TITLE, false);
    ctx.request_repaint_after(std::time::Duration::from_secs(1));
    stop
}

/// Content of the sharing badge (also used by the UI snapshots).
pub fn badge_ui(ui: &mut Ui, with: &str, since: Instant) -> bool {
    let mut stop = false;
    let rect = ui.max_rect();
    let r = CornerRadius::same((rect.height() / 2.0) as u8);
    ui.painter()
        .rect_filled(rect, r, Color32::from_rgba_premultiplied(20, 17, 36, 240));
    ui.painter().rect_stroke(
        rect,
        r,
        Stroke::new(1.0, theme::WINDOW_BORDER),
        egui::StrokeKind::Inside,
    );
    let cy = rect.center().y;
    // Button: right-aligned, vertically centered.
    let size = widgets::danger_size(ui, ph::X, "Encerrar");
    let button = Rect::from_center_size(pos2(rect.right() - 10.0 - size.x / 2.0, cy), size);
    if widgets::danger_pill(ui, button, ph::X, "Encerrar").clicked() {
        stop = true;
    }
    let p = ui.painter();
    widgets::status_dot(p, pos2(rect.left() + 26.0, cy), theme::GREEN);
    // Text: between the dot and the button, elided if it is too long.
    let left = rect.left() + 44.0;
    let max_w = button.left() - 14.0 - left;
    let mut job = egui::text::LayoutJob::simple_singleline(
        format!(
            "{with} está controlando · {}",
            format_duration(since.elapsed())
        ),
        theme::medium(14.0),
        theme::TEXT,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = p.layout_job(job);
    p.galley(pos2(left, cy - galley.size().y / 2.0), galley, theme::TEXT);
    stop
}

/// Short message in the bottom-right corner (session ended by the other
/// side, connection lost). Returns true when dismissed.
pub fn toast(ctx: &egui::Context, text: &str) -> bool {
    let s = screen(ctx);
    let size = vec2(BADGE.x, BADGE.y);
    let pos = pos2(s.x - size.x - 24.0, s.y - size.y - 96.0 - BADGE.y - 12.0);
    let mut close = false;
    show_window(
        ctx,
        ViewportId::from_hash_of("tablex-toast"),
        builder(TOAST_TITLE, pos, size),
        |ui, _| {
            let rect = ui.max_rect();
            let r = CornerRadius::same((rect.height() / 2.0) as u8);
            ui.painter()
                .rect_filled(rect, r, Color32::from_rgba_premultiplied(20, 17, 36, 240));
            ui.painter().rect_stroke(
                rect,
                r,
                Stroke::new(1.0, theme::WINDOW_BORDER),
                egui::StrokeKind::Inside,
            );
            let p = ui.painter();
            p.text(
                pos2(rect.left() + 26.0, rect.center().y),
                Align2::CENTER_CENTER,
                ph::INFO,
                theme::icon(20.0),
                theme::ACCENT_SOFT,
            );
            p.text(
                pos2(rect.left() + 46.0, rect.center().y),
                Align2::LEFT_CENTER,
                text,
                theme::medium(13.5),
                theme::TEXT,
            );
            let x = Rect::from_center_size(
                pos2(rect.right() - 28.0, rect.center().y),
                vec2(32.0, 32.0),
            );
            let mut b = ui.new_child(egui::UiBuilder::new().max_rect(x));
            if widgets::icon_button(&mut b, ph::X, 32.0, false).clicked() {
                close = true;
            }
        },
    );
    tablex_render::raise_window(TOAST_TITLE, false);
    ctx.request_repaint_after(std::time::Duration::from_millis(500));
    close
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_window_is_shown_only_after_its_first_frame() {
        let id = ViewportId::from_hash_of("w");
        let visible = |exists: bool| {
            let ctx = egui::Context::default();
            let mut input = egui::RawInput::default();
            if exists {
                input.viewports.insert(id, Default::default());
            }
            let mut visible = None;
            let mut out = ctx.run_ui(input, |ui| {
                visible = hidden_until_drawn(ui.ctx(), id, ViewportBuilder::default()).visible;
            });
            out.textures_delta.clear(); // nothing is painted here
            visible
        };
        assert_eq!(visible(false), Some(false));
        assert_eq!(visible(true), Some(true));
    }
}
