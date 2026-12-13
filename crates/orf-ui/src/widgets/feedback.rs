// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Banners, empty states, skeletons, spinners, toasts and tooltips.

use std::time::Duration;

use crate::theme::px;
use gpui::{
    Animation, AnimationExt as _, AnyElement, AnyView, App, AppContext as _, Div, ElementId,
    IntoElement, ParentElement, Render, RenderOnce, SharedString, Styled, Transformation, Window,
    div, ease_in_out, radians, relative,
};

use super::{Icon, TextExt, icon};
use crate::theme::{Theme, ThemeExt, size};

struct Tip {
    text: SharedString,
}

impl Render for Tip {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(5.0))
            .bg(t.surface_3)
            .border_1()
            .border_color(t.border_strong)
            .text_color(t.fg)
            .ui()
            .text_size(px(size::XS))
            .child(self.text.clone())
    }
}

/// A tooltip builder for `.tooltip(...)`.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_window, cx| {
        let text = text.clone();
        cx.new(|_| Tip { text }).into()
    }
}

/// A message strip under a toolbar.
#[derive(IntoElement)]
pub struct Banner {
    tone: super::Tone,
    icon: Icon,
    children: Vec<AnyElement>,
    actions: Vec<AnyElement>,
}

impl Banner {
    /// `tone`: `Warn` (the default look), `Bad`, `Remote` or `Ok`.
    pub fn new(tone: super::Tone, icon: Icon) -> Self {
        Self {
            tone,
            icon,
            children: Vec::new(),
            actions: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for Banner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let (bg, accent) = match self.tone {
            super::Tone::Bad => (t.danger_tint, t.danger),
            super::Tone::Remote => (t.remote_tint, t.remote),
            super::Tone::Ok => (t.success_tint, t.success),
            _ => (t.warn_tint, t.warn),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .px(px(12.0))
            .py(px(8.0))
            .bg(bg)
            .border_b_1()
            .border_color(t.border)
            .text_size(px(size::SM))
            .text_color(t.fg)
            .child(icon(self.icon, 16.0, accent))
            // A block, not a flex row: text in a flex row keeps its one-line width and runs
            // under the actions when the window narrows; in a block it wraps.
            .child(div().flex_1().min_w_0().children(self.children))
            .children(self.actions)
    }
}

/// The orf mark (title bar, first run): the frame in `body`, the string in `string`.
pub fn mark(side: f32, body: gpui::Rgba, string: gpui::Rgba) -> Div {
    div()
        .relative()
        .flex_none()
        .size(px(side))
        .child(icon(Icon::MarkBody, side, body).absolute().top_0().left_0())
        .child(
            icon(Icon::MarkString, side, string)
                .absolute()
                .top_0()
                .left_0(),
        )
}

/// The lyre drawing as two mask layers: the frame in `body`, the string in `string`.
pub fn lyre(side: f32, body: gpui::Rgba, string: gpui::Rgba) -> Div {
    div()
        .relative()
        .flex_none()
        .size(px(side))
        .child(icon(Icon::LyreBody, side, body).absolute().top_0().left_0())
        .child(
            icon(Icon::LyreString, side, string)
                .absolute()
                .top_0()
                .left_0(),
        )
}

/// A centred empty or error state: an optional lyre, a serif title, a body and actions.
#[derive(IntoElement)]
pub struct EmptyState {
    lyre: bool,
    icon: Option<(Icon, bool)>,
    title: SharedString,
    body: Option<AnyElement>,
    actions: Vec<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            lyre: false,
            icon: None,
            title: title.into(),
            body: None,
            actions: Vec::new(),
        }
    }

    pub fn lyre(mut self) -> Self {
        self.lyre = true;
        self
    }

    /// A 20 px icon above the title, in the danger colour when `bad`.
    pub fn icon(mut self, icon: Icon, bad: bool) -> Self {
        self.icon = Some((icon, bad));
        self
    }

    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let pad = if crate::app::is_phone(window) {
            16.0
        } else {
            32.0
        };
        let mut el = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .p(px(pad));
        if self.lyre {
            el = el.child(
                div()
                    .mb(px(6.0))
                    .child(lyre(120.0, t.string_track, t.string_track)),
            );
        }
        if let Some((glyph, bad)) = self.icon {
            el = el.child(icon(glyph, 20.0, if bad { t.danger } else { t.meta }));
        }
        el = el.child(
            div()
                .serif()
                // Centred inside its own full-width box: gpui aligns text within the width it was
                // measured against, so a box that shrinks to its text would be centred twice and
                // sit off to the right once the window narrows.
                .w_full()
                .text_center()
                .text_size(px(size::XL))
                .line_height(relative(1.15))
                .text_color(t.fg)
                .child(self.title),
        );
        if let Some(body) = self.body {
            el = el.child(
                div()
                    .w_full()
                    .max_w(px(420.0))
                    .text_center()
                    .text_size(px(size::BASE))
                    .line_height(relative(1.5))
                    .text_color(t.muted)
                    .child(body),
            );
        }
        if !self.actions.is_empty() {
            el = el.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .mt(px(6.0))
                    .children(self.actions),
            );
        }
        el
    }
}

/// A pulsing placeholder block.
#[derive(IntoElement)]
pub struct Skeleton {
    id: ElementId,
    width: Option<f32>,
    height: f32,
    fraction: Option<f32>,
}

impl Skeleton {
    pub fn new(id: impl Into<ElementId>, width: f32, height: f32) -> Self {
        Self {
            id: id.into(),
            width: Some(width),
            height,
            fraction: None,
        }
    }

    /// A width as a fraction of the parent.
    pub fn fraction(mut self, fraction: f32) -> Self {
        self.fraction = Some(fraction);
        self.width = None;
        self
    }
}

impl RenderOnce for Skeleton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let el = div()
            .flex_none()
            .h(px(self.height))
            .rounded(px(3.0))
            .bg(t.surface_2);
        let el = match (self.width, self.fraction) {
            (Some(width), _) => el.w(px(width)),
            (_, Some(f)) => el.w(relative(f)),
            _ => el.w_full(),
        };
        el.with_animation(
            self.id,
            Animation::new(Duration::from_millis(1400))
                .repeat()
                .with_easing(ease_in_out),
            |el, t| el.opacity(0.45 + 0.55 * (1.0 - (2.0 * t - 1.0).abs())),
        )
    }
}

/// A rotating ring for "working".
#[derive(IntoElement)]
pub struct Spinner {
    id: ElementId,
    side: f32,
    color: gpui::Rgba,
}

impl Spinner {
    pub fn new(id: impl Into<ElementId>, side: f32, color: gpui::Rgba) -> Self {
        Self {
            id: id.into(),
            side,
            color,
        }
    }
}

impl RenderOnce for Spinner {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        icon(Icon::Spinner, self.side, self.color).with_animation(
            self.id,
            Animation::new(Duration::from_millis(800)).repeat(),
            |svg, t| {
                svg.with_transformation(Transformation::rotate(radians(t * std::f32::consts::TAU)))
            },
        )
    }
}

/// The toast: a message with an icon, bottom right.
#[derive(IntoElement)]
pub struct Toast {
    icon: Icon,
    message: SharedString,
}

impl Toast {
    pub fn new(icon: Icon, message: impl Into<SharedString>) -> Self {
        Self {
            icon,
            message: message.into(),
        }
    }
}

impl RenderOnce for Toast {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t: &Theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(14.0))
            .py(px(10.0))
            .max_w(px(380.0))
            .rounded(px(crate::theme::metric::RADIUS_MD))
            .bg(t.surface_2)
            .shadow(t.shadow_pop.boxes())
            .text_color(t.fg)
            .text_size(px(size::SM))
            .child(icon(self.icon, 16.0, t.accent_fg))
            .child(div().min_w_0().child(self.message))
    }
}
