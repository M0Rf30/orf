// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Interests: what you like, what the network recommends, and who is similar.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div,
};

use super::common::toolbar;
use crate::app::{OrfApp, Screen};
use crate::fmt;
use crate::model::{Command, Interests, ItemInsight, Recommendations, Scored};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, size};
use crate::widgets::{
    Button, Chip, EmptyState, Icon, IconButton, InputField, Spinner, TextExt, TextField, caps,
};

pub struct InterestsScreen {
    mine: Interests,
    recs: Option<Result<Recommendations, String>>,
    requested: bool,
    add: InputField,
    /// The item whose related items and users are shown, and what the server answered.
    selected: Option<(String, Option<Result<ItemInsight, String>>)>,
}

impl InterestsScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            mine: Interests::default(),
            recs: None,
            requested: false,
            add: InputField::new(cx),
            selected: None,
        }
    }

    pub fn likes(&self) -> &[String] {
        &self.mine.likes
    }

    pub fn on_interests(&mut self, mut interests: Interests) {
        // The server sends them in no particular order; the chips should not shuffle.
        interests
            .likes
            .sort_by_cached_key(|item| item.to_lowercase());
        interests
            .dislikes
            .sort_by_cached_key(|item| item.to_lowercase());
        self.mine = interests;
    }

    pub fn on_recommendations(&mut self, result: Result<Recommendations, String>) {
        self.recs = Some(result);
    }

    pub fn on_item_insight(&mut self, item: String, result: Result<ItemInsight, String>) {
        if let Some((selected, answer)) = &mut self.selected
            && *selected == item
        {
            *answer = Some(result);
        }
    }
}

impl OrfApp {
    pub(crate) fn render_interests(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        // Three columns need room; below that they follow one another on a page that scrolls.
        let stack = window.viewport_size().width < px(1200.0);
        if !self.interests.requested && self.conn.is_online() {
            self.interests.requested = true;
            self.send(Command::RefreshRecommendations);
        }
        let loading = self.interests.requested && self.interests.recs.is_none();
        let like = crate::app::act_on(cx, |app, _window, cx| app.add_interest(true, cx));
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(t!("nav-interests")),
            )
            .child(div().flex_1())
            .child(
                div().w(px(280.0)).child(
                    TextField::new(&self.interests.add)
                        .leading(Icon::Plus)
                        .placeholder(t!("interests-add-like"))
                        .on_submit(like),
                ),
            )
            .child(
                Button::new("add-dislike", t!("interests-dislike"))
                    .icon(Icon::Minus)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.add_interest(false, cx);
                    })),
            )
            .child(
                Button::new("refresh-recs", t!("interests-refresh"))
                    .icon(Icon::Refresh)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.interests.recs = None;
                        app.send(Command::RefreshRecommendations);
                        cx.notify();
                    })),
            );
        let likes = self.interests.mine.likes.clone();
        let dislikes = self.interests.mine.dislikes.clone();
        let chips = |items: &[String], like: bool, cx: &mut Context<Self>| {
            let id = if like { "like" } else { "dislike" };
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(items.iter().enumerate().map(|(i, item)| {
                    let item = item.clone();
                    let label = item.clone();
                    Chip::new((id, i), label).removable().on_click(cx.listener(
                        move |app, _, _, _| {
                            app.send(Command::RemoveInterest {
                                item: item.clone(),
                                like,
                            });
                        },
                    ))
                }))
        };
        let col_style = |c: gpui::Stateful<gpui::Div>| {
            let c = c.flex().flex_col().min_w_0();
            let c = if stack {
                c.flex_none().w_full()
            } else {
                c.h_full().overflow_y_scroll()
            };
            c.px(px(16.0)).py(px(14.0)).gap(px(10.0))
        };
        let left = col_style(
            div()
                .id("col-mine")
                .when(!stack, |c| c.w(px(340.0)).flex_none()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .child(caps(t!("interests-like"), &t))
                .child(div().flex_1())
                .child(
                    div()
                        .num()
                        .text_size(px(size::XS))
                        .text_color(t.meta)
                        .child(likes.len().to_string()),
                ),
        )
        .child(if likes.is_empty() {
            div()
                .text_color(t.muted)
                .child(t!("interests-none"))
                .into_any_element()
        } else {
            chips(&likes, true, cx).into_any_element()
        })
        .child(
            div()
                .pt(px(10.0))
                .child(caps(t!("interests-dislike-title"), &t)),
        )
        .child(if dislikes.is_empty() {
            div()
                .text_color(t.muted)
                .child(t!("interests-none"))
                .into_any_element()
        } else {
            chips(&dislikes, false, cx).into_any_element()
        })
        .when(!stack, |c| c.child(div().flex_1()))
        .child(
            super::common::card(&t)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(caps(t!("interests-public"), &t))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .text_size(px(size::SM))
                        .text_color(t.muted)
                        .child(t!("interests-public-body"))
                        .child(
                            div()
                                .id("change-prefs")
                                .ml(px(4.0))
                                .cursor_pointer()
                                .text_color(t.accent_fg)
                                .underline()
                                .child(t!("interests-change"))
                                .on_click(cx.listener(|app, _, _, cx| app.go(Screen::Prefs, cx))),
                        ),
                ),
        );
        let (middle, right): (AnyElement, AnyElement) = match &self.interests.recs {
            None if loading => {
                let w = div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .text_color(t.muted)
                    .child(Spinner::new("recs-spin", 16.0, t.accent))
                    .child(t!("interests-loading"));
                (w.into_any_element(), div().into_any_element())
            }
            None => {
                let msg = div().flex().flex_1().items_center().justify_center().child(
                    EmptyState::new(t!("interests-offline")).body(t!("interests-offline-body")),
                );
                (msg.into_any_element(), div().into_any_element())
            }
            Some(Err(error)) => {
                let msg = div().flex().flex_1().items_center().justify_center().child(
                    EmptyState::new(t!("interests-failed"))
                        .icon(Icon::Alert, true)
                        .body(error.clone()),
                );
                (msg.into_any_element(), div().into_any_element())
            }
            Some(Ok(recs)) => {
                let recs = recs.clone();
                let middle = col_style(div().id("col-recs").when(!stack, |c| c.flex_1()))
                    .child(caps(t!("interests-recommended"), &t))
                    .child(self.scored_list(&recs.recommended, "rec", &t, cx))
                    .child(div().pt(px(12.0)).child(caps(t!("interests-global"), &t)))
                    .child(self.scored_list(&recs.global, "glob", &t, cx))
                    .when(!recs.unrecommended.is_empty(), |c| {
                        c.child(
                            div()
                                .pt(px(12.0))
                                .child(caps(t!("interests-unrecommended"), &t)),
                        )
                        .child(self.scored_list(
                            &recs.unrecommended,
                            "unrec",
                            &t,
                            cx,
                        ))
                    })
                    .into_any_element();
                let max = recs
                    .similar_users
                    .iter()
                    .map(|(_, w)| *w)
                    .max()
                    .unwrap_or(1)
                    .max(1);
                let mut users = div().flex().flex_col();
                for (i, (user, weight)) in recs.similar_users.iter().enumerate() {
                    users = users.child(self.user_row(
                        ("similar", i),
                        user,
                        Some((*weight, max)),
                        &t,
                        cx,
                    ));
                }
                let right = col_style(
                    div()
                        .id("col-similar")
                        .when(!stack, |c| c.w(px(300.0)).flex_none()),
                )
                .child(caps(t!("interests-similar"), &t))
                .child(if recs.similar_users.is_empty() {
                    div()
                        .text_color(t.muted)
                        .child(t!("interests-none-similar"))
                        .into_any_element()
                } else {
                    users.into_any_element()
                })
                .child(self.item_panel(&t, cx))
                .into_any_element();
                (middle, right)
            }
        };
        let divider = || {
            if stack {
                div().h(px(1.0)).w_full().flex_none().bg(t.border_soft)
            } else {
                div().w(px(1.0)).h_full().bg(t.border_soft)
            }
        };
        let columns = div()
            .id("interests-columns")
            .flex()
            .flex_1()
            .min_h_0()
            .when(stack, |d| d.flex_col().overflow_y_scroll())
            .child(left)
            .child(divider())
            .child(middle)
            .child(divider())
            .child(right);
        super::super::app::screen_root()
            .child(bar)
            .child(columns)
            .into_any_element()
    }

    fn scored_list(
        &self,
        items: &[Scored],
        id: &'static str,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let max = items
            .iter()
            .map(|s| s.score.unsigned_abs())
            .max()
            .unwrap_or(1)
            .max(1);
        let mut list = div().flex().flex_col();
        for (i, item) in items.iter().enumerate() {
            let q = item.item.clone();
            let like = item.item.clone();
            let find = item.item.clone();
            list = list.child(
                div()
                    .id((id, i))
                    .group("scored")
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(40.0))
                    .border_b_1()
                    .border_color(t.border_soft)
                    .cursor_pointer()
                    .text_color(t.fg)
                    .hover(|s| s.text_color(t.accent_fg))
                    .child(div().flex_1().min_w_0().truncate().child(item.item.clone()))
                    .child(
                        IconButton::new((id, 2000 + i), Icon::Search)
                            .small()
                            .tooltip(t!("interests-search-this"))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.start_search(&find, false, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new((id, 1000 + i), Icon::Heart)
                            .small()
                            .tooltip(t!("interests-like-this"))
                            .on_click(cx.listener(move |app, _, _, _| {
                                app.send(Command::AddInterest {
                                    item: like.clone(),
                                    like: true,
                                });
                            })),
                    )
                    .child(score_bar(item.score.unsigned_abs() as f32 / max as f32, t))
                    .child(
                        div()
                            .w(px(44.0))
                            .text_right()
                            .num()
                            .text_size(px(size::SM))
                            .text_color(t.fg_2)
                            .child(compact(item.score)),
                    )
                    .on_click(cx.listener(move |app, _, _, cx| app.select_item(&q, cx))),
            );
        }
        if items.is_empty() {
            list = list.child(div().text_color(t.muted).child(t!("interests-none-recs")));
        }
        list.into_any_element()
    }

    fn select_item(&mut self, item: &str, cx: &mut Context<Self>) {
        self.interests.selected = Some((item.to_owned(), None));
        self.send(Command::ItemInsight {
            item: item.to_owned(),
        });
        cx.notify();
    }

    /// One user with the ways to act on them: open the profile, browse, message.
    fn user_row(
        &self,
        id: (&'static str, usize),
        user: &str,
        weight: Option<(u32, u32)>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (name, browse, message) = (user.to_owned(), user.to_owned(), user.to_owned());
        let (tag, n) = id;
        let mut row = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(40.0))
            .border_b_1()
            .border_color(t.border_soft)
            .cursor_pointer()
            .hover(|s| s.text_color(t.accent_fg))
            .text_color(t.fg)
            .child(div().flex_1().min_w_0().truncate().child(user.to_owned()))
            .child(
                IconButton::new((tag, 3000 + n), Icon::Browse)
                    .small()
                    .tooltip(t!("menu-browse"))
                    .on_click(
                        cx.listener(move |app, _, window, cx| app.open_browse(&browse, window, cx)),
                    ),
            )
            .child(
                IconButton::new((tag, 4000 + n), Icon::Chat)
                    .small()
                    .tooltip(t!("menu-message"))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(crate::app::Act::Message(message.clone()), window, cx)
                    })),
            );
        if let Some((weight, max)) = weight {
            row = row.child(score_bar(weight as f32 / max as f32, t)).child(
                div()
                    .w(px(40.0))
                    .text_right()
                    .num()
                    .text_size(px(size::SM))
                    .text_color(t.fg_2)
                    .child(fmt::count(u64::from(weight))),
            );
        }
        row.on_click(cx.listener(move |app, _, _, cx| app.open_user(&name, cx)))
    }

    /// Related items and users for the item picked in the recommendations.
    fn item_panel(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some((item, answer)) = &self.interests.selected else {
            return div().into_any_element();
        };
        let body: AnyElement = match answer {
            None => div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_color(t.muted)
                .child(Spinner::new("item-spin", 16.0, t.accent))
                .child(t!("interests-loading"))
                .into_any_element(),
            Some(Err(error)) => div()
                .text_color(t.muted)
                .child(error.clone())
                .into_any_element(),
            Some(Ok(found)) => {
                let related = self.scored_list(&found.recommendations, "rel", t, cx);
                let mut users = div().flex().flex_col();
                for (i, user) in found.users.iter().enumerate() {
                    users = users.child(self.user_row(("fan", i), user, None, t, cx));
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(related)
                    .child(div().pt(px(8.0)).child(caps(t!("interests-item-users"), t)))
                    .child(if found.users.is_empty() {
                        div()
                            .text_color(t.muted)
                            .child(t!("interests-none-similar"))
                            .into_any_element()
                    } else {
                        users.into_any_element()
                    })
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pt(px(16.0))
            .child(caps(t!("interests-related", item = item.clone()), t))
            .child(body)
            .into_any_element()
    }

    fn add_interest(&mut self, like: bool, cx: &mut Context<Self>) {
        let item = self.interests.add.text(cx).trim().to_lowercase();
        if item.is_empty() {
            return;
        }
        self.interests.add.clear(cx);
        self.send(Command::AddInterest { item, like });
    }
}

fn compact(n: i32) -> String {
    let abs = n.unsigned_abs();
    if abs >= 1000 {
        format!("{:.1}k", f64::from(n) / 1000.0).replace(".0k", "k")
    } else {
        n.to_string()
    }
}

/// The small brass line next to a score: 40 px wide, as long as `fraction`.
fn score_bar(fraction: f32, t: &Theme) -> gpui::Div {
    div()
        .relative()
        .flex_none()
        .w(px(40.0))
        .h(px(2.0))
        .bg(t.string_track)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(40.0 * fraction.clamp(0.05, 1.0)))
                .bg(t.accent),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn scores_read_short() {
        assert_eq!(super::compact(9400), "9.4k");
        assert_eq!(super::compact(41_000), "41k");
        assert_eq!(super::compact(880), "880");
    }
}
