// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The design tokens of `design/system/orf/tokens.css` as Rust values.
//!
//! One field per colour token, named after the custom property in snake_case, for the two themes
//! "night" (dark, the default) and "paper" (light). Metrics and type sizes are constants in
//! [`metric`] and [`size`]. A test reads `tokens.css` and checks every value against these.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{App, BoxShadow, Global, Pixels, Rgba, SharedString, point, rgb};

/// The bundled UI font, used unless the system's is installed (see [`font_ui`]).
pub const FONT_UI: &str = "Geist";
pub const FONT_DISPLAY: &str = "Fraunces";
/// The bundled monospace font, used unless the system's is installed (see [`font_mono`]).
pub const FONT_MONO: &str = "Geist Mono";

/// The system's UI and monospace families, when they are installed.
static SYSTEM_FONTS: RwLock<(Option<SharedString>, Option<SharedString>)> =
    RwLock::new((None, None));

/// The family of the interface text: the system's UI font when it is installed, else Geist.
#[must_use]
pub fn font_ui() -> SharedString {
    let fonts = SYSTEM_FONTS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fonts.0.clone().unwrap_or_else(|| FONT_UI.into())
}

/// The family of ids and paths: the system's monospace font when it is installed, else Geist Mono.
#[must_use]
pub fn font_mono() -> SharedString {
    let fonts = SYSTEM_FONTS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fonts.1.clone().unwrap_or_else(|| FONT_MONO.into())
}

/// Sets the system fonts to use; none keeps the bundled one.
pub fn set_system_fonts(ui: Option<SharedString>, mono: Option<SharedString>) {
    let mut fonts = SYSTEM_FONTS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *fonts = (ui, mono);
}

/// The interface scale the user chose, as the bits of an `f32`; 1.0 is the design's own size.
static SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The system's text scaling factor (GNOME's `text-scaling-factor`), as the bits of an `f32`.
static TEXT_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The steps of the scale in the preferences and under Ctrl+= and Ctrl+-, in percent.
pub const SCALE_STEPS: [u16; 8] = [75, 90, 100, 110, 125, 150, 175, 200];

/// How much bigger than the design the interface is drawn: 1.0 is 100%. The user's scale times
/// the system's text scaling factor.
#[must_use]
pub fn scale() -> f32 {
    f32::from_bits(SCALE.load(Ordering::Relaxed))
        * f32::from_bits(TEXT_SCALE.load(Ordering::Relaxed))
}

/// Sets the system's text scaling factor (1.0 is none); it multiplies the scale of the user.
pub fn set_text_scale(factor: f32) {
    let factor = if factor.is_finite() {
        factor.clamp(0.5, 3.0)
    } else {
        1.0
    };
    TEXT_SCALE.store(factor.to_bits(), Ordering::Relaxed);
}

/// Sets the scale for what is drawn from now on (a percent, 50 to 300; the window redraws
/// itself). Every length of the interface goes through [`px`], so this one number resizes the
/// text, the icons, the spacing, the brass string and the hit targets together.
pub fn set_scale(percent: u16) {
    let factor = f32::from(percent.clamp(50, 300)) / 100.0;
    SCALE.store(factor.to_bits(), Ordering::Relaxed);
}

/// A length of the design, in pixels at 100%: this is `gpui::px` times the scale. The whole
/// interface writes its lengths with this one, so none of them multiplies by hand.
#[inline]
#[must_use]
pub fn px(design_pixels: f32) -> Pixels {
    gpui::px(design_pixels * scale())
}

/// The scale one step above or below `percent` (100 when it is not set), if there is one.
#[must_use]
pub fn step_scale(percent: Option<u16>, up: bool) -> Option<u16> {
    let now = percent.unwrap_or(100);
    if up {
        SCALE_STEPS.into_iter().find(|step| *step > now)
    } else {
        SCALE_STEPS.into_iter().rev().find(|step| *step < now)
    }
}

/// Pixel metrics (`--h-*`, `--w-*`, `--radius-*`, `--string-*`, `--bead`).
pub mod metric {
    pub const TITLEBAR: f32 = 40.0;
    pub const TITLEBAR_PHONE: f32 = 52.0;
    pub const TABBAR_PHONE: f32 = 56.0;
    pub const TABS: f32 = 34.0;
    pub const TOOLBAR: f32 = 44.0;
    pub const STATUS: f32 = 26.0;
    pub const ROW: f32 = 28.0;
    pub const ROW_GROUP: f32 = 36.0;
    pub const CONTROL: f32 = 28.0;
    pub const RAIL: f32 = 208.0;
    pub const BUDDIES: f32 = 248.0;
    pub const STRING: f32 = 2.0;
    pub const STRING_LG: f32 = 4.0;
    pub const BEAD: f32 = 10.0;
    pub const RADIUS_XS: f32 = 4.0;
    pub const RADIUS_SM: f32 = 6.0;
    pub const RADIUS_MD: f32 = 8.0;
    pub const RADIUS_LG: f32 = 12.0;
}

/// The type scale (`--text-*`), in pixels.
pub mod size {
    pub const MICRO: f32 = 11.0;
    pub const XS: f32 = 12.0;
    pub const SM: f32 = 13.0;
    pub const BASE: f32 = 14.0;
    pub const MD: f32 = 16.0;
    pub const LG: f32 = 20.0;
    pub const XL: f32 = 28.0;
    pub const XXL: f32 = 40.0;
}

/// A popover or dialog shadow: a drop shadow and a one-pixel ring.
#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    pub y: f32,
    pub blur: f32,
    pub color: Rgba,
    pub ring: Rgba,
}

impl Shadow {
    #[must_use]
    pub fn boxes(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.color.into(),
                offset: point(px(0.0), px(self.y)),
                blur_radius: px(self.blur),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: self.ring.into(),
                offset: point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(1.0),
                inset: false,
            },
        ]
    }
}

/// The colours of one theme.
#[derive(Clone, Debug)]
pub struct Theme {
    pub name: &'static str,
    pub dark: bool,
    pub bg: Rgba,
    pub panel: Rgba,
    /// The title bar's fill.
    pub titlebar: Rgba,
    pub surface: Rgba,
    pub surface_2: Rgba,
    pub surface_3: Rgba,
    pub overlay: Rgba,
    pub fg: Rgba,
    pub fg_2: Rgba,
    pub muted: Rgba,
    pub meta: Rgba,
    pub border: Rgba,
    pub border_soft: Rgba,
    pub border_strong: Rgba,
    pub accent: Rgba,
    pub accent_fg: Rgba,
    pub accent_on: Rgba,
    pub accent_hover: Rgba,
    pub accent_tint: Rgba,
    pub accent_tint_2: Rgba,
    pub string_track: Rgba,
    pub success: Rgba,
    pub warn: Rgba,
    pub danger: Rgba,
    pub remote: Rgba,
    pub success_tint: Rgba,
    pub warn_tint: Rgba,
    pub danger_tint: Rgba,
    pub remote_tint: Rgba,
    pub q_lossless_bg: Rgba,
    pub q_lossless_fg: Rgba,
    pub q_high_bg: Rgba,
    pub q_high_fg: Rgba,
    pub q_low_fg: Rgba,
    pub chat_self: Rgba,
    pub chat_op: Rgba,
    pub chat_buddy: Rgba,
    pub chat_system: Rgba,
    pub chat_mention_tint: Rgba,
    pub cover_a: Rgba,
    pub cover_b: Rgba,
    pub shadow_pop: Shadow,
    pub shadow_dialog: Shadow,
    /// The colour under the focus ring's inner gap (`--focus-ring`).
    pub focus_gap: Rgba,
}

/// `rgba(r, g, b, a)` as CSS writes it.
fn c(r: u8, g: u8, b: u8, a: f32) -> Rgba {
    Rgba::new(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        a,
    )
}

impl Theme {
    /// "Night": warm underworld black, the default.
    #[must_use]
    pub fn night() -> Self {
        let accent_tint_2 = c(217, 164, 65, 0.24);
        let accent_fg = rgb(0xe8b95a);
        let surface_3 = rgb(0x2d2721);
        let fg_2 = rgb(0xd6cbbd);
        let meta = rgb(0x9a8f7e);
        Self {
            name: "night",
            dark: true,
            bg: rgb(0x0c0a09),
            panel: rgb(0x131009),
            titlebar: rgb(0x1a1612),
            surface: rgb(0x1a1612),
            surface_2: rgb(0x231e19),
            surface_3,
            overlay: c(8, 6, 4, 0.66),
            fg: rgb(0xf4ede3),
            fg_2,
            muted: rgb(0xa39786),
            meta,
            border: c(255, 236, 210, 0.09),
            border_soft: c(255, 236, 210, 0.05),
            border_strong: c(255, 236, 210, 0.17),
            accent: rgb(0xd9a441),
            accent_fg,
            accent_on: rgb(0x1b1204),
            accent_hover: rgb(0xebba5e),
            accent_tint: c(217, 164, 65, 0.13),
            accent_tint_2,
            string_track: c(255, 236, 210, 0.13),
            success: rgb(0x86bb6c),
            warn: rgb(0xee8f4d),
            danger: rgb(0xf0706a),
            remote: rgb(0x84aecb),
            success_tint: c(134, 187, 108, 0.14),
            warn_tint: c(238, 143, 77, 0.15),
            danger_tint: c(240, 112, 106, 0.15),
            remote_tint: c(132, 174, 203, 0.15),
            q_lossless_bg: accent_tint_2,
            q_lossless_fg: accent_fg,
            q_high_bg: surface_3,
            q_high_fg: fg_2,
            q_low_fg: meta,
            chat_self: rgb(0xe8b95a),
            chat_op: rgb(0x86bb6c),
            chat_buddy: rgb(0xc9a8e6),
            chat_system: meta,
            chat_mention_tint: c(217, 164, 65, 0.16),
            cover_a: rgb(0x2d2721),
            cover_b: rgb(0x1a1612),
            shadow_pop: Shadow {
                y: 12.0,
                blur: 32.0,
                color: c(0, 0, 0, 0.55),
                ring: c(255, 236, 210, 0.08),
            },
            shadow_dialog: Shadow {
                y: 24.0,
                blur: 64.0,
                color: c(0, 0, 0, 0.62),
                ring: c(255, 236, 210, 0.10),
            },
            focus_gap: rgb(0x0c0a09),
        }
    }

    /// "Paper": warm parchment, never `#fff`.
    #[must_use]
    pub fn paper() -> Self {
        let accent_tint_2 = c(178, 122, 20, 0.22);
        let accent_fg = rgb(0x84560a);
        let surface_3 = rgb(0xddd2bd);
        let fg_2 = rgb(0x3b3329);
        let meta = rgb(0x655a4b);
        Self {
            name: "paper",
            dark: false,
            bg: rgb(0xe6dccb),
            panel: rgb(0xf8f3ea),
            titlebar: rgb(0xf0e9db),
            surface: rgb(0xf0e9db),
            surface_2: rgb(0xe8dfcd),
            surface_3,
            overlay: c(40, 28, 14, 0.42),
            fg: rgb(0x1d1812),
            fg_2,
            muted: rgb(0x574d40),
            meta,
            border: c(60, 40, 14, 0.14),
            border_soft: c(60, 40, 14, 0.08),
            border_strong: c(60, 40, 14, 0.26),
            accent: rgb(0xb27a14),
            accent_fg,
            accent_on: rgb(0x1d1812),
            accent_hover: rgb(0x9a680c),
            accent_tint: c(178, 122, 20, 0.12),
            accent_tint_2,
            string_track: c(60, 40, 14, 0.16),
            success: rgb(0x2f6a1f),
            warn: rgb(0x964513),
            danger: rgb(0xb3322b),
            remote: rgb(0x2f6389),
            success_tint: c(47, 106, 31, 0.12),
            warn_tint: c(150, 69, 19, 0.12),
            danger_tint: c(179, 50, 43, 0.11),
            remote_tint: c(47, 99, 137, 0.11),
            q_lossless_bg: accent_tint_2,
            q_lossless_fg: accent_fg,
            q_high_bg: surface_3,
            q_high_fg: fg_2,
            q_low_fg: meta,
            chat_self: rgb(0x84560a),
            chat_op: rgb(0x3d7a2b),
            chat_buddy: rgb(0x7a4aa6),
            chat_system: meta,
            chat_mention_tint: c(178, 122, 20, 0.16),
            cover_a: rgb(0xddd2bd),
            cover_b: rgb(0xcfc2aa),
            shadow_pop: Shadow {
                y: 10.0,
                blur: 28.0,
                color: c(60, 40, 14, 0.22),
                ring: c(60, 40, 14, 0.12),
            },
            shadow_dialog: Shadow {
                y: 24.0,
                blur: 56.0,
                color: c(60, 40, 14, 0.30),
                ring: c(60, 40, 14, 0.14),
            },
            focus_gap: rgb(0xf8f3ea),
        }
    }

    /// Every colour token with the name of its custom property.
    #[must_use]
    pub fn tokens(&self) -> Vec<(&'static str, Rgba)> {
        vec![
            ("--bg", self.bg),
            ("--panel", self.panel),
            ("--surface", self.surface),
            ("--surface-2", self.surface_2),
            ("--surface-3", self.surface_3),
            ("--overlay", self.overlay),
            ("--fg", self.fg),
            ("--fg-2", self.fg_2),
            ("--muted", self.muted),
            ("--meta", self.meta),
            ("--border", self.border),
            ("--border-soft", self.border_soft),
            ("--border-strong", self.border_strong),
            ("--accent", self.accent),
            ("--accent-fg", self.accent_fg),
            ("--accent-on", self.accent_on),
            ("--accent-hover", self.accent_hover),
            ("--accent-tint", self.accent_tint),
            ("--accent-tint-2", self.accent_tint_2),
            ("--string-track", self.string_track),
            ("--success", self.success),
            ("--warn", self.warn),
            ("--danger", self.danger),
            ("--remote", self.remote),
            ("--success-tint", self.success_tint),
            ("--warn-tint", self.warn_tint),
            ("--danger-tint", self.danger_tint),
            ("--remote-tint", self.remote_tint),
            ("--q-lossless-bg", self.q_lossless_bg),
            ("--q-lossless-fg", self.q_lossless_fg),
            ("--q-high-bg", self.q_high_bg),
            ("--q-high-fg", self.q_high_fg),
            ("--q-low-fg", self.q_low_fg),
            ("--chat-self", self.chat_self),
            ("--chat-op", self.chat_op),
            ("--chat-buddy", self.chat_buddy),
            ("--chat-system", self.chat_system),
            ("--chat-mention-tint", self.chat_mention_tint),
            ("--cover-a", self.cover_a),
            ("--cover-b", self.cover_b),
        ]
    }
}

impl Global for Theme {}

/// Reads the active theme from the app.
pub trait ThemeExt {
    fn theme(&self) -> &Theme;
}

impl ThemeExt for App {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}

/// Installs `theme` as the active one.
pub fn set_theme(theme: Theme, cx: &mut App) {
    cx.set_global(theme);
    cx.refresh_windows();
}

/// A colour with its alpha multiplied by `factor`.
#[must_use]
pub fn fade(color: Rgba, factor: f32) -> Rgba {
    alpha(color, color.alpha * factor)
}

/// A colour with the given alpha.
#[must_use]
pub fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba::new(color.red, color.green, color.blue, a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const TOKENS: &str = include_str!("../../../design/system/orf/tokens.css");

    /// The declarations of the block whose selector line contains `selector`.
    fn block(selector: &str) -> HashMap<String, String> {
        let start = TOKENS
            .find(selector)
            .unwrap_or_else(|| panic!("no block {selector}"));
        let open = start + TOKENS[start..].find('{').expect("open brace");
        let close = open + TOKENS[open..].find("\n}").expect("close brace");
        let body = &TOKENS[open + 1..close];
        let mut out = HashMap::new();
        for line in body.lines() {
            let line = line.split("/*").next().unwrap_or("").trim();
            if let Some((name, value)) = line.strip_prefix("--").and_then(|l| l.split_once(':')) {
                out.insert(
                    format!("--{name}"),
                    value.trim().trim_end_matches(';').to_owned(),
                );
            }
        }
        out
    }

    fn resolve(value: &str, decls: &HashMap<String, String>) -> String {
        match value.strip_prefix("var(").and_then(|v| v.strip_suffix(')')) {
            Some(name) => resolve(&decls[name.trim()], decls),
            None => value.to_owned(),
        }
    }

    fn parse(value: &str) -> Rgba {
        if let Some(hex) = value.strip_prefix('#') {
            return rgb(u32::from_str_radix(hex, 16).expect("hex"));
        }
        let inner = value
            .strip_prefix("rgba(")
            .and_then(|v| v.strip_suffix(')'))
            .unwrap_or_else(|| panic!("colour {value}"));
        let parts: Vec<f32> = inner
            .split(',')
            .map(|p| p.trim().parse().expect("number"))
            .collect();
        c(parts[0] as u8, parts[1] as u8, parts[2] as u8, parts[3])
    }

    fn close(a: Rgba, b: Rgba) -> bool {
        let eps = 1.0 / 255.0;
        (a.red - b.red).abs() < eps
            && (a.green - b.green).abs() < eps
            && (a.blue - b.blue).abs() < eps
            && (a.alpha - b.alpha).abs() < 0.005
    }

    fn check(theme: &Theme, selector: &str) {
        let decls = block(selector);
        for (name, value) in theme.tokens() {
            let css = parse(&resolve(&decls[name], &decls));
            assert!(
                close(value, css),
                "{} {name}: {value:?} != {css:?}",
                theme.name
            );
        }
    }

    #[test]
    fn night_matches_tokens_css() {
        check(&Theme::night(), ":root,\n[data-theme=\"dark\"]");
    }

    #[test]
    fn paper_matches_tokens_css() {
        check(&Theme::paper(), "[data-theme=\"light\"] {");
    }

    #[test]
    fn metrics_match_tokens_css() {
        let root = block(":root {\n  /* Fonts");
        let px_of = |name: &str| -> f32 {
            root[name]
                .trim_end_matches("px")
                .parse()
                .unwrap_or_else(|_| panic!("{name}"))
        };
        for (name, value) in [
            ("--h-titlebar", metric::TITLEBAR),
            ("--h-tabs", metric::TABS),
            ("--h-toolbar", metric::TOOLBAR),
            ("--h-status", metric::STATUS),
            ("--h-row", metric::ROW),
            ("--h-row-group", metric::ROW_GROUP),
            ("--h-control", metric::CONTROL),
            ("--w-rail", metric::RAIL),
            ("--w-buddies", metric::BUDDIES),
            ("--string-w", metric::STRING),
            ("--string-w-lg", metric::STRING_LG),
            ("--bead", metric::BEAD),
            ("--radius-xs", metric::RADIUS_XS),
            ("--radius-sm", metric::RADIUS_SM),
            ("--radius-md", metric::RADIUS_MD),
            ("--radius-lg", metric::RADIUS_LG),
            ("--text-micro", size::MICRO),
            ("--text-xs", size::XS),
            ("--text-sm", size::SM),
            ("--text-base", size::BASE),
            ("--text-md", size::MD),
            ("--text-lg", size::LG),
            ("--text-xl", size::XL),
            ("--text-2xl", size::XXL),
        ] {
            assert!((px_of(name) - value).abs() < f32::EPSILON, "{name}");
        }
    }

    #[test]
    fn zooming_steps_through_the_scales_and_stops_at_the_ends() {
        assert_eq!(step_scale(None, true), Some(110));
        assert_eq!(step_scale(None, false), Some(90));
        assert_eq!(step_scale(Some(125), true), Some(150));
        assert_eq!(step_scale(Some(75), false), None);
        assert_eq!(step_scale(Some(200), true), None);
        // A value between steps (from a hand-edited file) goes to the next step in its direction.
        assert_eq!(step_scale(Some(120), true), Some(125));
        assert_eq!(step_scale(Some(120), false), Some(110));
    }
}
