// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Statistics: what this session moved, searched and shares.

use crate::theme::px;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement,
    StatefulInteractiveElement as _, Styled, div,
};

use super::common::{card, toolbar};
use crate::app::OrfApp;
use crate::fmt;
use crate::model::Command;
use crate::t;
use crate::theme::{Theme, ThemeExt as _, size};
use crate::widgets::{Button, Icon, TextExt, caps};

fn tile(title: String, value: String, detail: String, t: &Theme) -> gpui::Div {
    card(t)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(16.0))
        .w(px(260.0))
        .child(caps(title, t))
        .child(
            div()
                .serif()
                .text_size(px(size::XL))
                .text_color(t.fg)
                .child(value),
        )
        .child(
            div()
                .text_size(px(size::XS))
                .text_color(t.muted)
                .child(detail),
        )
}

impl OrfApp {
    pub(crate) fn render_stats(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let s = self.stats.clone();
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(t!("nav-stats")),
            )
            .child(div().flex_1())
            .child(
                Button::new("stats-refresh", t!("interests-refresh"))
                    .icon(Icon::Refresh)
                    .on_click(cx.listener(|app, _, _, _| {
                        app.send(Command::RefreshStatistics);
                    })),
            );
        let secs = u32::try_from(s.uptime_secs).unwrap_or(u32::MAX);
        let tiles = div()
            .flex()
            .flex_wrap()
            .gap(px(16.0))
            .p(px(20.0))
            .child(tile(
                t!("stats-downloaded"),
                fmt::bytes(s.downloaded_bytes),
                t!("stats-files", n = fmt::count(s.files_downloaded)),
                &t,
            ))
            .child(tile(
                t!("stats-uploaded"),
                fmt::bytes(s.uploaded_bytes),
                t!("stats-files", n = fmt::count(s.files_uploaded)),
                &t,
            ))
            .child(tile(
                t!("stats-searches"),
                fmt::count(s.searches),
                t!("stats-responses", n = fmt::count(s.responses)),
                &t,
            ))
            .child(tile(
                t!("stats-shared"),
                fmt::count(s.shared_files),
                t!("stats-folders", n = fmt::count(s.shared_folders)),
                &t,
            ))
            .child(tile(
                t!("stats-uptime"),
                fmt::duration(secs),
                t!("stats-session"),
                &t,
            ))
            .child(tile(
                t!("stats-messages"),
                fmt::count(s.messages_in),
                t!("stats-messages-hint"),
                &t,
            ));
        super::super::app::screen_root()
            .child(bar)
            .child(
                div()
                    .id("stats-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(tiles),
            )
            .into_any_element()
    }
}
