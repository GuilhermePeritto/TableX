//! Colours, fonts and egui style. Everything is drawn by the app itself with
//! embedded fonts, so the UI is pixel-identical on macOS and Windows.

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke,
    TextureHandle, TextureOptions, Vec2,
};
use std::sync::Arc;

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const BG: Color32 = rgb(0x1B, 0x17, 0x2E);
pub const SIDEBAR_TOP: Color32 = rgb(0x25, 0x1C, 0x48);
pub const SIDEBAR_BOTTOM: Color32 = rgb(0x1A, 0x14, 0x34);
pub const CARD: Color32 = rgb(0x24, 0x1F, 0x3D);
pub const CARD_HOVER: Color32 = rgb(0x2B, 0x25, 0x48);
pub const BORDER: Color32 = rgb(0x34, 0x2D, 0x56);
pub const WINDOW_BORDER: Color32 = rgb(0x3D, 0x35, 0x66);
pub const INPUT: Color32 = rgb(0x1F, 0x1B, 0x37);
pub const BUTTON: Color32 = rgb(0x30, 0x2A, 0x52);
pub const BUTTON_HOVER: Color32 = rgb(0x3A, 0x33, 0x62);

pub const TEXT: Color32 = rgb(0xF3, 0xF1, 0xFF);
pub const MUTED: Color32 = rgb(0xA7, 0xA1, 0xC6);
pub const FAINT: Color32 = rgb(0x6E, 0x68, 0x90);

pub const ACCENT: Color32 = rgb(0x7C, 0x4D, 0xFF);
pub const ACCENT_DARK: Color32 = rgb(0x5E, 0x33, 0xE0);
pub const ACCENT_LIGHT: Color32 = rgb(0x9F, 0x7A, 0xFF);
pub const ACCENT_SOFT: Color32 = rgb(0xB9, 0xA2, 0xFF);

pub const RED: Color32 = rgb(0xE5, 0x48, 0x4D);
pub const RED_HOVER: Color32 = rgb(0xF0, 0x5A, 0x5F);
pub const GREEN: Color32 = rgb(0x34, 0xC7, 0x59);
pub const YELLOW: Color32 = rgb(0xFF, 0xBD, 0x2E);
pub const TRAFFIC_RED: Color32 = rgb(0xFF, 0x5F, 0x57);
pub const TRAFFIC_YELLOW: Color32 = rgb(0xFE, 0xBC, 0x2E);
pub const TRAFFIC_GREEN: Color32 = rgb(0x28, 0xC8, 0x40);

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn icon(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("phosphor".into()))
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add(
        &mut fonts,
        "Inter-Regular",
        include_bytes!("../../assets/fonts/Inter-Regular.ttf"),
    );
    add(
        &mut fonts,
        "Inter-Medium",
        include_bytes!("../../assets/fonts/Inter-Medium.ttf"),
    );
    add(
        &mut fonts,
        "Inter-SemiBold",
        include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"),
    );

    let defaults = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let family = |first: &str| {
        let mut v = vec![first.to_string()];
        v.extend(defaults.iter().cloned());
        v
    };
    fonts
        .families
        .insert(FontFamily::Proportional, family("Inter-Regular"));
    fonts
        .families
        .insert(FontFamily::Name("medium".into()), family("Inter-Medium"));
    fonts.families.insert(
        FontFamily::Name("semibold".into()),
        family("Inter-SemiBold"),
    );

    // Icons: a fallback for every text family plus their own family.
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // Inter also has glyphs in Phosphor's private-use range, so the icon
    // family must try Phosphor first.
    fonts
        .families
        .insert(FontFamily::Name("phosphor".into()), vec!["phosphor".into()]);
    for name in ["medium", "semibold"] {
        if let Some(list) = fonts.families.get_mut(&FontFamily::Name(name.into())) {
            list.insert(1, "phosphor".into());
        }
    }
    fonts
}

pub fn setup(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 8.0);
        style.spacing.interact_size.y = 32.0;
        style.interaction.selectable_labels = false;
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(14);
        v.extreme_bg_color = INPUT;
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.hyperlink_color = ACCENT_SOFT;
        v.popup_shadow = egui::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(120),
        };
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(10);
            w.fg_stroke = Stroke::new(1.0, TEXT);
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        v.widgets.inactive.weak_bg_fill = BUTTON;
        v.widgets.inactive.bg_fill = BUTTON;
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.widgets.hovered.weak_bg_fill = BUTTON_HOVER;
        v.widgets.hovered.bg_fill = BUTTON_HOVER;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_DARK);
        v.widgets.active.weak_bg_fill = ACCENT_DARK;
        v.widgets.active.bg_fill = ACCENT_DARK;
        v.widgets.open.weak_bg_fill = BUTTON_HOVER;
        style
            .text_styles
            .insert(egui::TextStyle::Body, regular(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, medium(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Small, regular(12.0));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, semibold(26.0));
    });
}

/// Pre-rendered gradient textures (egui has no gradient fills).
pub struct Gfx {
    /// Horizontal accent gradient, for primary buttons.
    pub accent_h: TextureHandle,
    /// Vertical sidebar gradient.
    pub sidebar_v: TextureHandle,
    /// Purple/blue abstract artwork, for previews.
    pub art: TextureHandle,
    /// Screen gradient for the device illustrations.
    pub screen: TextureHandle,
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Gfx {
    pub fn new(ctx: &egui::Context) -> Self {
        let opts = TextureOptions::LINEAR;
        let accent_h = ColorImage::new(
            [256, 1],
            (0..256)
                .map(|x| lerp(ACCENT_DARK, ACCENT_LIGHT, x as f32 / 255.0))
                .collect(),
        );
        let sidebar_v = ColorImage::new(
            [1, 256],
            (0..256)
                .map(|y| lerp(SIDEBAR_TOP, SIDEBAR_BOTTOM, y as f32 / 255.0))
                .collect(),
        );

        // Flowing ribbons similar to the reference wallpaper.
        let (w, h) = (480usize, 300usize);
        let mut art = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let base = lerp(rgb(0x1A, 0x10, 0x3E), rgb(0x0E, 0x0B, 0x2A), v);
                let wave1 = 0.62 - 0.35 * (u * 2.6 + 0.4).sin() * 0.5 - u * 0.15;
                let band1 = smoothstep(0.10, 0.0, (v - wave1).abs()) * 0.9;
                let wave2 = 0.95 - 0.45 * u + 0.08 * (u * 6.0).sin();
                let band2 = smoothstep(0.0, 0.18, v - wave2);
                let glow = smoothstep(0.55, 0.0, ((u - 0.85).powi(2) + (v - 0.15).powi(2)).sqrt());
                let mut c = lerp(base, rgb(0x8B, 0x3D, 0xFF), band1);
                c = lerp(c, rgb(0x5B, 0x2B, 0xD8), band2 * 0.85);
                c = lerp(c, rgb(0x3D, 0x5B, 0xFF), glow * 0.55);
                art.push(c);
            }
        }
        let art = ColorImage::new([w, h], art);

        let (w, h) = (128usize, 80usize);
        let mut screen = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let c = lerp(
                    rgb(0x2A, 0x16, 0x7A),
                    rgb(0x9B, 0x4D, 0xFF),
                    (u * 0.6 + (1.0 - v) * 0.6) * 0.8,
                );
                let band = smoothstep(0.12, 0.0, (v - (0.75 - u * 0.5)).abs());
                screen.push(lerp(c, rgb(0xC9, 0x8B, 0xFF), band * 0.6));
            }
        }
        let screen = ColorImage::new([w, h], screen);

        Self {
            accent_h: ctx.load_texture("accent_h", accent_h, opts),
            sidebar_v: ctx.load_texture("sidebar_v", sidebar_v, opts),
            art: ctx.load_texture("art", art, opts),
            screen: ctx.load_texture("screen", screen, opts),
        }
    }
}
