// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! How the desktop wants apps to look, read from the Settings portal.
//!
//! The portal (`org.freedesktop.portal.Settings`) publishes the colour scheme and accent
//! (`org.freedesktop.appearance`), the Mandara palette (`io.github.m0rf30.Palette`) and the text
//! scale and fonts (`org.gnome.desktop.interface`). orf keeps its own brass palette unless the
//! user turns on "Follow system colours"; light and dark follow the system when the theme
//! preference is "system"; the text scale and the fonts always follow. Without a portal, or
//! without a key, orf looks as it always did. Only Linux reads the portal; elsewhere
//! [`SystemLook`] stays at its defaults.

use gpui::{App, Global, Rgba, SharedString};

use crate::theme::{self, Theme, set_theme};
use crate::uiprefs::UiPrefs;

#[cfg(target_os = "linux")]
mod portal;

/// The portal namespaces orf reads.
pub const NAMESPACES: [&str; 3] = [
    "org.freedesktop.appearance",
    "org.gnome.desktop.interface",
    "io.github.m0rf30.Palette",
];

const APPEARANCE: &str = NAMESPACES[0];
const INTERFACE: &str = NAMESPACES[1];
const PALETTE: &str = NAMESPACES[2];

/// The desktop's light or dark preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

/// The colours of the desktop theme, by the names of the portal's palette keys. A key the portal
/// does not publish stays `None` and its role is derived.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SystemPalette {
    pub bg: Option<Rgba>,
    pub fg: Option<Rgba>,
    pub panel: Option<Rgba>,
    pub surface: Option<Rgba>,
    pub surface_raised: Option<Rgba>,
    pub titlebar: Option<Rgba>,
    pub border: Option<Rgba>,
    pub accent: Option<Rgba>,
    pub accent_fg: Option<Rgba>,
    pub success: Option<Rgba>,
    pub warning: Option<Rgba>,
    pub error: Option<Rgba>,
}

impl SystemPalette {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What the portal last said.
#[derive(Clone, Debug, PartialEq)]
pub struct SystemLook {
    pub scheme: Option<Scheme>,
    pub accent: Option<Rgba>,
    pub palette: Option<SystemPalette>,
    /// The text scaling factor; 1.0 is none.
    pub text_scale: f32,
    /// The family of the desktop's UI font.
    pub ui_font: Option<String>,
    /// The family of the desktop's monospace font.
    pub mono_font: Option<String>,
}

impl Default for SystemLook {
    fn default() -> Self {
        Self {
            scheme: None,
            accent: None,
            palette: None,
            text_scale: 1.0,
            ui_font: None,
            mono_font: None,
        }
    }
}

impl Global for SystemLook {}

/// A value of the portal, as far as orf reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Str(String),
    U32(u32),
    F64(f64),
    Rgb(f64, f64, f64),
}

impl SystemLook {
    /// Takes in one setting; other namespaces, other keys and values of another type are left
    /// out. Whether this changed anything.
    pub fn set(&mut self, namespace: &str, key: &str, item: &Item) -> bool {
        let before = self.clone();
        match (namespace, key, item) {
            (APPEARANCE, "color-scheme", Item::U32(value)) => {
                self.scheme = match value {
                    1 => Some(Scheme::Dark),
                    2 => Some(Scheme::Light),
                    _ => None,
                };
            }
            // A channel outside 0 to 1 means the user has no accent.
            (APPEARANCE, "accent-color", &Item::Rgb(r, g, b)) => {
                let valid = |v: f64| (0.0..=1.0).contains(&v);
                self.accent = (valid(r) && valid(g) && valid(b))
                    .then(|| Rgba::new(r as f32, g as f32, b as f32, 1.0));
            }
            (INTERFACE, "text-scaling-factor", &Item::F64(factor)) => {
                self.text_scale = if factor.is_finite() && factor > 0.0 {
                    (factor as f32).clamp(0.5, 3.0)
                } else {
                    1.0
                };
            }
            (INTERFACE, "font-name", Item::Str(name)) => self.ui_font = font_family(name),
            (INTERFACE, "monospace-font-name", Item::Str(name)) => {
                self.mono_font = font_family(name);
            }
            (PALETTE, key, Item::Str(value)) => {
                let color = parse_hex(value);
                let mut palette = self.palette.unwrap_or_default();
                let slot = match key {
                    "bg" => &mut palette.bg,
                    "fg" => &mut palette.fg,
                    "panel" => &mut palette.panel,
                    "surface" => &mut palette.surface,
                    "surface-raised" => &mut palette.surface_raised,
                    "titlebar" => &mut palette.titlebar,
                    "border" => &mut palette.border,
                    "accent" => &mut palette.accent,
                    "accent-fg" => &mut palette.accent_fg,
                    "success" => &mut palette.success,
                    "warning" => &mut palette.warning,
                    "error" => &mut palette.error,
                    _ => return false,
                };
                *slot = color;
                self.palette = (!palette.is_empty()).then_some(palette);
            }
            _ => {}
        }
        *self != before
    }
}

/// `#rrggbb` or `#rrggbbaa`.
#[must_use]
pub fn parse_hex(text: &str) -> Option<Rgba> {
    let hex = text.trim().strip_prefix('#')?;
    if !hex.is_ascii() || !matches!(hex.len(), 6 | 8) {
        return None;
    }
    let channel = |i: usize| {
        u8::from_str_radix(&hex[i..i + 2], 16)
            .ok()
            .map(|v| f32::from(v) / 255.0)
    };
    Some(Rgba::new(
        channel(0)?,
        channel(2)?,
        channel(4)?,
        if hex.len() == 8 { channel(6)? } else { 1.0 },
    ))
}

/// The family of a GNOME font string like `Cantarell 11`: the trailing size is dropped, and of a
/// list of families the first stays.
#[must_use]
pub fn font_family(name: &str) -> Option<String> {
    let name = name.trim();
    let name = match name.rsplit_once(char::is_whitespace) {
        Some((family, size)) if size.parse::<f32>().is_ok() => family,
        _ => name,
    };
    let family = name.split(',').next()?.trim();
    (!family.is_empty()).then(|| family.to_owned())
}

// ── colour maths ────────────────────────────────────────────────────────────────────────────

fn to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn to_oklab(c: Rgba) -> [f32; 3] {
    let (r, g, b) = (to_linear(c.red), to_linear(c.green), to_linear(c.blue));
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn from_oklab([l, a, b]: [f32; 3], alpha: f32) -> Rgba {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l, m, s) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    Rgba::new(
        from_linear(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
        from_linear(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s),
        from_linear(-0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s),
        alpha,
    )
}

/// `a` moved `t` (0 to 1) of the way to `b`, in Oklab; the alpha moves too.
#[must_use]
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let (x, y) = (to_oklab(a), to_oklab(b));
    from_oklab(
        [
            x[0] + (y[0] - x[0]) * t,
            x[1] + (y[1] - x[1]) * t,
            x[2] + (y[2] - x[2]) * t,
        ],
        a.alpha + (b.alpha - a.alpha) * t,
    )
}

/// The relative luminance of WCAG.
fn luminance(c: Rgba) -> f32 {
    0.2126 * to_linear(c.red) + 0.7152 * to_linear(c.green) + 0.0722 * to_linear(c.blue)
}

/// The contrast ratio of WCAG, 1 to 21.
fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn opaque(c: Rgba) -> Rgba {
    theme::alpha(c, 1.0)
}

// ── the theme ───────────────────────────────────────────────────────────────────────────────

/// What the user chose, as the theme resolves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appearance {
    /// `system`, `night` or `paper`.
    pub theme: String,
    /// Whether the desktop's colours replace the brass palette.
    pub follow_colours: bool,
}

impl Global for Appearance {}

/// The theme for the user's choice and what the desktop says: light or dark from the choice, or
/// from the desktop when the choice is "system" (dark when it has no preference); the colours
/// are orf's own unless the user follows the desktop's.
#[must_use]
pub fn resolve(appearance: &Appearance, look: &SystemLook) -> Theme {
    let dark = match appearance.theme.as_str() {
        "night" => true,
        "paper" => false,
        _ => look.scheme != Some(Scheme::Light),
    };
    if appearance.follow_colours {
        if let Some(palette) = &look.palette {
            return from_palette(palette, dark);
        }
        if let Some(accent) = look.accent {
            return with_accent(base(dark), accent, None);
        }
    }
    base(dark)
}

fn base(dark: bool) -> Theme {
    if dark { Theme::night() } else { Theme::paper() }
}

/// orf's theme with the accent of the desktop: the brass becomes `accent`, and what is made of
/// it (hover, tints, the text on it, the accent as text) follows. `on` is the text on the accent,
/// when the desktop gives one.
fn with_accent(mut t: Theme, accent: Rgba, on: Option<Rgba>) -> Theme {
    let accent = opaque(accent);
    let (dark_ink, light_ink) = (
        Rgba::new(0.106, 0.071, 0.016, 1.0),
        Rgba::new(0.957, 0.929, 0.890, 1.0),
    );
    let on = on.map_or_else(
        || {
            // The ink with more contrast, pushed to black or white until it reads.
            let (ink, extreme) = if contrast(accent, dark_ink) >= contrast(accent, light_ink) {
                (dark_ink, Rgba::new(0.0, 0.0, 0.0, 1.0))
            } else {
                (light_ink, Rgba::new(1.0, 1.0, 1.0, 1.0))
            };
            let mut on = ink;
            let mut step = 0.0;
            while contrast(on, accent) < 4.5 && step < 1.0 {
                step += 0.1;
                on = mix(ink, extreme, step);
            }
            on
        },
        opaque,
    );
    // The accent as text must read on the background: pull it towards the text colour.
    let mut accent_fg = accent;
    let mut step = 0.0;
    while contrast(accent_fg, t.bg) < 4.5 && step < 0.6 {
        step += 0.05;
        accent_fg = mix(accent, t.fg, step);
    }
    let tint = |alpha: f32| theme::alpha(accent, alpha);
    // The alphas of the brass tints, as the theme has them.
    t.accent = accent;
    t.accent_on = on;
    t.accent_fg = accent_fg;
    t.accent_hover = mix(accent, t.fg, 0.12);
    t.accent_tint = tint(t.accent_tint.alpha);
    t.accent_tint_2 = tint(t.accent_tint_2.alpha);
    t.q_lossless_bg = t.accent_tint_2;
    t.q_lossless_fg = accent_fg;
    t.chat_self = accent_fg;
    t.chat_mention_tint = tint(t.chat_mention_tint.alpha);
    t
}

/// A theme whose colours are the desktop's. A palette key the desktop leaves out is derived from
/// the others; `dark` decides only when the palette has no background.
fn from_palette(p: &SystemPalette, dark: bool) -> Theme {
    let mut t = base(dark);
    let dark = p.bg.map_or(dark, |bg| to_oklab(bg)[0] < 0.6);
    if dark != t.dark {
        t = base(dark);
    }
    let (success_a, warn_a, danger_a, remote_a) = (
        t.success_tint.alpha,
        t.warn_tint.alpha,
        t.danger_tint.alpha,
        t.remote_tint.alpha,
    );

    let bg = p.bg.map_or(t.bg, opaque);
    let fg = p.fg.map_or(t.fg, opaque);
    let surface = p.surface.map_or_else(|| mix(bg, fg, 0.05), opaque);
    let panel = p.panel.map_or(bg, opaque);
    let surface_2 = p
        .surface_raised
        .map_or_else(|| mix(surface, fg, 0.04), opaque);
    let surface_3 = mix(surface, fg, 0.08);
    let muted = mix(fg, bg, 0.35);
    let meta = mix(fg, bg, 0.42);
    let fg_2 = mix(fg, bg, 0.15);
    let border = p
        .border
        .unwrap_or_else(|| theme::alpha(fg, if dark { 0.09 } else { 0.14 }));
    let ring = |alpha: f32| theme::alpha(fg, alpha);

    t.bg = bg;
    t.panel = panel;
    t.titlebar = p.titlebar.map_or(surface, opaque);
    t.surface = surface;
    t.surface_2 = surface_2;
    t.surface_3 = surface_3;
    t.overlay = theme::alpha(mix(bg, Rgba::new(0.0, 0.0, 0.0, 1.0), 0.7), t.overlay.alpha);
    t.fg = fg;
    t.fg_2 = fg_2;
    t.muted = muted;
    t.meta = meta;
    t.border = border;
    t.border_soft = theme::fade(border, 0.55);
    t.border_strong = ring(if dark { 0.17 } else { 0.26 });
    t.string_track = ring(if dark { 0.13 } else { 0.16 });
    t.focus_gap = if dark { bg } else { panel };

    t.success = p.success.map_or(t.success, opaque);
    t.warn = p.warning.map_or(t.warn, opaque);
    t.danger = p.error.map_or(t.danger, opaque);
    t.success_tint = theme::alpha(t.success, success_a);
    t.warn_tint = theme::alpha(t.warn, warn_a);
    t.danger_tint = theme::alpha(t.danger, danger_a);
    t.remote_tint = theme::alpha(t.remote, remote_a);
    t.chat_op = t.success;
    t.chat_system = meta;
    t.q_high_bg = surface_3;
    t.q_high_fg = fg_2;
    t.q_low_fg = meta;
    t.cover_a = surface_3;
    t.cover_b = surface;
    t.shadow_pop.ring = ring(t.shadow_pop.ring.alpha);
    t.shadow_dialog.ring = ring(t.shadow_dialog.ring.alpha);

    match p.accent {
        Some(accent) => with_accent(t, accent, p.accent_fg),
        None => t,
    }
}

// ── installing ──────────────────────────────────────────────────────────────────────────────

/// Starts following the desktop: the user's choices from `prefs`, and on Linux the portal.
pub fn install(cx: &mut App, prefs: &UiPrefs) {
    cx.set_global(Appearance {
        theme: prefs.theme.clone(),
        follow_colours: prefs.system_colours,
    });
    cx.set_global(SystemLook::default());
    #[cfg(target_os = "linux")]
    portal::start(cx);
    apply(cx);
}

/// Takes the user's choices of the theme and the colours; the window redraws.
pub fn set_appearance(theme: &str, follow_colours: bool, cx: &mut App) {
    cx.set_global(Appearance {
        theme: theme.to_owned(),
        follow_colours,
    });
    apply(cx);
}

/// The other of light and dark, as the user's choice: saved, and in force at once.
pub fn toggle_theme(prefs: &mut UiPrefs, cx: &mut App) {
    let next = if cx.global::<Theme>().dark {
        "paper"
    } else {
        "night"
    };
    prefs.theme = next.to_owned();
    prefs.save();
    set_appearance(next, prefs.system_colours, cx);
}

/// Makes the theme, the text scale and the fonts agree with the choices and the desktop.
pub fn apply(cx: &mut App) {
    let look = cx.global::<SystemLook>().clone();
    let theme = resolve(cx.global::<Appearance>(), &look);
    theme::set_text_scale(look.text_scale);
    let installed = cx.text_system().all_font_names();
    let installed = |family: &Option<String>| -> Option<SharedString> {
        family
            .as_ref()
            .filter(|family| installed.iter().any(|name| name == *family))
            .map(|family| SharedString::from(family.clone()))
    };
    theme::set_system_fonts(installed(&look.ui_font), installed(&look.mono_font));
    set_theme(theme, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Rgba {
        parse_hex(text).expect("hex")
    }

    fn close(a: Rgba, b: Rgba) -> bool {
        let eps = 1.5 / 255.0;
        (a.red - b.red).abs() < eps
            && (a.green - b.green).abs() < eps
            && (a.blue - b.blue).abs() < eps
    }

    fn look_with(palette: &[(&str, &str)]) -> SystemLook {
        let mut look = SystemLook::default();
        for (key, value) in palette {
            look.set(PALETTE, key, &Item::Str((*value).to_owned()));
        }
        look
    }

    fn appearance(theme: &str, follow: bool) -> Appearance {
        Appearance {
            theme: theme.to_owned(),
            follow_colours: follow,
        }
    }

    #[test]
    fn hex_colours_with_and_without_alpha() {
        assert!(close(
            hex("#ff8000"),
            Rgba::new(1.0, 128.0 / 255.0, 0.0, 1.0)
        ));
        assert!((hex("#11223380").alpha - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(parse_hex("ff8000"), None);
        assert_eq!(parse_hex("#ff80"), None);
        assert_eq!(parse_hex("#gg0000"), None);
        assert_eq!(parse_hex("#é12345"), None);
    }

    #[test]
    fn the_size_leaves_the_font_name() {
        assert_eq!(font_family("Cantarell 11").as_deref(), Some("Cantarell"));
        assert_eq!(font_family("Noto Sans 10.5").as_deref(), Some("Noto Sans"));
        assert_eq!(font_family("Inter").as_deref(), Some("Inter"));
        assert_eq!(
            font_family("JetBrains Mono, Fira Code 12").as_deref(),
            Some("JetBrains Mono")
        );
        assert_eq!(font_family("  "), None);
        assert_eq!(font_family("11"), Some("11".to_owned()));
    }

    #[test]
    fn mixing_in_oklab_keeps_the_ends_and_moves_between() {
        let (a, b) = (hex("#102030"), hex("#e0d0c0"));
        assert!(close(mix(a, b, 0.0), a));
        assert!(close(mix(a, b, 1.0), b));
        let mid = mix(a, b, 0.5);
        assert!(luminance(mid) > luminance(a) && luminance(mid) < luminance(b));
    }

    #[test]
    fn settings_fill_the_look_and_ignore_what_they_cannot_read() {
        let mut look = SystemLook::default();
        assert!(look.set(APPEARANCE, "color-scheme", &Item::U32(2)));
        assert_eq!(look.scheme, Some(Scheme::Light));
        assert!(look.set(APPEARANCE, "color-scheme", &Item::U32(0)));
        assert_eq!(look.scheme, None);
        assert!(look.set(APPEARANCE, "accent-color", &Item::Rgb(0.0, 0.5, 1.0)));
        assert!(look.accent.is_some());
        // Out of range: the user has no accent.
        assert!(look.set(APPEARANCE, "accent-color", &Item::Rgb(-1.0, -1.0, -1.0)));
        assert_eq!(look.accent, None);
        assert!(look.set(INTERFACE, "text-scaling-factor", &Item::F64(1.25)));
        assert!((look.text_scale - 1.25).abs() < 1e-6);
        look.set(INTERFACE, "text-scaling-factor", &Item::F64(40.0));
        assert!((look.text_scale - 3.0).abs() < 1e-6);
        look.set(INTERFACE, "text-scaling-factor", &Item::F64(f64::NAN));
        assert!((look.text_scale - 1.0).abs() < 1e-6);
        assert!(look.set(INTERFACE, "font-name", &Item::Str("Inter 11".into())));
        assert_eq!(look.ui_font.as_deref(), Some("Inter"));
        // A key that is not ours and a value of the wrong type change nothing.
        assert!(!look.set(INTERFACE, "cursor-size", &Item::U32(24)));
        assert!(!look.set(INTERFACE, "font-name", &Item::U32(1)));
        assert!(!look.set("org.example", "font-name", &Item::Str("X".into())));
    }

    #[test]
    fn a_palette_exists_only_while_a_key_parses() {
        let mut look = look_with(&[("bg", "#101010")]);
        assert!(look.palette.is_some());
        look.set(PALETTE, "bg", &Item::Str("nonsense".into()));
        assert_eq!(look.palette, None);
    }

    #[test]
    fn brass_stays_unless_following_and_light_dark_follows_the_desktop() {
        let mut look = look_with(&[("bg", "#203040"), ("fg", "#f0f0f0"), ("accent", "#3a7bd5")]);
        look.set(APPEARANCE, "color-scheme", &Item::U32(2));
        // Not following: orf's own light theme.
        let t = resolve(&appearance("system", false), &look);
        assert_eq!(t.bg, Theme::paper().bg);
        assert_eq!(t.accent, Theme::paper().accent);
        // An explicit choice beats the desktop's scheme.
        assert_eq!(
            resolve(&appearance("night", false), &look).bg,
            Theme::night().bg
        );
        // No preference from the desktop: night.
        assert!(resolve(&appearance("system", false), &SystemLook::default()).dark);
    }

    #[test]
    fn following_maps_the_palette_onto_the_roles() {
        let look = look_with(&[
            ("bg", "#203040"),
            ("fg", "#f0f0f0"),
            ("panel", "#182430"),
            ("surface", "#2a3c50"),
            ("surface-raised", "#34485e"),
            ("titlebar", "#1c2a38"),
            ("border", "#44556680"),
            ("accent", "#3a7bd5"),
            ("accent-fg", "#ffffff"),
            ("success", "#40b060"),
            ("warning", "#d0a020"),
            ("error", "#d04040"),
        ]);
        let t = resolve(&appearance("system", true), &look);
        assert!(t.dark);
        assert!(close(t.bg, hex("#203040")));
        assert!(close(t.panel, hex("#182430")));
        assert!(close(t.surface, hex("#2a3c50")));
        assert!(close(t.surface_2, hex("#34485e")));
        assert!(close(t.titlebar, hex("#1c2a38")));
        assert!(close(t.fg, hex("#f0f0f0")));
        assert!(close(t.accent, hex("#3a7bd5")));
        assert!(close(t.accent_on, hex("#ffffff")));
        assert!(close(t.success, hex("#40b060")));
        assert!(close(t.warn, hex("#d0a020")));
        assert!(close(t.danger, hex("#d04040")));
        // The border keeps its alpha; tints keep the theme's own alphas.
        assert!((t.border.alpha - 128.0 / 255.0).abs() < 1e-6);
        assert!((t.accent_tint.alpha - Theme::night().accent_tint.alpha).abs() < 1e-6);
        // The accent used as text reads on the background.
        assert!(contrast(t.accent_fg, t.bg) >= 4.5);
        // Muted text sits between the text and the background.
        assert!(luminance(t.muted) < luminance(t.fg) && luminance(t.muted) > luminance(t.bg));
    }

    #[test]
    fn a_light_palette_makes_a_light_theme_whatever_the_scheme_says() {
        let look = look_with(&[("bg", "#f4f1ec"), ("fg", "#202020")]);
        let t = resolve(&appearance("night", true), &look);
        assert!(!t.dark);
        assert!(close(t.bg, hex("#f4f1ec")));
        // Missing keys are derived, not taken from the brass palette.
        assert!(close(t.panel, hex("#f4f1ec")));
        assert!(t.surface != Theme::paper().surface);
        assert!(contrast(t.muted, t.bg) >= 3.0);
    }

    #[test]
    fn only_the_accent_changes_without_a_palette() {
        let mut look = SystemLook::default();
        look.set(APPEARANCE, "accent-color", &Item::Rgb(0.2, 0.4, 0.9));
        let t = resolve(&appearance("system", true), &look);
        assert_eq!(t.bg, Theme::night().bg);
        assert!(close(t.accent, Rgba::new(0.2, 0.4, 0.9, 1.0)));
        // The text on it is readable.
        assert!(contrast(t.accent_on, t.accent) >= 4.5);
        // Not following: still brass.
        assert_eq!(
            resolve(&appearance("system", false), &look).accent,
            Theme::night().accent
        );
    }
}
