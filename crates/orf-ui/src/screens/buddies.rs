// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The buddy pane on the right of Interests and Private Chat.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div,
};

use crate::app::{OrfApp, Screen};
use crate::model::{Buddy, Command, Presence};
use crate::t;
use crate::theme::{ThemeExt as _, metric, size};
use crate::widgets::{Avatar, Icon, IconButton, InputField, TextExt, TextField, caps, dot, icon};

pub struct BuddyPane {
    add: InputField,
}

impl BuddyPane {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            add: InputField::new(cx),
        }
    }
}

impl OrfApp {
    fn buddy_note(&self, buddy: &Buddy) -> String {
        if !buddy.note.is_empty() {
            return buddy.note.clone();
        }
        match self.presence.get(&buddy.name).copied().unwrap_or_default() {
            Presence::Online => t!("presence-online"),
            Presence::Away => t!("presence-away"),
            Presence::Offline => match buddy.last_seen {
                Some(at) => t!("buddy-last-seen", date = crate::fmt::date(at)),
                None => t!("presence-offline"),
            },
        }
    }

    fn buddy_row(
        &self,
        id: &'static str,
        ix: usize,
        buddy: &Buddy,
        trusted_row: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let presence = self.presence.get(&buddy.name).copied().unwrap_or_default();
        let color = match presence {
            Presence::Online => Some(t.success),
            Presence::Away => Some(t.warn),
            Presence::Offline => None,
        };
        let name = buddy.name.clone();
        let note = if trusted_row {
            t!("buddy-trusted-note")
        } else {
            self.buddy_note(buddy)
        };
        div()
            .id((id, ix))
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_h(px(40.0))
            .px(px(12.0))
            .py(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(t.surface_2))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(Avatar::new(buddy.name.clone()).size(28.0))
                    .when_some(color.filter(|_| !trusted_row), |el, c| {
                        el.child(
                            div().absolute().right(px(-1.0)).bottom(px(-1.0)).child(
                                div()
                                    .size(px(11.0))
                                    .rounded_full()
                                    .bg(c)
                                    .border_2()
                                    .border_color(t.surface),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .medium()
                            .text_color(t.fg)
                            .child(buddy.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(note),
                    ),
            )
            .when(trusted_row, |el| el.child(icon(Icon::Lock, 14.0, t.muted)))
            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _, cx| {
                let entries = app.user_menu(&name);
                app.open_menu(ev.position(), entries, cx);
            }))
            .into_any_element()
    }

    pub(crate) fn render_buddy_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let online = self
            .buddies
            .iter()
            .filter(|b| {
                self.presence.get(&b.name).copied().unwrap_or_default() != Presence::Offline
            })
            .count();
        let add = self.buddy_pane.add.clone();
        let submit = crate::app::act_on(cx, |app, _window, cx| {
            let user = app.buddy_pane.add.text(cx).trim().to_owned();
            if !user.is_empty() {
                app.buddy_pane.add.clear(cx);
                app.send(Command::AddBuddy { user });
            }
        });
        let _ = window;
        let mut pane = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(metric::BUDDIES))
            .h_full()
            .bg(t.surface)
            .overflow_hidden()
            .border_l_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(metric::TABS))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(caps(t!("buddies-title"), &t))
                    .child(
                        div()
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(t!("buddies-online", n = online as i64)),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new("buddy-add", Icon::Plus)
                            .small()
                            .tooltip(t!("buddies-add"))
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.buddy_pane.add.focus(window, cx);
                            })),
                    ),
            )
            .child(
                div().flex_none().px(px(12.0)).py(px(8.0)).child(
                    TextField::new(&add)
                        .leading(Icon::Search)
                        .placeholder(t!("buddies-add"))
                        .on_submit(submit),
                ),
            );
        let mut list = div()
            .id("buddy-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let buddies = self.buddies.clone();
        for (i, b) in buddies.iter().enumerate() {
            list = list.child(self.buddy_row("buddy", i, b, false, cx));
        }
        let trusted: Vec<&Buddy> = buddies.iter().filter(|b| b.trusted).collect();
        if !trusted.is_empty() {
            list = list.child(
                div()
                    .px(px(12.0))
                    .pt(px(14.0))
                    .pb(px(6.0))
                    .child(caps(t!("buddies-trusted"), &t)),
            );
            for (i, b) in trusted.into_iter().enumerate() {
                list = list.child(self.buddy_row("trusted", i, b, true, cx));
            }
        }
        if buddies.is_empty() {
            list = list.child(
                div()
                    .p(px(16.0))
                    .text_size(px(size::SM))
                    .text_color(t.muted)
                    .child(t!("buddies-empty")),
            );
        }
        pane = pane.child(list).child(
            div()
                .id("ignored-footer")
                .flex_none()
                .px(px(12.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(t.border)
                .cursor_pointer()
                .child(caps(
                    t!(
                        "buddies-ignored",
                        n = (self.lists.ignored.len() + self.lists.banned.len()) as i64
                    ),
                    &t,
                ))
                .on_click(cx.listener(|app, _, _, cx| app.go(Screen::Prefs, cx))),
        );
        let _ = dot;
        pane.into_any_element()
    }
}
