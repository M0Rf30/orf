// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The list of keyboard shortcuts, opened with Ctrl+/.

use crate::theme::px;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, relative,
};

use crate::app::OrfApp;
use crate::t;
use crate::theme::{ThemeExt as _, metric, size};
use crate::widgets::{Icon, IconButton, TextExt as _, caps, kbd};

/// Keys (written out the way the key caps read) and what they do.
type Shortcut = (&'static [&'static str], String);

fn sections() -> Vec<(String, Vec<Shortcut>)> {
    vec![
        (
            t!("shortcuts-general"),
            vec![
                (&["Ctrl+K", "Ctrl+F"], t!("sc-search")),
                (&["Ctrl+,"], t!("sc-prefs")),
                (&["Ctrl+T"], t!("sc-theme")),
                (&["Ctrl+=", "Ctrl+-"], t!("sc-zoom")),
                (&["Ctrl+0"], t!("sc-zoom-reset")),
                (&["Ctrl+/"], t!("sc-help")),
                (&["Esc"], t!("sc-escape")),
                (&["Ctrl+Q"], t!("sc-quit")),
            ],
        ),
        (
            t!("shortcuts-search"),
            vec![
                (&["Ctrl+W"], t!("sc-close-tab")),
                (&["Ctrl+Tab"], t!("sc-next-tab")),
            ],
        ),
        (
            t!("shortcuts-transfers"),
            vec![
                (&["Click"], t!("sc-click")),
                (&["Ctrl+Click"], t!("sc-ctrl-click")),
                (&["Shift+Click"], t!("sc-shift-click")),
                (&["↑", "↓"], t!("sc-arrows")),
                (&["Shift+↑", "Shift+↓"], t!("sc-arrows-range")),
                (&["Space"], t!("sc-space")),
                (&["Ctrl+A"], t!("sc-select-all")),
                (&["Del"], t!("sc-delete")),
                (&["Shift+Del"], t!("sc-shift-delete")),
                (&["Enter"], t!("sc-enter")),
                (&["Esc"], t!("sc-clear")),
            ],
        ),
    ]
}

impl OrfApp {
    pub(crate) fn render_shortcuts(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let columns = sections().into_iter().map(|(title, rows)| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .w(px(270.0))
                .child(caps(title, &t))
                .children(rows.into_iter().map(|(keys, label)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w_0().text_color(t.fg_2).child(label))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .gap(px(4.0))
                                .children(keys.iter().map(|key| kbd(*key, &t))),
                        )
                }))
        });
        div()
            .id("shortcuts-dialog")
            .flex()
            .flex_col()
            .w(px(640.0))
            .max_w(relative(0.94))
            .max_h(relative(0.9))
            .bg(t.surface_2)
            .border_1()
            .border_color(t.border_strong)
            .rounded(px(metric::RADIUS_LG))
            .shadow(t.shadow_dialog.boxes())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(16.0))
                    .h(px(48.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::MD))
                            .text_color(t.fg)
                            .child(t!("shortcuts-title")),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new("shortcuts-close", Icon::X)
                            .tooltip(t!("shortcuts-close"))
                            .on_click(cx.listener(|app, _, _, cx| app.close_overlay(cx))),
                    ),
            )
            .child(
                div()
                    .id("shortcuts-body")
                    .flex()
                    .flex_wrap()
                    .gap(px(20.0))
                    .p(px(16.0))
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(columns),
            )
            .into_any_element()
    }
}
