// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Buttons: text buttons with an optional icon, and 28 px icon buttons.

use crate::theme::px;
use gpui::{
    App, ClickEvent, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div,
};

use super::icon::icon_hover;
use super::{Icon, TextExt};
use crate::theme::{ThemeExt, metric, size};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ButtonKind {
    #[default]
    Default,
    /// The one brass button of a screen.
    Primary,
    Ghost,
    Danger,
}

type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<Icon>,
    kind: ButtonKind,
    small: bool,
    large: bool,
    full: bool,
    disabled: bool,
    on_click: Option<Handler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: Some(label.into()),
            icon: None,
            kind: ButtonKind::Default,
            small: false,
            large: false,
            full: false,
            disabled: false,
            on_click: None,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn primary(self) -> Self {
        self.kind(ButtonKind::Primary)
    }

    pub fn ghost(self) -> Self {
        self.kind(ButtonKind::Ghost)
    }

    pub fn danger(self) -> Self {
        self.kind(ButtonKind::Danger)
    }

    /// The 24 px size.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// The 40 px size with 14 px text.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// As wide as the parent.
    pub fn full(mut self) -> Self {
        self.full = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let (fg, bg, border, hover_bg, hover_fg) = match self.kind {
            ButtonKind::Default => (t.fg, None, t.border_strong, t.surface_2, t.fg),
            ButtonKind::Primary => (
                t.accent_on,
                Some(t.accent),
                t.accent,
                t.accent_hover,
                t.accent_on,
            ),
            ButtonKind::Ghost => (
                t.muted,
                None,
                crate::theme::alpha(t.border, 0.0),
                t.surface_2,
                t.fg,
            ),
            ButtonKind::Danger => (t.danger, None, t.danger, t.surface_2, t.danger),
        };
        let mut el = div()
            .id(self.id)
            .group("btn")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .h(px(if self.small {
                24.0
            } else if self.large {
                40.0
            } else {
                metric::CONTROL
            }))
            .px(px(if self.small { 8.0 } else { 12.0 }))
            .rounded(px(metric::RADIUS_SM))
            .border_1()
            .border_color(border)
            .text_color(fg)
            .text_size(px(if self.small {
                size::XS
            } else if self.large {
                size::BASE
            } else {
                size::SM
            }))
            .line_height(px(16.0))
            .whitespace_nowrap()
            .ui();
        if self.full {
            el = el.w_full();
        }
        el = if self.kind == ButtonKind::Primary {
            el.strong()
        } else {
            el.medium()
        };
        if let Some(bg) = bg {
            el = el.bg(bg);
        }
        if self.disabled {
            // Flat and dim: no border and no colour to invite a click, as a disabled ghost.
            el = el.opacity(0.45).cursor_default();
            if self.kind != ButtonKind::Primary {
                el = el
                    .border_color(crate::theme::alpha(t.border, 0.0))
                    .text_color(t.muted);
            }
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(|s| s.opacity(0.85));
            if let Some(handler) = self.on_click {
                el = el.on_click(handler);
            }
        }
        if let Some(i) = self.icon {
            el = el.child(icon_hover(
                i,
                if self.small { 14.0 } else { 16.0 },
                fg,
                "btn",
                hover_fg,
            ));
        }
        el.children(self.label)
    }
}

/// A 28 px square icon button.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: Icon,
    on: bool,
    small: bool,
    tooltip: Option<SharedString>,
    on_click: Option<Handler>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon: Icon) -> Self {
        Self {
            id: id.into(),
            icon,
            on: false,
            small: false,
            tooltip: None,
            on_click: None,
        }
    }

    /// Pressed look (`.on`).
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    /// 24 px.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let (surface_2, fg) = (t.surface_2, t.fg);
        let side = if self.small { 24.0 } else { metric::CONTROL };
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(side))
            .rounded(px(metric::RADIUS_SM))
            .cursor_pointer()
            .text_color(if self.on { t.fg } else { t.muted })
            .hover(move |s| s.bg(surface_2).text_color(fg))
            .group("iconbtn")
            .child(icon_hover(
                self.icon,
                if self.small { 14.0 } else { 16.0 },
                if self.on { t.fg } else { t.muted },
                "iconbtn",
                t.fg,
            ));
        if self.on {
            el = el.bg(t.surface_3);
        }
        if let Some(text) = self.tooltip {
            el = el.tooltip(super::feedback::tip(text));
        }
        if let Some(handler) = self.on_click {
            el = el.on_click(handler);
        }
        el
    }
}
