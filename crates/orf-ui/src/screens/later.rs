// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Streams and Automation: the shell and the empty state, until their milestones land.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, relative};

use super::common::{card, scroll_area, toolbar};
use crate::app::{OrfApp, Screen};
use crate::fmt;
use crate::model::{Command, Player, StreamRow};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, size};
use crate::widgets::{Badge, Button, EmptyState, Icon, TextExt, Tone};
use orf_api::v1::StreamState;

impl OrfApp {
    fn later_screen(
        &mut self,
        title: String,
        empty: EmptyState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(title),
            )
            .child(Badge::new(t!("later-badge")).tone(Tone::Plain));
        super::super::app::screen_root()
            .child(bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(empty),
            )
            .into_any_element()
    }

    pub(crate) fn render_streams(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let bar = toolbar(&t).child(
            div()
                .serif()
                .text_size(px(size::LG))
                .text_color(t.fg)
                .child(t!("nav-streams")),
        );
        if self.streams.is_empty() {
            let empty = EmptyState::new(t!("streams-empty-title"))
                .lyre()
                .body(t!("streams-empty-body"))
                .action(
                    Button::new("streams-find", t!("streams-find"))
                        .primary()
                        .icon(Icon::Search)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.go(Screen::Search, cx);
                        })),
                );
            return super::super::app::screen_root()
                .child(bar)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(empty),
                )
                .into_any_element();
        }
        let mut cards = div().flex().flex_col().gap(px(12.0)).p(px(16.0));
        let rows = self.streams.clone();
        for (ix, row) in rows.iter().enumerate() {
            cards = cards.child(stream_card(ix, row, &t, cx));
        }
        super::super::app::screen_root()
            .child(bar)
            .child(scroll_area("streams-scroll", cards))
            .into_any_element()
    }

    pub(crate) fn render_automation(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let empty = EmptyState::new(t!("automation-empty-title"))
            .lyre()
            .body(t!("automation-empty-body"))
            .action(
                Button::new("automation-wish", t!("nav-wishlist"))
                    .icon(Icon::Star)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.go(Screen::Wishlist, cx);
                    })),
            );
        self.later_screen(t!("nav-automation"), empty, cx)
    }
}

/// The buffer string: what is on disk is filled, a gap is not yet, and the bead sits at the
/// frontier of what plays without waiting.
fn buffer_string(row: &StreamRow, t: &Theme) -> gpui::Div {
    let info = &row.info;
    let size = info.size.max(1) as f32;
    let mut track = div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(4.0))
        .rounded(px(2.0))
        .bg(t.string_track);
    for &(start, end) in &info.ranges {
        track = track.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(start as f32 / size))
                .w(relative(end.saturating_sub(start) as f32 / size))
                .rounded(px(2.0))
                .bg(if info.state == StreamState::Complete {
                    t.success
                } else {
                    t.accent
                }),
        );
    }
    if info.state == StreamState::Running {
        let at = (info.buffered as f32 / size).clamp(0.0, 1.0);
        track = track.child(
            div()
                .absolute()
                .top(px(-4.0))
                .left(relative(at))
                .size(px(12.0))
                .rounded_full()
                .bg(t.accent),
        );
    }
    track
}

fn stream_card(ix: usize, row: &StreamRow, t: &Theme, cx: &mut Context<OrfApp>) -> AnyElement {
    let info = &row.info;
    let (state, tone) = match info.state {
        StreamState::Queued => (t!("streams-state-queued"), Tone::Remote),
        StreamState::Running if !info.progressive => (t!("streams-state-held"), Tone::Warn),
        StreamState::Running => (t!("streams-state-running"), Tone::Ok),
        StreamState::Complete => (t!("streams-state-complete"), Tone::Ok),
        StreamState::Failed => (t!("streams-state-failed"), Tone::Bad),
        StreamState::Cancelled | StreamState::Unknown => {
            (t!("streams-state-cancelled"), Tone::Plain)
        }
    };
    let name = fmt::file_name(&info.path).to_owned();
    let folder = fmt::folder_name(fmt::folder(&info.path)).to_owned();
    let (id, url) = (info.id.clone(), row.url.clone());
    let done = info.state == StreamState::Complete;
    let live = matches!(info.state, StreamState::Queued | StreamState::Running);
    let open = |ix2: usize, label: String, player: Player, id: String| {
        Button::new(("streams-open", ix * 4 + ix2), label)
            .small()
            .on_click(cx.listener(move |app, _, _, _| {
                app.send(Command::StreamOpen {
                    id: id.clone(),
                    player,
                });
            }))
    };
    let keep_id = id.clone();
    let discard_id = id.clone();
    let mut facts = format!(
        "{} · {} / {}",
        info.user,
        fmt::bytes(info.buffered),
        fmt::bytes(info.size)
    );
    if info.speed > 0 {
        facts.push_str(&format!(" · {}", fmt::speed(info.speed)));
    }
    card(t)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(16.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .serif()
                                .text_size(px(size::LG))
                                .text_color(t.fg)
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .text_size(px(size::XS))
                                .text_color(t.muted)
                                .truncate()
                                .child(folder),
                        ),
                )
                .child(Badge::new(state).tone(tone)),
        )
        .child(buffer_string(row, t))
        .child(
            div()
                .num()
                .text_size(px(size::XS))
                .text_color(t.muted)
                .child(facts),
        )
        .when_some(info.error.clone(), |el, error| {
            el.child(
                div()
                    .text_size(px(size::XS))
                    .text_color(t.danger)
                    .child(error),
            )
        })
        .child(
            div()
                .text_size(px(size::XS))
                .text_color(t.meta)
                .truncate()
                .child(url),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(
                    open(0, t!("streams-play"), Player::Default, id.clone())
                        .primary()
                        .icon(Icon::Play),
                )
                // aulos and rmpd are programs of the desktop: a page cannot reach them.
                .when(!cfg!(target_arch = "wasm32"), |el| {
                    el.child(open(1, t!("streams-play-aulos"), Player::Aulos, id.clone()))
                        .child(open(2, t!("streams-add-rmpd"), Player::Rmpd, id))
                })
                .child(
                    Button::new(("streams-keep", ix), t!("streams-keep"))
                        .small()
                        .icon(Icon::Save)
                        .disabled(!done || info.kept.is_some())
                        .on_click(cx.listener(move |app, _, _, _| {
                            app.send(Command::StreamKeep {
                                id: keep_id.clone(),
                            });
                        })),
                )
                .child(
                    Button::new(("streams-discard", ix), t!("streams-discard"))
                        .small()
                        .ghost()
                        .danger()
                        .icon(Icon::Trash)
                        .disabled(!live && !done)
                        .on_click(cx.listener(move |app, _, _, _| {
                            app.send(Command::StreamCancel {
                                id: discard_id.clone(),
                            });
                        })),
                ),
        )
        .into_any_element()
}
