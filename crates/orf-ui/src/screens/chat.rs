// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Chat Rooms and Private Chat.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, list, uniform_list,
};

use super::common::toolbar;
use crate::app::{Act, OrfApp};
use crate::fmt;
use crate::model::{ChatTarget, Command, Presence, PrivateMessage, RoomChange, RoomEntry};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, size};
use crate::widgets::{
    Avatar, Banner, Button, Column, EmptyState, Icon, IconButton, InputField, TextExt, TextField,
    Tone, body_row, caps, header_row, icon,
};

const KEEP: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Normal,
    Mine,
    System,
}

#[derive(Clone)]
struct Line {
    /// Unix seconds.
    at: i64,
    user: String,
    text: String,
    kind: Kind,
}

struct Log {
    lines: Vec<Line>,
    list: ListState,
}

impl Log {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            list: ListState::new(0, ListAlignment::Bottom, px(800.0)),
        }
    }

    fn push(&mut self, line: Line) {
        self.lines.push(line);
        self.list
            .splice(self.lines.len() - 1..self.lines.len() - 1, 1);
        if self.lines.len() > KEEP {
            self.lines.remove(0);
            self.list.splice(0..1, 0);
        }
    }
}

struct Room {
    name: String,
    users: Vec<String>,
    log: Log,
    unread: u32,
    mentioned: bool,
}

struct Conversation {
    user: String,
    log: Log,
    unread: u32,
}

pub struct ChatScreen {
    rooms: Vec<Room>,
    directory: Vec<RoomEntry>,
    active_room: Option<usize>,
    /// Shows the list of every room instead of a conversation.
    show_directory: bool,
    convs: Vec<Conversation>,
    active_conv: Option<usize>,
    room_find: InputField,
    user_filter: InputField,
    room_input: InputField,
    pm_find: InputField,
    pm_input: InputField,
    /// The window is a phone's: lists and conversations take turns on the one column.
    phone: bool,
    /// On a phone: the room (or the directory) is open, not the list of rooms.
    room_detail: bool,
    /// On a phone: the conversation is open, not the list of conversations.
    conv_detail: bool,
}

impl ChatScreen {
    /// Measures the lines again, after the scale changed.
    pub fn remeasure(&mut self) {
        let logs = self
            .rooms
            .iter()
            .map(|r| &r.log)
            .chain(self.convs.iter().map(|c| &c.log));
        for log in logs {
            super::common::reset_keep(&log.list, log.lines.len());
        }
    }

    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            rooms: Vec::new(),
            directory: Vec::new(),
            active_room: None,
            show_directory: false,
            convs: Vec::new(),
            active_conv: None,
            room_find: InputField::new(cx),
            user_filter: InputField::new(cx),
            room_input: InputField::new(cx),
            pm_find: InputField::new(cx),
            pm_input: InputField::new(cx),
            phone: false,
            room_detail: false,
            conv_detail: false,
        }
    }

    pub fn joined_count(&self) -> usize {
        self.rooms.len()
    }

    /// Unread private messages.
    pub fn unread(&self) -> u32 {
        self.convs.iter().map(|c| c.unread).sum()
    }

    fn room_ix(&self, name: &str) -> Option<usize> {
        self.rooms.iter().position(|r| r.name == name)
    }

    /// Opens a joined room, as clicking it in the list does.
    pub fn open_room(&mut self, name: &str) {
        if let Some(at) = self.room_ix(name) {
            self.active_room = Some(at);
            self.show_directory = false;
            self.room_detail = true;
        }
    }

    pub fn open_private(&mut self, user: &str) {
        let at = match self.convs.iter().position(|c| c.user == user) {
            Some(at) => at,
            None => {
                self.convs.push(Conversation {
                    user: user.to_owned(),
                    log: Log::new(),
                    unread: 0,
                });
                self.convs.len() - 1
            }
        };
        self.active_conv = Some(at);
        self.conv_detail = true;
    }

    pub fn on_private(&mut self, message: PrivateMessage, showing: bool) {
        let user = message.user.clone();
        let at = match self.convs.iter().position(|c| c.user == user) {
            Some(at) => at,
            None => {
                self.convs.push(Conversation {
                    user: user.clone(),
                    log: Log::new(),
                    unread: 0,
                });
                if self.active_conv.is_none() {
                    self.active_conv = Some(self.convs.len() - 1);
                }
                self.convs.len() - 1
            }
        };
        let active = showing && self.active_conv == Some(at);
        let Some(conv) = self.convs.get_mut(at) else {
            return;
        };
        if !message.mine && !active {
            conv.unread += 1;
        }
        conv.log.push(Line {
            at: message.at,
            user: if message.mine {
                String::new()
            } else {
                message.user
            },
            text: message.text,
            kind: if message.mine {
                Kind::Mine
            } else {
                Kind::Normal
            },
        });
    }

    pub fn on_room(&mut self, change: RoomChange) {
        let now = crate::fmt::now_secs();
        match change {
            RoomChange::List(mut rooms) => {
                rooms.sort_by(|a, b| b.users.cmp(&a.users).then_with(|| a.name.cmp(&b.name)));
                self.directory = rooms;
            }
            RoomChange::Joined { room, users } => {
                let at = match self.room_ix(&room) {
                    Some(at) => at,
                    None => {
                        self.rooms.push(Room {
                            name: room.clone(),
                            users: Vec::new(),
                            log: Log::new(),
                            unread: 0,
                            mentioned: false,
                        });
                        self.rooms.len() - 1
                    }
                };
                if let Some(r) = self.rooms.get_mut(at) {
                    r.log.push(Line {
                        at: now,
                        user: String::new(),
                        text: t!("chat-joined", room = room, n = users.len() as i64),
                        kind: Kind::System,
                    });
                    r.users = users;
                    r.users.sort_by_key(|u| u.to_lowercase());
                }
                if self.active_room.is_none() || self.show_directory {
                    self.active_room = Some(at);
                    self.show_directory = false;
                }
            }
            RoomChange::Left { room } => {
                if let Some(at) = self.room_ix(&room) {
                    self.rooms.remove(at);
                    self.active_room =
                        super::common::active_after_remove(self.active_room, at, self.rooms.len());
                }
            }
            RoomChange::Message { room, user, text } => {
                if let Some(at) = self.room_ix(&room) {
                    let active = self.active_room == Some(at) && !self.show_directory;
                    if let Some(r) = self.rooms.get_mut(at) {
                        if !active {
                            r.unread += 1;
                        }
                        r.log.push(Line {
                            at: now,
                            user,
                            text,
                            kind: Kind::Normal,
                        });
                    }
                }
            }
            RoomChange::UserJoined { room, user } => {
                if let Some(r) = self.room_ix(&room).and_then(|at| self.rooms.get_mut(at)) {
                    if !r.users.contains(&user) {
                        r.users.push(user.clone());
                        r.users.sort_by_key(|u| u.to_lowercase());
                    }
                    r.log.push(Line {
                        at: now,
                        user: String::new(),
                        text: t!("chat-user-joined", user = user),
                        kind: Kind::System,
                    });
                }
            }
            RoomChange::UserLeft { room, user } => {
                if let Some(r) = self.room_ix(&room).and_then(|at| self.rooms.get_mut(at)) {
                    r.users.retain(|u| *u != user);
                    r.log.push(Line {
                        at: now,
                        user: String::new(),
                        text: t!("chat-user-left", user = user),
                        kind: Kind::System,
                    });
                }
            }
        }
    }
}

impl OrfApp {
    fn chat_line(&self, line: &Line, me: &str, t: &Theme, ix: usize) -> AnyElement {
        let mention = line.kind == Kind::Normal
            && !me.is_empty()
            && line.text.to_lowercase().contains(&me.to_lowercase());
        let is_buddy = self.buddies.iter().any(|b| b.name == line.user);
        let (name, color) = match line.kind {
            Kind::Mine => (me.to_owned(), t.chat_self),
            Kind::System => (String::new(), t.chat_system),
            Kind::Normal => (
                line.user.clone(),
                if is_buddy { t.chat_buddy } else { t.fg },
            ),
        };
        let system = line.kind == Kind::System;
        let phone = self.chat.phone;
        let time = div()
            .flex_none()
            .when(!phone, |el| el.w(px(36.0)))
            .num()
            .text_size(px(size::SM))
            .text_color(t.meta)
            .child(fmt::hhmm(line.at));
        let nick = div()
            .flex_none()
            .when(!phone, |el| el.w(px(132.0)).text_right())
            .truncate()
            .medium()
            .text_color(color)
            .child(name);
        let text = div()
            .flex_1()
            .min_w_0()
            .text_color(if system { t.chat_system } else { t.fg })
            .when(system, |el| el.text_size(px(size::SM)))
            .child(line.text.clone());
        let row = div()
            .id(("line", ix))
            .relative()
            .flex()
            .w_full()
            .when(!phone, |el| el.items_start().gap(px(12.0)))
            .when(phone, |el| el.flex_col().gap(px(1.0)))
            .px(px(12.0))
            .py(px(if phone { 4.0 } else { 2.0 }))
            .text_size(px(size::BASE))
            .line_height(px(21.0))
            .when(mention, |el| {
                el.bg(t.chat_mention_tint).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.0))
                        .bg(t.accent),
                )
            });
        if phone {
            row.child(div().flex().gap(px(8.0)).child(nick).child(time))
                .child(text)
                .into_any_element()
        } else {
            // A system line has no name: the text takes the width the name column would hold.
            row.child(time)
                .when(!system, |el| el.child(nick))
                .child(text)
                .into_any_element()
        }
    }

    /// The phone's way back from a conversation to the list.
    pub(crate) fn chat_back(
        &self,
        id: &'static str,
        label: String,
        t: &Theme,
        back: impl Fn(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h(px(40.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(t.border)
            .cursor_pointer()
            .text_size(px(size::SM))
            .medium()
            .text_color(t.muted)
            .hover(|s| s.text_color(t.fg))
            .child(icon(Icon::ArrowLeft, 16.0, t.muted))
            .child(label)
            .on_click(cx.listener(move |app, _, _, cx| {
                back(app);
                cx.notify();
            }))
            .into_any_element()
    }

    pub(crate) fn render_rooms(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        self.chat.phone = phone;
        let find = self.chat.room_find.text(cx).to_lowercase();
        let joined: Vec<(usize, String, usize, u32, bool)> = self
            .chat
            .rooms
            .iter()
            .enumerate()
            .filter(|(_, r)| find.is_empty() || r.name.to_lowercase().contains(&find))
            .map(|(i, r)| (i, r.name.clone(), r.users.len(), r.unread, r.mentioned))
            .collect();
        if let Some(at) = self.chat.active_room
            && !self.chat.show_directory
            && let Some(r) = self.chat.rooms.get_mut(at)
        {
            r.unread = 0;
        }
        let mut left = div()
            .flex()
            .flex_col()
            .when(!phone, |el| {
                el.flex_none()
                    .w(px(224.0))
                    .h_full()
                    .border_r_1()
                    .border_color(t.border)
            })
            .when(phone, |el| el.flex_1().min_h_0())
            .child(
                div().flex_none().p(px(8.0)).child(
                    TextField::new(&self.chat.room_find)
                        .leading(Icon::Search)
                        .placeholder(t!("chat-find-room")),
                ),
            )
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .child(caps(t!("chat-joined-rooms"), &t)),
            );
        let mut rooms = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .id("room-list")
            .overflow_y_scroll();
        for (i, name, users, unread, mention) in joined {
            let on = self.chat.active_room == Some(i) && !self.chat.show_directory;
            rooms = rooms.child(
                div()
                    .id(("room", i))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(32.0))
                    .px(px(12.0))
                    .cursor_pointer()
                    .text_size(px(size::SM))
                    .text_color(if on { t.fg } else { t.fg_2 })
                    .when(on, |el| {
                        el.bg(t.surface_3).child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(6.0))
                                .bottom(px(6.0))
                                .w(px(2.0))
                                .bg(t.accent),
                        )
                    })
                    .when(!on, |el| el.hover(|s| s.bg(t.surface_2)))
                    .child(icon(
                        Icon::Hash,
                        14.0,
                        if mention { t.accent_fg } else { t.meta },
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(if unread > 0 {
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .min_w(px(18.0))
                            .h(px(18.0))
                            .px(px(5.0))
                            .rounded_full()
                            .bg(t.accent)
                            .text_color(t.accent_on)
                            .text_size(px(size::MICRO))
                            .medium()
                            .child(unread.to_string())
                    } else {
                        div()
                            .num()
                            .text_size(px(size::XS))
                            .text_color(t.meta)
                            .child(fmt::count(users as u64))
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.chat.active_room = Some(i);
                        app.chat.show_directory = false;
                        app.chat.room_detail = true;
                        cx.notify();
                    })),
            );
        }
        left = left.child(rooms).child(
            div()
                .flex_none()
                .p(px(12.0))
                .border_t_1()
                .border_color(t.border)
                .child(
                    Button::new(
                        "browse-rooms",
                        t!(
                            "chat-browse-rooms",
                            n = fmt::count(self.chat.directory.len() as u64)
                        ),
                    )
                    .full()
                    .icon(Icon::Hash)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.chat.show_directory = true;
                        cx.notify();
                    })),
                ),
        );
        let centre = if self.chat.show_directory || self.chat.active_room.is_none() {
            self.room_directory(&t, cx)
        } else {
            self.room_view(&t, cx)
        };
        let mut root = if phone {
            if self.chat.room_detail || self.chat.show_directory {
                let back = self.chat_back(
                    "rooms-back",
                    t!("nav-rooms"),
                    &t,
                    |app| {
                        app.chat.room_detail = false;
                        app.chat.show_directory = false;
                    },
                    cx,
                );
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(back)
                    .child(centre)
            } else {
                div().flex().flex_col().flex_1().min_h_0().child(left)
            }
        } else {
            // `min_w_0` and the clipping keep a wide centre from running under the lists beside it.
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(left)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(centre),
                )
        };
        if !self.conn.is_online() {
            root = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.chat_offline(cx))
                .child(root);
        }
        root.into_any_element()
    }

    fn chat_offline(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        Banner::new(Tone::Bad, Icon::WifiOff)
            .child(
                div()
                    .child(
                        div()
                            .strong()
                            .text_color(t.fg)
                            .child(t!("chat-offline"))
                            .into_any_element(),
                    )
                    .child(format!(" {}", t!("chat-offline-body"))),
            )
            .action(div().flex_1())
            .action(
                Button::new("chat-reconnect", t!("chat-reconnect"))
                    .small()
                    .on_click(cx.listener(|app, _, _, _| app.send(Command::Connect))),
            )
            .into_any_element()
    }

    pub(crate) fn my_name(&self) -> String {
        self.conn
            .user()
            .map_or_else(|| self.settings.username.clone(), str::to_owned)
    }

    fn room_directory(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let find = self.chat.room_find.text(cx).to_lowercase();
        let rooms: Vec<RoomEntry> = self
            .chat
            .directory
            .iter()
            .filter(|r| find.is_empty() || r.name.to_lowercase().contains(&find))
            .cloned()
            .collect();
        if self.chat.directory.is_empty() {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    EmptyState::new(t!("chat-empty-title"))
                        .lyre()
                        .body(t!("chat-empty-body"))
                        .action(
                            Button::new("rooms-refresh", t!("chat-refresh"))
                                .primary()
                                .icon(Icon::Refresh)
                                .on_click(
                                    cx.listener(|app, _, _, _| app.send(Command::RefreshRooms)),
                                ),
                        ),
                )
                .into_any_element();
        }
        let cols = vec![
            Column::fixed("", 20.0),
            Column::fill(t!("chat-col-room"), 1.0).sorted(),
            Column::fixed(t!("chat-col-users"), 80.0).right(),
            Column::fixed("", 90.0),
        ];
        let n = rooms.len();
        let joined: Vec<bool> = rooms
            .iter()
            .map(|r| self.chat.room_ix(&r.name).is_some())
            .collect();
        let t2 = t.clone();
        let cols2 = cols.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                toolbar(t)
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::LG))
                            .text_color(t.fg)
                            .child(t!("chat-rooms-title")),
                    )
                    .child(
                        div()
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(t!("chat-rooms-count", n = fmt::count(n as u64))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("rooms-reload", t!("chat-refresh"))
                            .icon(Icon::Refresh)
                            .on_click(cx.listener(|app, _, _, _| app.send(Command::RefreshRooms))),
                    ),
            )
            .child(header_row(&cols, t))
            .child(
                uniform_list(
                    "room-dir",
                    n,
                    cx.processor(move |_app, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .filter_map(|ix| {
                                let r = rooms.get(ix)?;
                                let name = r.name.clone();
                                let is_joined = joined.get(ix).copied().unwrap_or(false);
                                let cells: Vec<AnyElement> =
                                    vec![
                                        icon(Icon::Hash, 14.0, t2.meta).into_any_element(),
                                        div()
                                            .text_color(t2.fg)
                                            .truncate()
                                            .child(r.name.clone())
                                            .into_any_element(),
                                        div()
                                            .num()
                                            .child(fmt::count(u64::from(r.users)))
                                            .into_any_element(),
                                        div()
                                            .flex()
                                            .justify_end()
                                            .w_full()
                                            .child(
                                                Button::new(
                                                    ("join", ix),
                                                    if is_joined {
                                                        t!("chat-open")
                                                    } else {
                                                        t!("chat-join")
                                                    },
                                                )
                                                .small()
                                                .on_click(cx.listener(move |app, _, _, cx| {
                                                    app.join_room(&name, cx);
                                                })),
                                            )
                                            .into_any_element(),
                                    ];
                                Some(body_row(&cols2, cells, &t2).into_any_element())
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn join_room(&mut self, room: &str, cx: &mut Context<Self>) {
        match self.chat.room_ix(room) {
            Some(at) => {
                self.chat.active_room = Some(at);
                self.chat.show_directory = false;
            }
            None => self.send(Command::JoinRoom {
                room: room.to_owned(),
            }),
        }
        cx.notify();
    }

    fn room_view(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(at) = self.chat.active_room else {
            return div().into_any_element();
        };
        let Some(room) = self.chat.rooms.get(at) else {
            return div().into_any_element();
        };
        let name = room.name.clone();
        let buddies_here = room
            .users
            .iter()
            .filter(|u| self.buddies.iter().any(|b| b.name == **u))
            .count();
        let header = toolbar(t)
            .min_h(px(52.0))
            .child(icon(Icon::Hash, 20.0, t.accent_fg))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::LG))
                            .text_color(t.fg)
                            .child(name.clone()),
                    )
                    .child(div().text_size(px(size::XS)).text_color(t.muted).child(t!(
                        "chat-room-sub",
                        users = fmt::count(room.users.len() as u64),
                        buddies = buddies_here as i64
                    ))),
            )
            .child(div().flex_1())
            .child({
                let leave = name.clone();
                Button::new("leave-room", t!("chat-leave"))
                    .ghost()
                    .icon(Icon::X)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.send(Command::LeaveRoom {
                            room: leave.clone(),
                        });
                        cx.notify();
                    }))
            });
        let state = room.log.list.clone();
        let log = list(
            state,
            cx.processor(move |app, ix, _window, cx| {
                let t = cx.theme().clone();
                let me = app.my_name();
                let line = app
                    .chat
                    .active_room
                    .and_then(|a| app.chat.rooms.get(a))
                    .and_then(|r| r.log.lines.get(ix))
                    .cloned();
                match line {
                    Some(line) => app.chat_line(&line, &me, &t, ix),
                    None => div().into_any_element(),
                }
            }),
        )
        .flex_1()
        .min_h_0();
        let members = self.members_pane(t, cx);
        let target = name.clone();
        let submit = crate::app::act_on(cx, move |app, _window, cx| app.submit_room(cx));
        let input = self.chat.room_input.clone();
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(header)
                    .child(log)
                    .child(self.composer(
                        &input,
                        t!("chat-message-room", room = target),
                        submit,
                        t,
                    )),
            )
            .when(!self.chat.phone, |el| el.child(members))
            .into_any_element()
    }

    fn composer(
        &self,
        input: &InputField,
        placeholder: String,
        submit: impl Fn(&mut Window, &mut gpui::App) + 'static,
        t: &Theme,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.0))
            .p(px(12.0))
            .border_t_1()
            .border_color(t.border)
            .child(
                TextField::new(input)
                    .large()
                    .placeholder(placeholder)
                    .key_hint("Enter")
                    .on_submit(submit),
            )
            .child(
                div()
                    .flex()
                    .text_size(px(size::XS))
                    .text_color(t.meta)
                    .child(t!("chat-commands")),
            )
            .into_any_element()
    }

    fn members_pane(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let filter = self.chat.user_filter.text(cx).to_lowercase();
        let Some(room) = self.chat.active_room.and_then(|a| self.chat.rooms.get(a)) else {
            return div().into_any_element();
        };
        let users: Vec<&String> = room
            .users
            .iter()
            .filter(|u| filter.is_empty() || u.to_lowercase().contains(&filter))
            .collect();
        let (buddies, others): (Vec<&String>, Vec<&String>) = users
            .into_iter()
            .partition(|u| self.buddies.iter().any(|b| b.name == **u));
        let mut pane = div()
            .id("members")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(240.0))
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(t.border)
            .child(
                div().p(px(8.0)).child(
                    TextField::new(&self.chat.user_filter)
                        .leading(Icon::Search)
                        .placeholder(t!("chat-filter-users")),
                ),
            );
        let mut n = 0;
        for (title, set, color) in [
            (
                t!("chat-buddies-n", n = buddies.len() as i64),
                buddies,
                t.chat_buddy,
            ),
            (t!("chat-everyone-n", n = others.len() as i64), others, t.fg),
        ] {
            if set.is_empty() {
                continue;
            }
            pane = pane.child(
                div()
                    .px(px(12.0))
                    .pt(px(12.0))
                    .pb(px(4.0))
                    .child(caps(title, t)),
            );
            for user in set.into_iter().take(500) {
                let name = user.clone();
                let menu = user.clone();
                n += 1;
                pane = pane.child(
                    div()
                        .id(("member", n as usize))
                        .flex()
                        .items_center()
                        .h(px(30.0))
                        .px(px(12.0))
                        .cursor_pointer()
                        .text_size(px(size::SM))
                        .text_color(color)
                        .hover(|s| s.bg(t.surface_2))
                        .child(div().truncate().child(name))
                        .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, _, cx| {
                            let entries = app.user_menu(&menu);
                            app.open_menu(ev.position(), entries, cx);
                        })),
                );
            }
        }
        pane.into_any_element()
    }

    fn submit_room(&mut self, cx: &mut Context<Self>) {
        let text = self.chat.room_input.text(cx).trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.chat.room_input.clear(cx);
        let Some(room) = self
            .chat
            .active_room
            .and_then(|a| self.chat.rooms.get(a))
            .map(|r| r.name.clone())
        else {
            return;
        };
        if self.run_slash(&text, ChatTarget::Room(room.clone()), cx) {
            return;
        }
        self.send(Command::Say { room, text });
    }

    /// Handles `/commands` typed in the chat of `target`; returns whether `text` was one.
    fn run_slash(&mut self, text: &str, target: ChatTarget, cx: &mut Context<Self>) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let (cmd, arg) = rest
            .split_once(' ')
            .map_or((rest, ""), |(c, a)| (c, a.trim()));
        let arg_owned = arg.to_owned();
        match cmd {
            "pm" => {
                let (user, msg) = arg
                    .split_once(' ')
                    .map_or((arg, ""), |(u, m)| (u, m.trim()));
                if user.is_empty() {
                    return true;
                }
                self.chat.open_private(user);
                if !msg.is_empty() {
                    self.send(Command::SendPrivate {
                        user: user.to_owned(),
                        text: msg.to_owned(),
                    });
                }
                self.go(crate::app::Screen::Private, cx);
            }
            "now" => self.send(Command::SayNowPlaying { target }),
            "browse" if !arg.is_empty() => self.browse.open(&arg_owned, &self.backend, cx),
            "whois" | "w" if !arg.is_empty() => self.open_user(&arg_owned, cx),
            "join" | "j" if !arg.is_empty() => self.join_room(arg.trim_start_matches('#'), cx),
            "leave" | "l" => {
                if let Some(room) = self
                    .chat
                    .active_room
                    .and_then(|a| self.chat.rooms.get(a))
                    .map(|r| r.name.clone())
                {
                    self.send(Command::LeaveRoom { room });
                }
            }
            "ban" if !arg.is_empty() => self.send(Command::Ban { user: arg_owned }),
            "unban" if !arg.is_empty() => self.send(Command::Unban { user: arg_owned }),
            "ignore" if !arg.is_empty() => self.send(Command::Ignore { user: arg_owned }),
            "unignore" if !arg.is_empty() => self.send(Command::Unignore { user: arg_owned }),
            "buddy" | "add" if !arg.is_empty() => self.send(Command::AddBuddy { user: arg_owned }),
            "unbuddy" | "rem" if !arg.is_empty() => {
                self.send(Command::RemoveBuddy { user: arg_owned })
            }
            // A known command without its argument is not chat text.
            "browse" | "whois" | "w" | "join" | "j" | "ban" | "unban" | "ignore" | "unignore"
            | "buddy" | "add" | "unbuddy" | "rem" => return true,
            // `/me` and unknown commands go out as typed.
            _ => return false,
        }
        if cmd == "browse" {
            self.go(crate::app::Screen::Browse, cx);
        }
        if matches!(cmd, "whois" | "w") {
            self.go(crate::app::Screen::User, cx);
        }
        true
    }

    pub(crate) fn render_private(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        self.chat.phone = phone;
        if let Some(at) = self.chat.active_conv
            && let Some(c) = self.chat.convs.get_mut(at)
        {
            c.unread = 0;
        }
        let find = self.chat.pm_find.text(cx);
        let convs: Vec<(usize, String, u32)> = self
            .chat
            .convs
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                find.is_empty() || c.user.to_lowercase().contains(&find.to_lowercase())
            })
            .map(|(i, c)| (i, c.user.clone(), c.unread))
            .collect();
        let start = crate::app::act_on(cx, |app, _window, cx| {
            let user = app.chat.pm_find.text(cx).trim().to_owned();
            if !user.is_empty() {
                app.chat.pm_find.clear(cx);
                app.chat.open_private(&user);
                cx.notify();
            }
        });
        let mut left = div()
            .flex()
            .flex_col()
            .when(!phone, |el| {
                el.flex_none()
                    .w(px(224.0))
                    .h_full()
                    .border_r_1()
                    .border_color(t.border)
            })
            .when(phone, |el| el.flex_1().min_h_0())
            .child(
                div().flex_none().p(px(8.0)).child(
                    TextField::new(&self.chat.pm_find)
                        .leading(Icon::Search)
                        .placeholder(t!("chat-find-user"))
                        .on_submit(start),
                ),
            )
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .child(caps(t!("chat-conversations"), &t)),
            );
        for (i, user, unread) in convs {
            let on = self.chat.active_conv == Some(i);
            left = left.child(
                div()
                    .id(("conv", i))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(36.0))
                    .px(px(12.0))
                    .cursor_pointer()
                    .text_size(px(size::SM))
                    .text_color(if on { t.fg } else { t.fg_2 })
                    .when(on, |el| {
                        el.bg(t.surface_3).child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(6.0))
                                .bottom(px(6.0))
                                .w(px(2.0))
                                .bg(t.accent),
                        )
                    })
                    .when(!on, |el| el.hover(|s| s.bg(t.surface_2)))
                    .child(Avatar::new(user.clone()).size(20.0))
                    .child(div().flex_1().min_w_0().truncate().child(user))
                    .when(unread > 0, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .min_w(px(18.0))
                                .h(px(18.0))
                                .px(px(5.0))
                                .rounded_full()
                                .bg(t.accent)
                                .text_color(t.accent_on)
                                .text_size(px(size::MICRO))
                                .medium()
                                .child(unread.to_string()),
                        )
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.chat.active_conv = Some(i);
                        app.chat.conv_detail = true;
                        cx.notify();
                    })),
            );
        }
        let centre = match self.chat.active_conv.and_then(|a| self.chat.convs.get(a)) {
            None => div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_center()
                .child(
                    EmptyState::new(t!("pm-empty-title"))
                        .lyre()
                        .body(t!("pm-empty-body")),
                )
                .into_any_element(),
            Some(conv) => self.conversation(&conv.user.clone(), &t, cx),
        };
        let left = if phone && self.chat.convs.is_empty() {
            left.child(
                div().flex().flex_1().items_center().justify_center().child(
                    EmptyState::new(t!("pm-empty-title"))
                        .lyre()
                        .body(t!("pm-empty-body")),
                ),
            )
        } else {
            left
        };
        let mut root = if phone {
            if self.chat.conv_detail && self.chat.active_conv.is_some() {
                let back = self.chat_back(
                    "conv-back",
                    t!("nav-private"),
                    &t,
                    |app| app.chat.conv_detail = false,
                    cx,
                );
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(back)
                    .child(centre)
            } else {
                div().flex().flex_col().flex_1().min_h_0().child(left)
            }
        } else {
            // `min_w_0` and the clipping keep a wide centre from running under the lists beside it.
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(left)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(centre),
                )
        };
        if !self.conn.is_online() {
            root = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.chat_offline(cx))
                .child(root);
        }
        root.into_any_element()
    }

    fn conversation(&mut self, user: &str, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let presence = self.presence.get(user).copied().unwrap_or_default();
        let (color, status) = match presence {
            Presence::Online => (t.success, t!("presence-online")),
            Presence::Away => (t.warn, t!("presence-away")),
            Presence::Offline => (t.danger, t!("presence-offline")),
        };
        let stats = self.user.stats.get(user).copied();
        let (u1, u2, u3) = (user.to_owned(), user.to_owned(), user.to_owned());
        let header = toolbar(t)
            .min_h(px(52.0))
            .child(Avatar::new(user.to_owned()).size(32.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::LG))
                            .text_color(t.fg)
                            .child(user.to_owned()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(size::XS))
                            .child(crate::widgets::dot(color, 6.0))
                            .child(div().text_color(color).child(status))
                            .when_some(stats, |el, (_, files, _)| {
                                el.child(div().text_color(t.meta).child(format!(
                                    "· {}",
                                    t!("browse-files", n = fmt::count(u64::from(files)))
                                )))
                            }),
                    ),
            )
            .child(div().flex_1())
            .child(
                Button::new("pm-browse", t!("menu-browse"))
                    .icon(Icon::Browse)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::Browse(u1.clone()), window, cx)
                    })),
            )
            .child(
                Button::new("pm-profile", t!("browse-profile"))
                    .icon(Icon::User)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::UserInfo(u2.clone()), window, cx)
                    })),
            )
            .child(
                IconButton::new("pm-close", Icon::X)
                    .tooltip(t!("tip-close-chat"))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(at) = app.chat.convs.iter().position(|c| c.user == u3) {
                            app.chat.convs.remove(at);
                            app.chat.active_conv = if app.chat.convs.is_empty() {
                                None
                            } else {
                                Some(at.saturating_sub(1).min(app.chat.convs.len() - 1))
                            };
                        }
                        cx.notify();
                    })),
            );
        let state = self
            .chat
            .active_conv
            .and_then(|a| self.chat.convs.get(a))
            .map(|c| c.log.list.clone())
            .unwrap_or_else(|| ListState::new(0, ListAlignment::Bottom, px(0.0)));
        let log = list(
            state,
            cx.processor(move |app, ix, _window, cx| {
                let t = cx.theme().clone();
                let me = app.my_name();
                let line = app
                    .chat
                    .active_conv
                    .and_then(|a| app.chat.convs.get(a))
                    .and_then(|c| c.log.lines.get(ix))
                    .cloned();
                match line {
                    Some(line) => app.chat_line(&line, &me, &t, ix),
                    None => div().into_any_element(),
                }
            }),
        )
        .flex_1()
        .min_h_0();
        let submit = crate::app::act_on(cx, |app, _window, cx| app.submit_private(cx));
        let input = self.chat.pm_input.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(header)
            .child(log)
            .child(self.composer(
                &input,
                t!("chat-message-user", user = user.to_owned()),
                submit,
                t,
            ))
            .into_any_element()
    }

    fn submit_private(&mut self, cx: &mut Context<Self>) {
        let text = self.chat.pm_input.text(cx).trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.chat.pm_input.clear(cx);
        let Some(user) = self
            .chat
            .active_conv
            .and_then(|a| self.chat.convs.get(a))
            .map(|c| c.user.clone())
        else {
            return;
        };
        if self.run_slash(&text, ChatTarget::User(user.clone()), cx) {
            return;
        }
        self.send(Command::SendPrivate { user, text });
    }
}
