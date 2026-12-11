// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Badges, keycaps, caps labels, dots, avatars and the cover placeholder.

use crate::theme::px;
use gpui::{
    Div, FontWeight, IntoElement, ParentElement, RenderOnce, Rgba, SharedString, Styled, Window,
    div, linear_color_stop, linear_gradient,
};

use super::{Icon, TextExt, icon};
use crate::theme::{Theme, ThemeExt, font_mono, metric, size};

/// What a badge says: a quality tier or a state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    /// Lossy, high quality (`--q-high-*`).
    Neutral,
    Lossless,
    /// Low quality: an outlined tag.
    Low,
    Ok,
    Warn,
    Bad,
    Remote,
    /// An outlined, muted tag.
    Plain,
}

/// A 18 px tag with uppercase micro text.
#[derive(IntoElement)]
pub struct Badge {
    text: SharedString,
    tone: Tone,
    dot: bool,
}

impl Badge {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            tone: Tone::Neutral,
            dot: false,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// A 6 px state dot before the text.
    pub fn dot(mut self) -> Self {
        self.dot = true;
        self
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let t = cx.theme();
        let (bg, fg, outlined) = match self.tone {
            Tone::Neutral => (Some(t.q_high_bg), t.q_high_fg, false),
            Tone::Lossless => (Some(t.q_lossless_bg), t.q_lossless_fg, false),
            Tone::Low => (None, t.q_low_fg, true),
            Tone::Ok => (Some(t.success_tint), t.success, false),
            Tone::Warn => (Some(t.warn_tint), t.warn, false),
            Tone::Bad => (Some(t.danger_tint), t.danger, false),
            Tone::Remote => (Some(t.remote_tint), t.remote, false),
            Tone::Plain => (None, t.muted, true),
        };
        let mut el = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .h(px(18.0))
            .px(px(6.0))
            .rounded(px(metric::RADIUS_XS))
            .text_size(px(size::MICRO))
            .line_height(px(18.0))
            .strong()
            .text_color(fg)
            .whitespace_nowrap();
        if let Some(bg) = bg {
            el = el.bg(bg);
        }
        if outlined {
            el = el.border_1().border_color(t.border_strong);
        }
        if self.dot {
            el = el.child(dot(fg, 6.0));
        }
        el.child(self.text.to_uppercase())
    }
}

/// A round state dot.
pub fn dot(color: Rgba, diameter: f32) -> Div {
    div()
        .flex_none()
        .size(px(diameter))
        .rounded_full()
        .bg(color)
}

/// A keyboard hint in a bordered box.
pub fn kbd(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(5.0))
        .h(px(16.0))
        .rounded(px(4.0))
        .border_1()
        .border_b_2()
        .border_color(t.border_strong)
        .text_color(t.muted)
        .font_family(font_mono())
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(size::MICRO))
        .line_height(px(14.0))
        .child(text.into())
}

/// A small uppercase label with spaced letters.
pub fn caps(text: impl Into<SharedString>, t: &Theme) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(px(size::MICRO))
        .medium()
        .text_color(t.muted)
        .child(text.to_uppercase())
}

/// A two-letter country code in mono.
pub fn cc_label(code: &str, t: &Theme) -> Div {
    div()
        .flex_none()
        .mono()
        .text_size(px(size::MICRO))
        .text_color(t.meta)
        .child(code.to_uppercase())
}

/// A round avatar with the first letter of a name.
#[derive(IntoElement)]
pub struct Avatar {
    name: SharedString,
    diameter: f32,
    serif: bool,
}

impl Avatar {
    pub fn new(name: impl Into<SharedString>) -> Self {
        Self {
            name: name.into(),
            diameter: 24.0,
            serif: false,
        }
    }

    pub fn size(mut self, diameter: f32) -> Self {
        self.diameter = diameter;
        self
    }

    /// The large profile avatar draws its letter in Fraunces.
    pub fn serif(mut self) -> Self {
        self.serif = true;
        self
    }
}

impl RenderOnce for Avatar {
    fn render(self, _window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let t = cx.theme();
        let letter = self
            .name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        let el = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(self.diameter))
            .rounded_full()
            .border_1()
            .border_color(t.border_strong)
            .bg(linear_gradient(
                135.0,
                linear_color_stop(t.surface_3, 0.0),
                linear_color_stop(t.surface_2, 1.0),
            ))
            .text_color(t.fg);
        if self.serif {
            el.serif().text_size(px(self.diameter * 0.4))
        } else {
            el.text_size(px((self.diameter * 0.46).max(size::MICRO)))
                .strong()
        }
        .child(letter)
    }
}

/// The folder cover placeholder: a gradient tile with a music note.
#[derive(IntoElement)]
pub struct Cover {
    side: f32,
    radius: f32,
}

impl Cover {
    pub fn new(side: f32) -> Self {
        Self {
            side,
            radius: if side >= 72.0 { metric::RADIUS_MD } else { 5.0 },
        }
    }
}

impl RenderOnce for Cover {
    fn render(self, _window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        let t = cx.theme();
        let color: Rgba = crate::theme::alpha(t.meta, 0.7);
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(self.side))
            .rounded(px(self.radius))
            .border_1()
            .border_color(t.border)
            .bg(linear_gradient(
                135.0,
                linear_color_stop(t.cover_a, 0.0),
                linear_color_stop(t.cover_b, 1.0),
            ))
            .child(icon(Icon::Music, self.side * 0.5, color))
    }
}
