use clap::ValueEnum;
use egui::{pos2, vec2, Color32, FontId, Pos2, Stroke, TextStyle, Theme, ThemePreference};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Appearance {
    #[default]
    System,
    Dark,
    Light,
}

impl Appearance {
    pub fn apply(self, ctx: &egui::Context) {
        ctx.set_theme(match self {
            Self::System => ThemePreference::System,
            Self::Dark => ThemePreference::Dark,
            Self::Light => ThemePreference::Light,
        });
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
}

pub(crate) struct Palette {
    pub canvas: Color32,
    pub surface: Color32,
    pub border: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub selected: Color32,
    pub warning: Color32,
    control: Color32,
    hover: Color32,
}

const DARK_CANVAS: Color32 = Color32::from_rgb(16, 26, 32);
const DARK_SURFACE: Color32 = Color32::from_rgb(23, 37, 44);
const MINT: Color32 = Color32::from_rgb(121, 222, 185);
const AMBER: Color32 = Color32::from_rgb(239, 190, 118);

impl Palette {
    pub fn for_theme(theme: Theme) -> Self {
        let rgb = Color32::from_rgb;
        match theme {
            Theme::Dark => Self {
                canvas: DARK_CANVAS,
                surface: DARK_SURFACE,
                border: rgb(59, 80, 89),
                ink: rgb(234, 243, 239),
                muted: rgb(167, 187, 192),
                accent: MINT,
                selected: rgb(31, 65, 61),
                warning: AMBER,
                control: rgb(37, 53, 62),
                hover: rgb(48, 72, 78),
            },
            Theme::Light => Self {
                canvas: rgb(242, 246, 243),
                surface: rgb(252, 253, 249),
                border: rgb(178, 197, 189),
                ink: rgb(25, 45, 40),
                muted: rgb(71, 95, 86),
                accent: rgb(5, 103, 76),
                selected: rgb(212, 236, 223),
                warning: rgb(135, 76, 9),
                control: rgb(229, 237, 231),
                hover: rgb(210, 227, 217),
            },
        }
    }
}

pub(crate) fn install(ctx: &egui::Context, appearance: Appearance) {
    for theme in [Theme::Dark, Theme::Light] {
        let p = Palette::for_theme(theme);
        ctx.style_mut_of(theme, |style| {
            style
                .text_styles
                .insert(TextStyle::Small, FontId::proportional(12.0));
            style
                .text_styles
                .insert(TextStyle::Body, FontId::proportional(14.0));
            style
                .text_styles
                .insert(TextStyle::Button, FontId::proportional(14.0));
            style
                .text_styles
                .insert(TextStyle::Heading, FontId::proportional(23.0));
            style
                .text_styles
                .insert(TextStyle::Monospace, FontId::monospace(13.0));
            style.spacing.item_spacing = vec2(8.0, 6.0);
            style.spacing.button_padding = vec2(9.0, 4.0);
            style.spacing.interact_size.y = 25.0;
            let v = &mut style.visuals;
            v.window_fill = p.surface;
            v.panel_fill = p.canvas;
            v.window_stroke = Stroke::new(1.0_f32, p.border);
            v.weak_text_color = Some(p.muted);
            v.faint_bg_color = p.surface;
            v.extreme_bg_color = if v.dark_mode {
                Color32::from_rgb(11, 20, 24)
            } else {
                Color32::WHITE
            };
            v.code_bg_color = p.control;
            v.hyperlink_color = p.accent;
            v.warn_fg_color = p.warning;
            v.error_fg_color = if v.dark_mode {
                Color32::from_rgb(255, 155, 150)
            } else {
                Color32::from_rgb(162, 44, 42)
            };
            v.selection.bg_fill = p.selected;
            v.selection.stroke = Stroke::new(1.5_f32, p.accent);
            v.slider_trailing_fill = true;
            for (widget, fill, border, ink) in [
                (&mut v.widgets.noninteractive, p.surface, p.border, p.ink),
                (&mut v.widgets.inactive, p.control, p.border, p.ink),
                (&mut v.widgets.hovered, p.hover, p.accent, p.ink),
                (&mut v.widgets.active, p.selected, p.accent, p.accent),
                (&mut v.widgets.open, p.selected, p.accent, p.ink),
            ] {
                widget.bg_fill = fill;
                widget.weak_bg_fill = fill;
                widget.bg_stroke = Stroke::new(1.0_f32, border);
                widget.fg_stroke = Stroke::new(1.5_f32, ink);
                widget.corner_radius = 5.into();
            }
        });
    }
    appearance.apply(ctx);
}

/// Rasterize the public desktop icon's clipped instrument tile, adjustable curve and scale.
/// Window systems consume RGBA icons; the desktop package installs the scalable version.
pub(crate) fn window_icon() -> egui::IconData {
    let curve = [
        pos2(11., 42.),
        pos2(21., 42.),
        pos2(29., 26.),
        pos2(37., 32.),
        pos2(46., 19.),
        pos2(52., 19.),
    ];
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let pixel = pos2(x as f32 + 0.5, y as f32 + 0.5);
            let q = vec2((pixel.x - 32.).abs() - 18., (pixel.y - 32.).abs() - 18.);
            let rounded = q.max(egui::Vec2::ZERO).length() + q.x.max(q.y).min(0.) - 11.;
            let bevel = (pixel.x - pixel.y - 41.) * std::f32::consts::FRAC_1_SQRT_2;
            let edge = rounded.max(bevel);
            let alpha = (1.5 - edge).clamp(0., 1.);
            let mut color = DARK_SURFACE
                .lerp_to_gamma(Color32::from_rgb(72, 96, 106), (edge + 1.5).clamp(0., 1.));
            let mut distance = f32::INFINITY;
            for line in curve.windows(2) {
                let [a, b] = [line[0], line[1]];
                distance = distance.min(segment_distance(pixel, a, b));
                let t = (pixel.x - a.x) / (b.x - a.x);
                let height = egui::lerp(a.y..=b.y, t);
                if (0.0..=1.0).contains(&t) && (height..48.0).contains(&pixel.y) {
                    color = DARK_CANVAS;
                }
            }
            color = color.lerp_to_gamma(MINT, (2.75 - distance).clamp(0., 1.));
            let diamond = (pixel.x - 37.).abs() + (pixel.y - 32.).abs();
            color = color.lerp_to_gamma(DARK_SURFACE, (9. - diamond).clamp(0., 1.));
            color = color.lerp_to_gamma(AMBER, (6.5 - diamond).clamp(0., 1.));
            for (left, right) in [(12., 20.), (27., 30.), (37., 40.), (47., 52.)] {
                let tick = pixel.distance(pos2(pixel.x.clamp(left, right), 51.));
                color = color
                    .lerp_to_gamma(Color32::from_rgb(120, 144, 154), (2. - tick).clamp(0., 1.));
            }
            rgba.extend_from_slice(&[
                color.r(),
                color.g(),
                color.b(),
                (alpha * 255.).round() as u8,
            ]);
        }
    }
    egui::IconData {
        width: 64,
        height: 64,
        rgba,
    }
}

fn segment_distance(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let line = b - a;
    let t = ((p - a).dot(line) / line.length_sq()).clamp(0., 1.);
    p.distance(a + t * line)
}
