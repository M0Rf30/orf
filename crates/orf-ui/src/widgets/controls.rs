// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Switches, checkboxes, chips, segmented controls, selects and range sliders.

use std::cell::Cell;
use std::rc::Rc;

use crate::theme::px;
use gpui::{
    App, Bounds, ClickEvent, ElementId, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, relative,
};

use super::{Icon, TextExt, icon};
use crate::theme::{ThemeExt, metric, size};

type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// A 32x18 switch.
#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    on: bool,
    on_click: Option<Click>,
}

impl Switch {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            on_click: None,
        }
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .w(px(32.0))
            .h(px(18.0))
            .p(px(2.0))
            .rounded(px(9.0))
            .border_1()
            .cursor_pointer()
            .child(div().size(px(12.0)).rounded_full().bg(if self.on {
                t.accent_on
            } else {
                t.muted
            }));
        el = if self.on {
            el.bg(t.accent).border_color(t.accent).justify_end()
        } else {
            el.bg(t.surface_3)
                .border_color(t.border_strong)
                .justify_start()
        };
        if let Some(handler) = self.on_click {
            el = el.on_click(handler);
        }
        el
    }
}

/// A 16 px checkbox.
#[derive(IntoElement)]
pub struct Check {
    id: ElementId,
    on: bool,
    partial: bool,
    on_click: Option<Click>,
}

impl Check {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            partial: false,
            on_click: None,
        }
    }

    /// Some of what the box stands for is on: a dash in the box, when it is not fully on.
    pub fn partial(mut self, partial: bool) -> Self {
        self.partial = partial;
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

impl RenderOnce for Check {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(16.0))
            .rounded(px(4.0))
            .border_1()
            .cursor_pointer();
        el = if self.on {
            el.bg(t.accent)
                .border_color(t.accent)
                .child(icon(Icon::Check, 12.0, t.accent_on))
        } else if self.partial {
            el.bg(t.accent_tint_2).border_color(t.accent).child(icon(
                Icon::Minus,
                12.0,
                t.accent_fg,
            ))
        } else {
            el.bg(t.surface).border_color(t.border_strong)
        };
        if let Some(handler) = self.on_click {
            el = el.on_click(handler);
        }
        el
    }
}

/// A row of a facet or form: a control, a label and an optional count on the right.
pub fn option_row(
    control: impl IntoElement,
    label: impl Into<SharedString>,
    count: Option<String>,
    cx: &App,
) -> gpui::Div {
    let t = cx.theme();
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(26.0))
        .text_size(px(size::SM))
        .text_color(t.fg_2)
        .child(control)
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .children(count.map(|n| div().text_size(px(size::XS)).text_color(t.meta).child(n)))
}

/// A 24 px pill: a filter, a country, an interest.
#[derive(IntoElement)]
pub struct Chip {
    id: ElementId,
    label: SharedString,
    on: bool,
    removable: bool,
    on_click: Option<Click>,
}

impl Chip {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            on: false,
            removable: false,
            on_click: None,
        }
    }

    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    /// Draws a small x at the end.
    pub fn removable(mut self) -> Self {
        self.removable = true;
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

impl RenderOnce for Chip {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h(px(24.0))
            .px(px(8.0))
            .rounded_full()
            .border_1()
            .text_size(px(size::XS))
            .whitespace_nowrap()
            .cursor_pointer();
        el = if self.on {
            el.border_color(t.accent_fg)
                .text_color(t.accent_fg)
                .bg(t.accent_tint)
        } else {
            el.border_color(t.border).text_color(t.fg_2).bg(t.surface)
        };
        el = el.child(self.label);
        if self.removable {
            el = el.child(icon(Icon::X, 12.0, t.meta));
        }
        if let Some(handler) = self.on_click {
            el = el.on_click(handler);
        }
        el
    }
}

/// A segmented control: one item is on.
#[derive(IntoElement)]
pub struct Segmented {
    id: ElementId,
    items: Vec<(SharedString, Option<Icon>)>,
    selected: usize,
    on_select: Option<IndexHandler>,
}

impl Segmented {
    pub fn new(id: impl Into<ElementId>, selected: usize) -> Self {
        Self {
            id: id.into(),
            items: Vec::new(),
            selected,
            on_select: None,
        }
    }

    pub fn item(mut self, label: impl Into<SharedString>, icon: Option<Icon>) -> Self {
        self.items.push((label.into(), icon));
        self
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let mut root = div()
            .id(self.id.clone())
            .flex()
            .flex_none()
            .items_center()
            .p(px(2.0))
            .gap(px(2.0))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .rounded(px(metric::RADIUS_SM));
        for (index, (label, glyph)) in self.items.into_iter().enumerate() {
            let on = index == self.selected;
            let fg = if on { t.fg } else { t.muted };
            let mut item = div()
                .id(super::sub_id(&self.id, index))
                .flex()
                .items_center()
                .gap(px(6.0))
                .h(px(22.0))
                .px(px(10.0))
                .rounded(px(3.0))
                .text_size(px(size::XS))
                .medium()
                .text_color(fg)
                .cursor_pointer();
            if on {
                item = item.bg(t.surface_3);
            }
            if let Some(glyph) = glyph {
                item = item.child(icon(glyph, 14.0, fg));
            }
            item = item.child(label);
            if let Some(handler) = &self.on_select {
                let handler = handler.clone();
                item = item.on_click(move |_, window, cx| handler(index, window, cx));
            }
            root = root.child(item);
        }
        root
    }
}

/// A select-looking button: a label and a chevron; the caller opens the menu on click.
#[derive(IntoElement)]
pub struct Select {
    id: ElementId,
    label: SharedString,
    leading: Option<Icon>,
    width: Option<f32>,
    on_click: Option<Click>,
}

impl Select {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            leading: None,
            width: None,
            on_click: None,
        }
    }

    pub fn leading(mut self, icon: Icon) -> Self {
        self.leading = Some(icon);
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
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

impl RenderOnce for Select {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let hover = t.surface_2;
        let mut el = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h(px(metric::CONTROL))
            .px(px(8.0))
            .rounded(px(metric::RADIUS_SM))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_size(px(size::SM))
            .text_color(t.fg_2)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.bg(hover));
        if let Some(width) = self.width {
            el = el.w(px(width));
        }
        if let Some(i) = self.leading {
            el = el.child(icon(i, 14.0, t.meta));
        }
        el = el
            .child(div().flex_1().min_w_0().truncate().child(self.label))
            .child(icon(Icon::ChevDown, 14.0, t.meta));
        if let Some(handler) = self.on_click {
            el = el.on_click(handler);
        }
        el
    }
}

/// A two-handle range slider over `0.0..=1.0`.
#[derive(IntoElement)]
pub struct Range {
    id: ElementId,
    lo: f32,
    hi: f32,
    on_change: Option<RangeHandler>,
}

impl Range {
    pub fn new(id: impl Into<ElementId>, lo: f32, hi: f32) -> Self {
        Self {
            id: id.into(),
            lo,
            hi,
            on_change: None,
        }
    }

    pub fn on_change(
        mut self,
        handler: impl Fn(f32, f32, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

/// Which handle a pointer at `at` moves: the nearer one.
fn nearest_handle(lo: f32, hi: f32, at: f32) -> bool {
    (at - lo).abs() <= (at - hi).abs()
}

impl RenderOnce for Range {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
        let drag: Rc<Cell<Option<bool>>> = Rc::default();
        let (lo, hi) = (self.lo.clamp(0.0, 1.0), self.hi.clamp(0.0, 1.0));
        let handle = |at: f32| {
            div()
                .absolute()
                .top(px(3.0))
                .left(relative(at))
                .ml(px(-6.0))
                .size(px(12.0))
                .rounded_full()
                .bg(t.fg)
                .border_2()
                .border_color(t.accent)
        };
        let fraction = {
            let bounds = bounds.clone();
            move |x: Pixels| {
                let b = bounds.get();
                if b.size.width <= px(0.0) {
                    return 0.0;
                }
                ((x - b.origin.x) / b.size.width).clamp(0.0, 1.0)
            }
        };
        let mut root = div()
            .id(self.id)
            .relative()
            .h(px(18.0))
            .w_full()
            .cursor_pointer()
            .child(
                canvas(
                    {
                        let bounds = bounds.clone();
                        move |b, _, _| bounds.set(b)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .left_0()
                    .right_0()
                    .h(px(2.0))
                    .bg(t.string_track),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .h(px(2.0))
                    .left(relative(lo))
                    .w(relative((hi - lo).max(0.0)))
                    .bg(t.accent),
            )
            .child(handle(lo))
            .child(handle(hi));
        if let Some(on_change) = self.on_change {
            let (change_down, change_move) = (on_change.clone(), on_change);
            let (drag_down, drag_move) = (drag.clone(), drag);
            let (fraction_down, fraction_move) = (fraction.clone(), fraction);
            root = root
                .on_mouse_down(
                    MouseButton::Left,
                    move |event: &MouseDownEvent, window, cx| {
                        let at = fraction_down(event.position.x);
                        let low = nearest_handle(lo, hi, at);
                        drag_down.set(Some(low));
                        let (a, b) = if low {
                            (at.min(hi), hi)
                        } else {
                            (lo, at.max(lo))
                        };
                        change_down(a, b, window, cx);
                    },
                )
                .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                    let Some(low) = drag_move.get() else { return };
                    if !event.dragging() {
                        drag_move.set(None);
                        return;
                    }
                    let at = fraction_move(event.position.x);
                    let (a, b) = if low {
                        (at.min(hi), hi)
                    } else {
                        (lo, at.max(lo))
                    };
                    change_move(a, b, window, cx);
                });
        }
        root
    }
}

type IndexHandler = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type RangeHandler = Rc<dyn Fn(f32, f32, &mut Window, &mut App)>;

#[cfg(test)]
mod tests {
    use super::nearest_handle;

    #[test]
    fn the_nearer_handle_moves() {
        assert!(nearest_handle(0.2, 0.8, 0.1));
        assert!(!nearest_handle(0.2, 0.8, 0.9));
        assert!(nearest_handle(0.2, 0.8, 0.5));
    }
}
