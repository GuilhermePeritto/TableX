//! Reusable widgets drawn with egui's painter, so they look identical on
//! every OS.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    Ui, Vec2,
    epaint::{CubicBezierShape, RectShape},
    pos2, vec2,
};
use egui_phosphor::regular as ph;

use super::theme::{self, Gfx};

/// iOS-style switch.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(46.0, 26.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let off = if resp.hovered() {
        theme::BUTTON_HOVER
    } else {
        theme::BUTTON
    };
    let fill = lerp(off, theme::ACCENT, t);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(13), fill);
    if *on {
        p.rect_stroke(
            rect.expand(1.0),
            CornerRadius::same(14),
            Stroke::new(1.0, theme::ACCENT_LIGHT.gamma_multiply(0.35)),
            StrokeKind::Outside,
        );
    }
    let x = egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t);
    p.circle_filled(
        pos2(x, rect.center().y + 0.5),
        10.0,
        Color32::from_black_alpha(60),
    );
    p.circle_filled(pos2(x, rect.center().y), 10.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(18, 14))
}

/// Section header with an optional info tooltip.
pub fn section_title(ui: &mut Ui, title: &str, info: Option<&str>) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).font(theme::semibold(16.0)));
        if let Some(info) = info {
            ui.label(
                egui::RichText::new(ph::INFO)
                    .font(theme::icon(16.0))
                    .color(theme::MUTED),
            )
            .on_hover_text(info);
        }
    });
    ui.add_space(4.0);
}

/// Icon, title and description on the left, `control` on the right.
pub fn option_row(ui: &mut Ui, icon: &str, title: &str, desc: &str, control: impl FnOnce(&mut Ui)) {
    // Control first (right-aligned), so the text gets exactly the width left.
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        vec2(width, 54.0),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            ui.set_min_height(54.0);
            control(ui);
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_space(2.0);
                ui.add_sized(
                    [28.0, 28.0],
                    egui::Label::new(
                        egui::RichText::new(icon)
                            .font(theme::icon(24.0))
                            .color(theme::ACCENT_SOFT),
                    ),
                );
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(egui::RichText::new(title).font(theme::medium(14.5)));
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(desc)
                                .font(theme::regular(12.5))
                                .color(theme::MUTED),
                        )
                        .wrap(),
                    );
                });
            });
        },
    );
}

/// Filled accent button with a soft glow (the main call to action).
pub fn primary_button(
    ui: &mut Ui,
    gfx: &Gfx,
    icon: &str,
    text: &str,
    width: f32,
    height: f32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let p = ui.painter();
    let r = CornerRadius::same(12);
    let hovered = resp.hovered();
    for (i, a) in [(6.0, 0.06), (3.0, 0.12)] {
        p.rect_filled(
            rect.expand(i),
            CornerRadius::same(12 + i as u8),
            theme::ACCENT.gamma_multiply(if hovered { a * 1.6 } else { a }),
        );
    }
    let tint = if resp.is_pointer_button_down_on() {
        Color32::from_gray(225)
    } else {
        Color32::WHITE
    };
    p.add(RectShape::filled(rect, r, tint).with_texture(
        gfx.accent_h.id(),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
    ));
    p.rect_stroke(
        rect,
        r,
        Stroke::new(
            1.0,
            theme::ACCENT_LIGHT.gamma_multiply(if hovered { 0.9 } else { 0.55 }),
        ),
        StrokeKind::Inside,
    );
    centered_icon_text(p, rect, icon, text, theme::semibold(16.0), Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Dark rounded button.
pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    let font = theme::medium(14.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, theme::TEXT);
    let size = vec2(galley.size().x + 36.0, 40.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if resp.hovered() {
        theme::BUTTON_HOVER
    } else {
        theme::BUTTON
    };
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, theme::TEXT);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Red pill button ("Encerrar").
pub fn danger_button(ui: &mut Ui, icon: &str, text: &str) -> Response {
    let size = danger_size(ui, icon, text);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    danger_pill(ui, rect, icon, text)
}

const PILL_FONT: f32 = 14.0;
const PILL_GAP: f32 = 7.0;

/// Size of a [`danger_button`] with this label.
pub fn danger_size(ui: &Ui, icon: &str, text: &str) -> Vec2 {
    let p = ui.painter();
    let icon_w = p
        .layout_no_wrap(
            icon.to_string(),
            theme::icon(PILL_FONT + 2.0),
            Color32::WHITE,
        )
        .size()
        .x;
    let text_w = p
        .layout_no_wrap(text.to_string(), theme::medium(PILL_FONT), Color32::WHITE)
        .size()
        .x;
    vec2(icon_w + PILL_GAP + text_w + 32.0, 34.0)
}

/// Red pill in `rect`: icon and text centered as one group, each on the
/// vertical center (their fonts have different metrics).
pub fn danger_pill(ui: &mut Ui, rect: Rect, icon: &str, text: &str) -> Response {
    let resp = ui.interact(rect, ui.scope_id().with(("danger", text)), Sense::click());
    let fill = if resp.is_pointer_button_down_on() {
        theme::RED
    } else if resp.hovered() {
        theme::RED_HOVER
    } else {
        theme::RED
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same((rect.height() / 2.0) as u8), fill);
    let icon_g = p.layout_no_wrap(
        icon.to_string(),
        theme::icon(PILL_FONT + 2.0),
        Color32::WHITE,
    );
    let text_g = p.layout_no_wrap(text.to_string(), theme::medium(PILL_FONT), Color32::WHITE);
    let total = icon_g.size().x + PILL_GAP + text_g.size().x;
    let x = rect.center().x - total / 2.0;
    let cy = rect.center().y;
    let icon_w = icon_g.size().x;
    p.galley(pos2(x, cy - icon_g.size().y / 2.0), icon_g, Color32::WHITE);
    p.galley(
        pos2(x + icon_w + PILL_GAP, cy - text_g.size().y / 2.0),
        text_g,
        Color32::WHITE,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Round icon-only button.
pub fn icon_button(ui: &mut Ui, icon: &str, size: f32, active: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let p = ui.painter();
    if active {
        p.circle_filled(
            rect.center(),
            size / 2.0,
            theme::ACCENT.gamma_multiply(0.35),
        );
    } else if resp.hovered() {
        p.circle_filled(rect.center(), size / 2.0, theme::BUTTON_HOVER);
    }
    let color = if active {
        theme::ACCENT_SOFT
    } else {
        theme::TEXT
    };
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        theme::icon(size * 0.55),
        color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn centered_icon_text(
    p: &egui::Painter,
    rect: Rect,
    icon: &str,
    text: &str,
    font: egui::FontId,
    color: Color32,
) {
    let icon_g = p.layout_no_wrap(icon.to_string(), theme::icon(font.size * 1.15), color);
    let text_g = p.layout_no_wrap(text.to_string(), font, color);
    let gap = if icon.is_empty() { 0.0 } else { 12.0 };
    let total = icon_g.size().x + gap + text_g.size().x;
    let x = rect.center().x - total / 2.0;
    p.galley(
        pos2(x, rect.center().y - icon_g.size().y / 2.0),
        icon_g.clone(),
        color,
    );
    p.galley(
        pos2(
            x + icon_g.size().x + gap,
            rect.center().y - text_g.size().y / 2.0,
        ),
        text_g,
        color,
    );
}

/// Text field with a leading icon, in a rounded box.
pub fn text_input(
    ui: &mut Ui,
    icon: &str,
    value: &mut String,
    hint: &str,
    height: f32,
) -> Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let id = ui.scope_id().with(hint);
    let focused = ui.memory(|m| m.has_focus(id));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(12), theme::INPUT);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(
            1.0,
            if focused {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        ),
        StrokeKind::Inside,
    );
    ui.painter().text(
        pos2(rect.left() + 22.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        theme::icon(22.0),
        theme::MUTED,
    );
    let inner = Rect::from_min_max(
        pos2(rect.left() + 46.0, rect.center().y - 10.0),
        pos2(rect.right() - 12.0, rect.center().y + 10.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.add(
        egui::TextEdit::singleline(value)
            .id(id)
            .frame(egui::Frame::NONE)
            .hint_text(egui::RichText::new(hint).color(theme::FAINT))
            .font(theme::regular(14.0))
            .margin(egui::Margin::ZERO)
            .desired_width(inner.width()),
    )
}

/// Horizontal rule with a centred word ("ou").
pub fn divider_text(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let p = ui.painter();
    let g = p.layout_no_wrap(text.to_string(), theme::regular(13.0), theme::MUTED);
    let half = g.size().x / 2.0 + 14.0;
    let y = rect.center().y;
    let stroke = Stroke::new(1.0, theme::BORDER);
    p.line_segment(
        [pos2(rect.left(), y), pos2(rect.center().x - half, y)],
        stroke,
    );
    p.line_segment(
        [pos2(rect.center().x + half, y), pos2(rect.right(), y)],
        stroke,
    );
    p.galley(rect.center() - g.size() / 2.0, g, theme::MUTED);
}

pub fn status_dot(p: &egui::Painter, center: Pos2, color: Color32) {
    p.circle_filled(center, 8.0, color.gamma_multiply(0.18));
    p.circle_filled(center, 5.0, color);
}

// ------------------------------------------------------------ window chrome

pub enum ChromeAction {
    Close,
    Minimize,
    Zoom,
}

/// Close / minimise / zoom buttons, drawn the same way on every OS.
pub fn traffic_lights(ui: &mut Ui, origin: Pos2) -> Option<ChromeAction> {
    let mut action = None;
    let group = Rect::from_min_size(origin - vec2(4.0, 4.0), vec2(70.0, 22.0));
    let group_hovered = ui.rect_contains_pointer(group);
    let items = [
        (theme::TRAFFIC_RED, ph::X, ChromeAction::Close),
        (theme::TRAFFIC_YELLOW, ph::MINUS, ChromeAction::Minimize),
        (theme::TRAFFIC_GREEN, ph::CORNERS_OUT, ChromeAction::Zoom),
    ];
    for (i, (color, glyph, act)) in items.into_iter().enumerate() {
        let center = origin + vec2(7.0 + i as f32 * 22.0, 7.0);
        let rect = Rect::from_center_size(center, Vec2::splat(14.0));
        let resp = ui.interact(rect, ui.scope_id().with(("traffic", i)), Sense::click());
        let p = ui.painter();
        p.circle_filled(center, 7.0, color);
        p.circle_stroke(center, 7.0, Stroke::new(0.5, Color32::from_black_alpha(50)));
        if group_hovered {
            p.text(
                center,
                Align2::CENTER_CENTER,
                glyph,
                theme::icon(9.0),
                Color32::from_black_alpha(150),
            );
        }
        if resp.clicked() {
            action = Some(act);
        }
    }
    action
}

/// Makes `rect` drag the window (custom title bar).
pub fn drag_area(ui: &mut Ui, rect: Rect) {
    let resp = ui.interact(
        rect,
        ui.scope_id().with("drag-area"),
        Sense::click_and_drag(),
    );
    if resp.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if resp.double_clicked() {
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
}

/// Resize handles on the edges of a borderless window.
pub fn resize_edges(ctx: &egui::Context, rect: Rect) {
    use egui::{CursorIcon, ResizeDirection as D};
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let m = 6.0;
    let (l, r) = (pos.x < rect.left() + m, pos.x > rect.right() - m);
    let (t, b) = (pos.y < rect.top() + m, pos.y > rect.bottom() - m);
    let dir = match (l, r, t, b) {
        (true, _, true, _) => Some((D::NorthWest, CursorIcon::ResizeNorthWest)),
        (_, true, true, _) => Some((D::NorthEast, CursorIcon::ResizeNorthEast)),
        (true, _, _, true) => Some((D::SouthWest, CursorIcon::ResizeSouthWest)),
        (_, true, _, true) => Some((D::SouthEast, CursorIcon::ResizeSouthEast)),
        (true, ..) => Some((D::West, CursorIcon::ResizeWest)),
        (_, true, ..) => Some((D::East, CursorIcon::ResizeEast)),
        (_, _, true, _) => Some((D::North, CursorIcon::ResizeNorth)),
        (.., true) => Some((D::South, CursorIcon::ResizeSouth)),
        _ => None,
    };
    if let Some((dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }
}

// ------------------------------------------------------------ illustrations

fn textured(p: &egui::Painter, rect: Rect, r: CornerRadius, tex: egui::TextureId, uv: Rect) {
    p.add(RectShape::filled(rect, r, Color32::WHITE).with_texture(tex, uv));
}

fn full_uv() -> Rect {
    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
}

/// Laptop ‹·›  desktop, linked by a dotted line (the "connect" panel art).
pub fn devices_illustration(p: &egui::Painter, rect: Rect, gfx: &Gfx) {
    let c = rect.center();
    let frame = Color32::from_rgb(0x8E, 0x7C, 0xC9);
    // Laptop (left).
    let screen = Rect::from_min_size(pos2(rect.left() + 6.0, c.y - 30.0), vec2(108.0, 66.0));
    p.rect_filled(
        screen.expand(3.0),
        CornerRadius::same(6),
        Color32::from_rgb(0x2B, 0x26, 0x45),
    );
    textured(p, screen, CornerRadius::same(4), gfx.screen.id(), full_uv());
    p.rect_stroke(
        screen.expand(3.0),
        CornerRadius::same(6),
        Stroke::new(1.0, frame.gamma_multiply(0.6)),
        StrokeKind::Inside,
    );
    let base = Rect::from_min_max(
        pos2(screen.left() - 12.0, screen.bottom() + 3.0),
        pos2(screen.right() + 12.0, screen.bottom() + 9.0),
    );
    p.rect_filled(
        base,
        CornerRadius {
            nw: 1,
            ne: 1,
            sw: 5,
            se: 5,
        },
        frame,
    );
    // Desktop monitor (right).
    let mon = Rect::from_min_size(pos2(rect.right() - 128.0, c.y - 52.0), vec2(122.0, 78.0));
    p.rect_filled(
        mon.expand(4.0),
        CornerRadius::same(7),
        Color32::from_rgb(0x9C, 0x8A, 0xE0),
    );
    textured(
        p,
        mon,
        CornerRadius::same(4),
        gfx.screen.id(),
        Rect::from_min_max(pos2(0.2, 0.0), pos2(1.0, 1.0)),
    );
    let chin = Rect::from_min_max(
        pos2(mon.left() - 4.0, mon.bottom() + 4.0),
        pos2(mon.right() + 4.0, mon.bottom() + 12.0),
    );
    p.rect_filled(
        chin,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: 7,
            se: 7,
        },
        Color32::from_rgb(0xB5, 0xA4, 0xF0),
    );
    let neck = Rect::from_center_size(pos2(mon.center().x, chin.bottom() + 8.0), vec2(16.0, 16.0));
    p.rect_filled(
        neck,
        CornerRadius::ZERO,
        Color32::from_rgb(0x8A, 0x78, 0xCC),
    );
    let foot = Rect::from_center_size(pos2(mon.center().x, neck.bottom() + 2.0), vec2(46.0, 5.0));
    p.rect_filled(
        foot,
        CornerRadius::same(3),
        Color32::from_rgb(0xB5, 0xA4, 0xF0),
    );
    // Link.
    let hub = pos2(c.x + 4.0, c.y - 4.0);
    for x in [
        screen.right() + 10.0,
        screen.right() + 20.0,
        mon.left() - 22.0,
        mon.left() - 12.0,
    ] {
        p.circle_filled(pos2(x, hub.y), 2.0, theme::ACCENT_SOFT.gamma_multiply(0.7));
    }
    p.circle_filled(hub, 22.0, theme::ACCENT.gamma_multiply(0.25));
    p.circle_stroke(hub, 20.0, Stroke::new(2.0, theme::ACCENT_LIGHT));
    p.text(
        hub,
        Align2::CENTER_CENTER,
        ph::CODE,
        theme::icon(20.0),
        theme::TEXT,
    );
}

/// Monitor icon with a check badge (hero card).
pub fn monitor_badge(p: &egui::Painter, center: Pos2, ok: bool) {
    p.circle_filled(center, 40.0, theme::ACCENT.gamma_multiply(0.10));
    p.text(
        center,
        Align2::CENTER_CENTER,
        ph::MONITOR,
        theme::icon(64.0),
        theme::ACCENT_LIGHT,
    );
    let badge = center + vec2(26.0, 18.0);
    let (fill, glyph) = if ok {
        (theme::ACCENT_LIGHT, ph::CHECK)
    } else {
        (theme::FAINT, ph::MINUS)
    };
    p.circle_filled(badge, 13.0, theme::CARD);
    p.circle_filled(badge, 11.0, fill);
    p.text(
        badge,
        Align2::CENTER_CENTER,
        glyph,
        theme::icon(13.0),
        theme::BG,
    );
}

/// App logo: monitor with a cursor.
pub fn logo(p: &egui::Painter, center: Pos2, size: f32) {
    p.text(
        center,
        Align2::CENTER_CENTER,
        ph::MONITOR,
        theme::icon(size),
        theme::ACCENT_LIGHT,
    );
    let c = center + vec2(size * 0.28, size * 0.16);
    p.circle_filled(c, size * 0.2, theme::SIDEBAR_TOP);
    p.text(
        c,
        Align2::CENTER_CENTER,
        ph::CURSOR_CLICK,
        theme::icon(size * 0.38),
        theme::ACCENT_SOFT,
    );
}

/// Abstract artwork card (sharing preview).
pub fn art_panel(p: &egui::Painter, rect: Rect, gfx: &Gfx) {
    textured(p, rect, CornerRadius::same(14), gfx.art.id(), full_uv());
    p.rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(1.0, theme::ACCENT_LIGHT.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
}

/// Glowing curves at the bottom of the sidebar.
pub fn sidebar_waves(p: &egui::Painter, rect: Rect) {
    let b = rect.bottom();
    let l = rect.left();
    let w = rect.width();
    let curves = [
        (b - 10.0, b - 160.0, 0.55, 2.5),
        (b + 10.0, b - 120.0, 0.35, 1.5),
        (b + 30.0, b - 80.0, 0.25, 1.0),
    ];
    for (start, ctrl, alpha, width) in curves {
        let pts = [
            pos2(l - 10.0, start),
            pos2(l + w * 0.35, ctrl),
            pos2(l + w * 0.75, ctrl + 70.0),
            pos2(l + w + 10.0, b - 40.0),
        ];
        for (extra, a) in [(8.0, 0.05), (4.0, 0.12), (0.0, 1.0)] {
            let color = theme::ACCENT_LIGHT.gamma_multiply(alpha * a);
            p.add(Shape::CubicBezier(CubicBezierShape::from_points_stroke(
                pts,
                false,
                Color32::TRANSPARENT,
                Stroke::new(width + extra, color),
            )));
        }
    }
}
