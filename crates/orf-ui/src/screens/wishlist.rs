// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wishlist: searches to repeat, and the dialog that adds one.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, uniform_list,
};

use super::common::toolbar;
use super::selection::{Mark, RowId, SelRow, Selection};
use super::transfers::decorate;
use crate::app::{Act, MenuEntry, OrfApp, Overlay};
use crate::fmt;
use crate::model::{Command, Wish};
use crate::t;
use crate::theme::{ThemeExt as _, size};
use crate::widgets::{
    Button, Column, EmptyState, Icon, IconButton, InputField, TextExt, TextField, body_row,
    header_row,
};

pub struct WishScreen {
    filter: InputField,
    add: InputField,
    /// The selected wishes, by their search text.
    sel: Selection,
    /// The wishes shown, in order, for the selection to walk.
    nav: Vec<SelRow>,
}

impl WishScreen {
    pub fn sel_is_empty(&self) -> bool {
        self.sel.is_empty()
    }

    pub fn sel_clear(&mut self) {
        self.sel.clear();
    }

    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            filter: InputField::new(cx),
            add: InputField::new(cx),
            sel: Selection::default(),
            nav: Vec::new(),
        }
    }
}

/// "just now", "4 min ago", "3 h ago", or the date.
fn ago(then: i64, now: i64) -> String {
    let secs = (now - then).max(0);
    match secs {
        0..=59 => t!("ago-now"),
        60..=3599 => t!("ago-minutes", n = secs / 60),
        3600..=86_399 => t!("ago-hours", n = secs / 3600),
        _ => fmt::date(then),
    }
}

impl OrfApp {
    pub(crate) fn render_wishlist(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        let filter = self.wishlist.filter.text(cx).to_lowercase();
        let wishes: Vec<Wish> = self
            .wishes
            .iter()
            .filter(|w| filter.is_empty() || w.query.to_lowercase().contains(&filter))
            .cloned()
            .collect();
        self.wishlist.nav = wishes
            .iter()
            .map(|w| SelRow {
                id: RowId::Item(w.query.clone()),
                keys: vec![w.query.clone()],
            })
            .collect();
        self.wishlist.sel.retain_in(&self.wishlist.nav);
        if self.wishlist.nav.len() >= 3 && self.seed.take_pose(6).is_some() {
            let w = &mut self.wishlist;
            w.sel.click(&w.nav, 0);
            w.sel.extend(&w.nav, 2);
        }
        let selected = self.wishlist.sel.len();
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(t!("nav-wishlist")),
            )
            .child(
                div()
                    .num()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(t!("wish-count", n = self.wishes.len() as i64)),
            )
            .child(div().flex_1())
            .when(selected > 0, |el| {
                el.child(
                    div()
                        .text_size(px(size::SM))
                        .text_color(t.fg_2)
                        .child(t!("xfer-selected", n = selected as i64)),
                )
                .child(
                    Button::new("wish-remove-selected", t!("wish-remove"))
                        .icon(Icon::Trash)
                        .on_click(cx.listener(|app, _, _, cx| app.wish_remove_selected(cx))),
                )
                .child(
                    Button::new("wish-clear-selection", t!("xfer-clear-selection"))
                        .ghost()
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.wishlist.sel.clear();
                            cx.notify();
                        })),
                )
            })
            .child(
                div().w(px(240.0)).child(
                    TextField::new(&self.wishlist.filter)
                        .leading(Icon::Search)
                        .placeholder(t!("wish-filter")),
                ),
            )
            .child(
                Button::new("add-wish", t!("wish-add"))
                    .primary()
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.overlay = Overlay::AddWish;
                        app.wishlist.add.focus(window, cx);
                        cx.notify();
                    })),
            );
        let mut root = super::super::app::screen_root().child(bar);
        if self.wishes.is_empty() {
            return root
                .child(
                    div().flex().flex_1().items_center().justify_center().child(
                        EmptyState::new(t!("wish-empty-title"))
                            .lyre()
                            .body(t!("wish-empty-body"))
                            .action(
                                Button::new("wish-empty-add", t!("wish-add-a"))
                                    .primary()
                                    .icon(Icon::Plus)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.overlay = Overlay::AddWish;
                                        app.wishlist.add.focus(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
                )
                .into_any_element();
        }
        // On a phone there is room for the search and its buttons only.
        let cols = if phone {
            vec![
                Column::fixed("", 20.0),
                Column::fill(t!("wish-col-search"), 1.6).sorted(),
                Column::fixed("", 150.0),
            ]
        } else {
            vec![
                Column::fixed("", 20.0),
                Column::fill(t!("wish-col-search"), 1.6).sorted(),
                Column::fixed(t!("wish-col-every"), 90.0),
                Column::fixed(t!("wish-col-last"), 110.0),
                Column::fixed("", 200.0),
            ]
        };
        let n = wishes.len();
        root = root.child(header_row(&cols, &t));
        let now = fmt::now_secs();
        let t2 = t.clone();
        root = root.child(
            uniform_list(
                "wishes",
                n,
                cx.processor(move |app, range: std::ops::Range<usize>, _window, cx| {
                    let t = t2.clone();
                    range
                        .filter_map(|ix| {
                            let w = wishes.get(ix)?;
                            let q = w.query.clone();
                            let (q1, q2, q3) = (q.clone(), q.clone(), q.clone());
                            let enabled = w.enabled;
                            let last = if !w.enabled {
                                div().text_color(t.warn).child(t!("wish-paused"))
                            } else {
                                div().text_color(t.muted).child(match w.last_searched {
                                    Some(at) => ago(at, now),
                                    None => t!("wish-never"),
                                })
                            };
                            let mut cells: Vec<AnyElement> = vec![
                                IconButton::new(
                                    ("wish-star", ix),
                                    if enabled { Icon::StarFill } else { Icon::Star },
                                )
                                .small()
                                .on(enabled)
                                .tooltip(if enabled {
                                    t!("wish-pause")
                                } else {
                                    t!("wish-resume")
                                })
                                .on_click(cx.listener(move |app, _, _, _| {
                                    app.send(Command::SetWishEnabled {
                                        query: q1.clone(),
                                        enabled: !enabled,
                                    });
                                }))
                                .into_any_element(),
                                div()
                                    .id(("wish-query", ix))
                                    .text_color(t.fg)
                                    .truncate()
                                    .tooltip(crate::widgets::tip(w.query.clone()))
                                    .child(w.query.clone())
                                    .into_any_element(),
                                div()
                                    .text_color(t.muted)
                                    .child(t!("wish-manual"))
                                    .into_any_element(),
                                last.into_any_element(),
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(4.0))
                                    .w_full()
                                    .child(
                                        Button::new(("wish-run", ix), t!("wish-search-now"))
                                            .small()
                                            .icon(Icon::Search)
                                            .on_click(cx.listener(move |app, _, window, cx| {
                                                app.start_search(&q2, false, window, cx)
                                            })),
                                    )
                                    .child(
                                        IconButton::new(("wish-more", ix), Icon::Dots)
                                            .tooltip(t!("tip-more"))
                                            .on_click(cx.listener(
                                                move |app, ev: &gpui::ClickEvent, _, cx| {
                                                    let entries = vec![
                                                        MenuEntry::new(
                                                            Icon::Auto,
                                                            t!("wish-want"),
                                                            Act::WantWish(q3.clone()),
                                                        ),
                                                        MenuEntry::new(
                                                            Icon::Copy,
                                                            t!("wish-copy"),
                                                            Act::Copy(q3.clone()),
                                                        ),
                                                        MenuEntry::separator(),
                                                        MenuEntry::new(
                                                            Icon::Trash,
                                                            t!("wish-remove"),
                                                            Act::RemoveWish(q3.clone()),
                                                        )
                                                        .danger(),
                                                    ];
                                                    app.open_menu(ev.position(), entries, cx);
                                                },
                                            )),
                                    )
                                    .into_any_element(),
                            ];
                            if phone {
                                cells.drain(2..4);
                            }
                            let (mark, cursor) = match app.wishlist.nav.get(ix) {
                                Some(row) => (
                                    app.wishlist.sel.mark(row),
                                    app.wishlist.sel.is_cursor(&row.id),
                                ),
                                None => (Mark::None, false),
                            };
                            let row =
                                body_row(&cols, cells, &t)
                                    .id(("wish", ix))
                                    .on_click(cx.listener(
                                        move |app, ev: &gpui::ClickEvent, window, cx| {
                                            window.focus(&app.focus, cx);
                                            let m = ev.modifiers();
                                            let w = &mut app.wishlist;
                                            if m.shift {
                                                w.sel.extend(&w.nav, ix);
                                            } else if m.control || m.platform {
                                                w.sel.toggle(&w.nav, ix);
                                            } else {
                                                w.sel.click(&w.nav, ix);
                                            }
                                            cx.notify();
                                        },
                                    ));
                            Some(decorate(row, mark, cursor, &t).into_any_element())
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .min_h_0(),
        );
        root.into_any_element()
    }

    /// Removes the selected wishes.
    fn wish_remove_selected(&mut self, cx: &mut Context<Self>) {
        let queries: Vec<String> = self.wishlist.sel.keys().cloned().collect();
        if queries.is_empty() {
            return;
        }
        let n = queries.len() as i64;
        for query in queries {
            self.send(Command::RemoveWish { query });
        }
        self.wishlist.sel.clear();
        self.toast(Icon::Trash, t!("toast-wishes-removed", n = n), cx);
        cx.notify();
    }

    /// The keys of the list: the arrows, Space, Ctrl+A, Delete and Delete; Esc is the app's.
    pub(crate) fn wishlist_key(
        &mut self,
        ev: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.wishlist.filter.is_focused(window, cx) {
            return;
        }
        let m = ev.keystroke.modifiers;
        if m.alt || m.platform {
            return;
        }
        let w = &mut self.wishlist;
        match (ev.keystroke.key.as_str(), m.control) {
            ("down" | "up", false) => {
                let delta = if ev.keystroke.key == "down" { 1 } else { -1 };
                w.sel.step(&w.nav, delta, m.shift);
            }
            ("space", false) => w.sel.toggle_cursor(&w.nav),
            ("a", true) => w.sel.all(&w.nav),
            ("delete", false) => self.wish_remove_selected(cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The dialog of the Add a wish overlay.
    pub(crate) fn render_add_wish(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let submit = crate::app::act_on(cx, |app, _window, cx| app.submit_wish(cx));
        let submit_btn = crate::app::act_on(cx, |app, _window, cx| app.submit_wish(cx));
        let cancel = crate::app::act_on(cx, |app, _window, cx| app.close_overlay(cx));
        div()
            .id("add-wish-dialog")
            .flex()
            .flex_col()
            .w(px(460.0))
            .bg(t.surface_2)
            .border_1()
            .border_color(t.border_strong)
            .rounded(px(crate::theme::metric::RADIUS_LG))
            .shadow(t.shadow_dialog.boxes())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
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
                            .child(t!("wish-add-a")),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new("wish-close", Icon::X)
                            .tooltip(t!("shortcuts-close"))
                            .on_click(cx.listener(|app, _, _, cx| app.close_overlay(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .p(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(super::common::label(t!("wish-search-label"), &t))
                            .child(
                                TextField::new(&self.wishlist.add)
                                    .large()
                                    .placeholder(t!("wish-search-placeholder"))
                                    .on_submit(submit),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(size::SM))
                            .text_color(t.muted)
                            .child(t!("wish-hint")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        Button::new("wish-cancel", t!("cancel"))
                            .on_click(move |_, window, cx| cancel(window, cx)),
                    )
                    .child(
                        Button::new("wish-save", t!("wish-add"))
                            .primary()
                            .on_click(move |_, window, cx| submit_btn(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn submit_wish(&mut self, cx: &mut Context<Self>) {
        let query = self.wishlist.add.text(cx).trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.wishlist.add.clear(cx);
        self.overlay = Overlay::None;
        self.send(Command::AddWish { query });
        self.toast(Icon::Star, t!("toast-wish-added"), cx);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recent_runs_read_as_minutes() {
        assert_eq!(super::ago(100, 130), "just now");
        assert_eq!(super::ago(0, 4 * 60 + 5), "4 min ago");
        assert_eq!(super::ago(0, 3 * 3600 + 5), "3 h ago");
    }
}
