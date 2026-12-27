//! Colours, fonts and shapes of the window.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Margin, Shadow, Stroke,
    Style, TextStyle, Theme, Ui, vec2,
};

pub struct Palette {
    pub back: Color32,
    pub side: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub line: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub accent: Color32,
    /// Inside of folders.
    pub soft: Color32,
    pub popup: Color32,
    pub red: Color32,
    /// On the map of what takes space, in the order of `Group`. So many can't all be told apart by everyone, so
    /// pointing at one in the legend shows where it is.
    pub groups: [Color32; 9],
    /// The same for sizes, from small to large. Each is darker than the one before (lighter in the dark look), so
    /// they work without seeing the colours.
    pub heat: [Color32; 6],
}

const fn rgb(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

const LIGHT: Palette = Palette {
    back: rgb(0xffffff),
    side: rgb(0xf4f6f5),
    ink: rgb(0x17201d),
    muted: rgb(0x5b6763),
    line: rgb(0xe0e6e4),
    hover: rgb(0xeff3f1),
    selected: rgb(0xdcf0ea),
    accent: rgb(0x0b7565),
    soft: rgb(0xc9e8df),
    popup: rgb(0xffffff),
    red: rgb(0xb3261e),
    groups: [
        rgb(0x257de0),
        rgb(0xf47230),
        rgb(0x00b894),
        rgb(0xf2a600),
        rgb(0xee7fac),
        rgb(0x008a17),
        rgb(0x6a4ce2),
        rgb(0xec4647),
        rgb(0xa9b5b1),
    ],
    heat: [rgb(0xfbe3a0), rgb(0xfcc056), rgb(0xf79433), rgb(0xe2601f), rgb(0xb5301c), rgb(0x751528)],
};

const DARK: Palette = Palette {
    back: rgb(0x151918),
    side: rgb(0x101413),
    ink: rgb(0xe9efed),
    muted: rgb(0x9aa7a3),
    line: rgb(0x2b3331),
    hover: rgb(0x1e2422),
    selected: rgb(0x17382f),
    accent: rgb(0x5fd3b9),
    soft: rgb(0x1f4a40),
    popup: rgb(0x1c2220),
    red: rgb(0xff9d94),
    groups: [
        rgb(0x338ced),
        rgb(0xe76624),
        rgb(0x00a888),
        rgb(0xd28e05),
        rgb(0xe24d8b),
        rgb(0x0aac23),
        rgb(0x9887ef),
        rgb(0xeb6263),
        rgb(0x5a6864),
    ],
    heat: [rgb(0x57222c), rgb(0x8c2a26), rgb(0xc0431f), rgb(0xe8702a), rgb(0xf8a848), rgb(0xffe39a)],
};

pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode { &DARK } else { &LIGHT }
}

/// For the few words that matter more.
pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

/// Around a question in the middle of the window.
pub fn question(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::popup(&ctx.global_style()).inner_margin(Margin::same(22)).corner_radius(14)
}

pub fn set_up(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.style_mut_of(Theme::Light, |style| shape(style, &LIGHT));
    ctx.style_mut_of(Theme::Dark, |style| shape(style, &DARK));
}

/// The font of Windows itself, if it is there. It isn't ours to ship.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut normal = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut strong = normal.clone();
    if cfg!(windows)
        && let Some(windows) = std::env::var_os("SystemRoot")
    {
        let folder = std::path::Path::new(&windows).join("Fonts");
        for (list, file) in [(&mut normal, "segoeui.ttf"), (&mut strong, "seguisb.ttf")] {
            // Its letters sit low in their line, which shows beside icons.
            let tweak = FontTweak { y_offset_factor: -0.07, ..FontTweak::default() };
            if let Ok(bytes) = std::fs::read(folder.join(file)) {
                fonts.font_data.insert(file.into(), Arc::new(FontData::from_owned(bytes).tweak(tweak)));
                list.insert(0, file.into());
            }
        }
    }
    fonts.families.insert(FontFamily::Proportional, normal);
    fonts.families.insert(FontFamily::Name("strong".into()), strong);
    fonts
}

fn shape(style: &mut Style, colors: &Palette) {
    for (kind, size) in [(TextStyle::Body, 14.0), (TextStyle::Button, 14.0), (TextStyle::Small, 12.0)] {
        style.text_styles.insert(kind, FontId::proportional(size));
    }
    style.spacing.button_padding = vec2(12.0, 6.0);
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.window_margin = Margin::same(20);
    style.spacing.menu_margin = Margin::same(6);
    let visuals = &mut style.visuals;
    visuals.panel_fill = colors.back;
    visuals.window_fill = colors.popup;
    visuals.window_stroke = Stroke::new(1.0, colors.line);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.menu_corner_radius = CornerRadius::same(10);
    let shadow = Shadow { offset: [0, 10], blur: 32, spread: 0, color: Color32::from_black_alpha(50) };
    (visuals.window_shadow, visuals.popup_shadow) = (shadow, shadow);
    visuals.faint_bg_color = colors.hover;
    visuals.extreme_bg_color = colors.hover;
    visuals.weak_text_color = Some(colors.muted);
    visuals.error_fg_color = colors.red;
    visuals.selection.bg_fill = colors.selected;
    visuals.selection.stroke = Stroke::new(1.5, colors.accent);
    visuals.text_cursor.stroke = Stroke::new(1.5, colors.accent);
    let widgets = &mut visuals.widgets;
    for (widget, fill, edge) in [
        (&mut widgets.noninteractive, colors.back, colors.line),
        (&mut widgets.inactive, colors.hover, Color32::TRANSPARENT),
        (&mut widgets.hovered, colors.selected, Color32::TRANSPARENT),
        (&mut widgets.active, colors.selected, colors.accent),
        (&mut widgets.open, colors.hover, Color32::TRANSPARENT),
    ] {
        (widget.bg_fill, widget.weak_bg_fill) = (fill, fill);
        widget.bg_stroke = Stroke::new(1.0, edge);
        widget.fg_stroke = Stroke::new(1.0, colors.ink);
        widget.corner_radius = CornerRadius::same(8);
        widget.expansion = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brightness(color: Color32) -> f64 {
        let part = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(color.r()) + 0.7152 * part(color.g()) + 0.0722 * part(color.b())
    }

    /// The limit of the WCAG for normal text.
    #[test]
    fn text_is_readable() {
        for colors in [&LIGHT, &DARK] {
            for back in [colors.back, colors.side, colors.hover, colors.selected, colors.popup] {
                for text in [colors.ink, colors.muted, colors.accent, colors.red] {
                    let (a, b) = (brightness(back) + 0.05, brightness(text) + 0.05);
                    assert!(a.max(b) / a.min(b) >= 4.5, "{text:?} on {back:?}: {:.2}", a.max(b) / a.min(b));
                }
            }
        }
    }
}
