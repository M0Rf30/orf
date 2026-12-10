// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Pieces several screens share.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div,
};

use crate::theme::{FONT_DISPLAY, Theme, metric, size};
use crate::widgets::{Icon, TextExt, icon};

/// The active index after the tab at `removed` left a list that now holds `len` tabs: the
/// active tab stays selected; closing the active tab selects its neighbour. `None` once empty.
pub fn active_after_remove(active: Option<usize>, removed: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let active = active.unwrap_or(0);
    Some(if removed < active {
        active - 1
    } else {
        active.min(len - 1)
    })
}

/// The bar at the top of a screen: 44 px, wraps when narrow.
pub fn toolbar(t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .min_h(px(metric::TOOLBAR))
        .px(px(12.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(t.border)
}

/// A page title in Fraunces.
pub fn page_title(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .font_family(FONT_DISPLAY)
        .font_weight(gpui::FontWeight(450.0))
        .text_size(px(size::MD + 2.0))
        .text_color(t.fg)
        .child(text.into())
}

/// A small muted line of text.
pub fn fine(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .text_size(px(size::XS))
        .text_color(t.muted)
        .child(text.into())
}

/// A label above a form field.
pub fn label(text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .text_size(px(size::XS))
        .medium()
        .text_color(t.muted)
        .child(text.into())
}

/// Tabs: 34 px high, the active one has a brass line under it.
pub fn tab(id: impl Into<gpui::ElementId>, on: bool, t: &Theme) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(12.0))
        .cursor_pointer()
        .text_size(px(size::SM))
        .medium()
        .text_color(if on { t.fg } else { t.muted })
        .border_b_2()
        .border_color(if on {
            t.accent
        } else {
            crate::theme::alpha(t.accent, 0.0)
        })
        .max_w(px(220.0))
        .when(!on, |el| el.hover(|s| s.text_color(t.fg)))
}

/// A square close "x" of a tab.
pub fn tab_close(id: impl Into<gpui::ElementId>, t: &Theme) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(16.0))
        .rounded(px(3.0))
        .child(icon(Icon::X, 12.0, t.meta))
        .hover(|s| s.bg(t.surface_3))
}

/// A card: surface, 1 px border, 8 px corners.
pub fn card(t: &Theme) -> Div {
    div()
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .rounded(px(metric::RADIUS_MD))
}

/// Fills a flexible area with `child`, scrolling vertically.
pub fn scroll_area(id: impl Into<gpui::ElementId>, child: impl IntoElement) -> AnyElement {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(child)
        .into_any_element()
}

/// Gives `list` `count` rows without throwing the scroll position away.
pub fn reset_keep(list: &gpui::ListState, count: usize) {
    let top = list.logical_scroll_top();
    list.reset(count);
    if top.item_ix < count {
        list.scroll_to(top);
    }
}
