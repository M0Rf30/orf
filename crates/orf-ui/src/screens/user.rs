// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! User Info: a profile page per user, in tabs.

use std::collections::HashMap;
use std::sync::Arc;

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Image, ImageFormat, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, StyledImage as _, Window, div, img,
};

use super::common::{tab, tab_close};
use crate::app::{Act, OrfApp};
use crate::backend::Backend;
use crate::fmt;
use crate::model::{Command, Presence, Profile};
use crate::t;
use crate::theme::{ThemeExt as _, metric, size};
use crate::widgets::{
    Badge, Button, Chip, EmptyState, Icon, InputField, Spinner, TextExt, TextField, Tone, caps,
    icon,
};

enum Load {
    Waiting,
    Ready(Box<Profile>, Option<Arc<Image>>),
    Failed(String),
}

struct UserTab {
    user: String,
    load: Load,
}

pub struct UserScreen {
    tabs: Vec<UserTab>,
    active: Option<usize>,
    prompt: InputField,
    /// What the server last told about each user: average speed, files, folders.
    pub stats: HashMap<String, (u32, u32, u32)>,
}

fn picture(bytes: &[u8]) -> Option<Arc<Image>> {
    let format = match bytes {
        [0xff, 0xd8, ..] => ImageFormat::Jpeg,
        [0x89, b'P', ..] => ImageFormat::Png,
        [b'G', b'I', b'F', ..] => ImageFormat::Gif,
        [b'B', b'M', ..] => ImageFormat::Bmp,
        [b'R', b'I', b'F', b'F', ..] => ImageFormat::Webp,
        _ => return None,
    };
    Some(Arc::new(Image::from_bytes(format, bytes.to_vec())))
}

impl UserScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            prompt: InputField::new(cx),
            stats: HashMap::new(),
        }
    }

    pub fn open(&mut self, user: &str, backend: &Arc<dyn Backend>) {
        if let Some(at) = self.tabs.iter().position(|t| t.user == user) {
            self.active = Some(at);
        } else {
            self.tabs.push(UserTab {
                user: user.to_owned(),
                load: Load::Waiting,
            });
            self.active = Some(self.tabs.len() - 1);
        }
        backend.send(Command::UserProfile {
            user: user.to_owned(),
        });
        backend.send(Command::WatchUser {
            user: user.to_owned(),
        });
    }

    pub fn on_profile(&mut self, user: &str, result: Result<Profile, String>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.user == user) {
            tab.load = match result {
                Ok(profile) => {
                    let image = profile.picture.as_deref().and_then(picture);
                    Load::Ready(Box::new(profile), image)
                }
                Err(error) => Load::Failed(error),
            };
        }
    }

    pub fn on_stats(&mut self, user: &str, speed: u32, files: u32, folders: u32) {
        self.stats.insert(user.to_owned(), (speed, files, folders));
    }

    fn close(&mut self, at: usize) {
        if at < self.tabs.len() {
            self.tabs.remove(at);
        }
        self.active = if self.tabs.is_empty() {
            None
        } else {
            Some(self.active.unwrap_or(0).min(self.tabs.len() - 1))
        };
    }
}

impl OrfApp {
    pub(crate) fn render_user(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        let mut bar = div()
            .flex()
            .flex_none()
            .items_stretch()
            .h(px(metric::TABS))
            .px(px(8.0))
            .gap(px(2.0))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.border)
            .overflow_hidden();
        for (i, tb) in self.user.tabs.iter().enumerate() {
            let on = self.user.active == Some(i);
            bar = bar.child(
                tab(("utab", i), on, &t)
                    .child(icon(Icon::User, 14.0, if on { t.fg } else { t.meta }))
                    .child(div().truncate().child(tb.user.clone()))
                    .child(tab_close(("utab-x", i), &t).on_click(cx.listener(
                        move |app, _, _, cx| {
                            app.user.close(i);
                            cx.stop_propagation();
                            cx.notify();
                        },
                    )))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.user.active = Some(i);
                        cx.notify();
                    })),
            );
        }
        bar = bar.child(
            tab("utab-new", self.user.active.is_none(), &t)
                .child(icon(Icon::Plus, 14.0, t.muted))
                .on_click(cx.listener(|app, _, window, cx| {
                    app.user.active = None;
                    app.user.prompt.focus(window, cx);
                    cx.notify();
                })),
        );
        let root = super::super::app::screen_root().child(bar);
        let body = match self.user.active.and_then(|a| self.user.tabs.get(a)) {
            None => self.user_prompt(cx),
            Some(tab) => match &tab.load {
                Load::Waiting => div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .text_color(t.muted)
                    .child(Spinner::new("user-spin", 16.0, t.accent))
                    .child(t!("user-loading", user = tab.user.clone()))
                    .into_any_element(),
                Load::Failed(error) => {
                    let user = tab.user.clone();
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(
                            EmptyState::new(t!("user-failed", user = user.clone()))
                                .icon(Icon::Alert, true)
                                .body(error.clone())
                                .action(
                                    Button::new("user-retry", t!("xfer-retry"))
                                        .primary()
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            app.open_user(&user, cx);
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                Load::Ready(profile, image) => self.user_profile(profile, image.clone(), phone, cx),
            },
        };
        root.child(body).into_any_element()
    }

    fn user_prompt(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let go = crate::app::act_on(cx, |app, _window, cx| app.user_prompt_go(cx));
        let go2 = crate::app::act_on(cx, |app, _window, cx| app.user_prompt_go(cx));
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(t!("user-empty-title"))
                    .lyre()
                    .body(t!("user-empty-body"))
                    .action(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .w(px(380.0))
                            .child(
                                div().flex_1().child(
                                    TextField::new(&self.user.prompt)
                                        .leading(Icon::User)
                                        .placeholder(t!("browse-prompt"))
                                        .on_submit(go),
                                ),
                            )
                            .child(
                                Button::new("user-go", t!("user-go"))
                                    .primary()
                                    .on_click(move |_, window, cx| go2(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn user_prompt_go(&mut self, cx: &mut Context<Self>) {
        let user = self.user.prompt.text(cx).trim().to_owned();
        if user.is_empty() {
            return;
        }
        self.user.prompt.clear(cx);
        self.open_user(&user, cx);
    }

    fn user_profile(
        &self,
        p: &Profile,
        image: Option<Arc<Image>>,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let user = p.user.clone();
        let is_buddy = self.buddies.iter().any(|b| b.name == user);
        let ignored = self.lists.ignored.contains(&user);
        let banned = self.lists.banned.contains(&user);
        let presence = self.presence.get(&user).copied().unwrap_or(p.presence);
        let (tone, status) = match presence {
            Presence::Online => (t.success, t!("presence-online")),
            Presence::Away => (t.warn, t!("presence-away")),
            Presence::Offline => (t.danger, t!("presence-offline")),
        };
        let stats = self.user.stats.get(&user).copied();
        let speed = stats.map_or(p.average_speed, |s| s.0);
        let files = stats.map_or(p.files, |s| s.1);
        let folders = stats.map_or(p.folders, |s| s.2);
        let shared: Vec<&String> = p
            .likes
            .iter()
            .filter(|l| self.interests.likes().contains(l))
            .collect();
        let stat = |value: String, label: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .serif()
                        .num()
                        .text_size(px(size::LG))
                        .text_color(t.fg)
                        .child(value),
                )
                .child(
                    div()
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(label),
                )
        };
        let (u_msg, u_browse, u_buddy, u_ignore, u_ban) = (
            user.clone(),
            user.clone(),
            user.clone(),
            user.clone(),
            user.clone(),
        );
        let avatar_size = if phone { 96.0 } else { 160.0 };
        let avatar: AnyElement = match image {
            Some(image) => img(image)
                .size(px(avatar_size))
                .rounded(px(14.0))
                .object_fit(gpui::ObjectFit::Cover)
                .into_any_element(),
            None => div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(avatar_size))
                .rounded(px(14.0))
                .bg(t.surface_2)
                .border_1()
                .border_color(t.border)
                .serif()
                .text_size(px(avatar_size * 0.4))
                .text_color(t.fg)
                .child(
                    user.chars()
                        .next()
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_default(),
                )
                .into_any_element(),
        };
        let chips = |items: &[String], prefix: &'static str| {
            if items.is_empty() {
                return div()
                    .text_color(t.muted)
                    .child(t!("user-none-set"))
                    .into_any_element();
            }
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| Chip::new((prefix, i), item.clone())),
                )
                .into_any_element()
        };
        let description = if p.description.trim().is_empty() {
            div()
                .p(px(16.0))
                .border_1()
                .border_color(t.border_strong)
                .rounded(px(metric::RADIUS_MD))
                .text_color(t.muted)
                .child(t!("user-no-description", user = user.clone()))
                .into_any_element()
        } else {
            super::common::card(&t)
                .p(px(16.0))
                .text_size(px(size::BASE))
                .line_height(px(22.0))
                .text_color(t.fg_2)
                .child(p.description.clone())
                .into_any_element()
        };
        let aside = div()
            .flex()
            .flex_col()
            .flex_none()
            .when(phone, |d| d.w_full())
            .when(!phone, |d| d.w(px(200.0)))
            .gap(px(12.0))
            .child(avatar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(crate::widgets::dot(tone, 8.0))
                    .child(div().text_color(tone).child(status)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        Button::new("u-msg", t!("user-send-message"))
                            .primary()
                            .full()
                            .icon(Icon::Chat)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.act(Act::Message(u_msg.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new("u-browse", t!("menu-browse"))
                            .full()
                            .icon(Icon::Browse)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.act(Act::Browse(u_browse.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new(
                            "u-buddy",
                            if is_buddy {
                                t!("user-remove-buddy")
                            } else {
                                t!("menu-add-buddy")
                            },
                        )
                        .full()
                        .icon(if is_buddy { Icon::Star } else { Icon::UserPlus })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if is_buddy {
                                app.send(Command::RemoveBuddy {
                                    user: u_buddy.clone(),
                                });
                            } else {
                                app.send(Command::AddBuddy {
                                    user: u_buddy.clone(),
                                });
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            "u-ignore",
                            if ignored {
                                t!("user-unignore")
                            } else {
                                t!("menu-ignore")
                            },
                        )
                        .full()
                        .ghost()
                        .icon(Icon::EyeOff)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.send(if ignored {
                                Command::Unignore {
                                    user: u_ignore.clone(),
                                }
                            } else {
                                Command::Ignore {
                                    user: u_ignore.clone(),
                                }
                            });
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            "u-ban",
                            if banned {
                                t!("user-unban")
                            } else {
                                t!("menu-ban")
                            },
                        )
                        .full()
                        .ghost()
                        .danger()
                        .icon(Icon::Ban)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.send(if banned {
                                Command::Unban {
                                    user: u_ban.clone(),
                                }
                            } else {
                                Command::Ban {
                                    user: u_ban.clone(),
                                }
                            });
                            cx.notify();
                        })),
                    ),
            );
        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(20.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .serif()
                            .text_size(px(32.0))
                            .text_color(t.fg)
                            .child(user.clone()),
                    )
                    .when(is_buddy, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_color(t.accent_fg)
                                .child(icon(Icon::StarFill, 14.0, t.accent_fg))
                                .child(t!("user-buddy")),
                        )
                    })
                    .when(p.privileged, |el| {
                        el.child(Badge::new(t!("user-privileged")).tone(Tone::Lossless))
                    }),
            )
            .child(
                super::common::card(&t)
                    .grid()
                    .grid_cols(if phone { 2 } else { 4 })
                    .gap(px(16.0))
                    .p(px(16.0))
                    .child(stat(fmt::count(u64::from(files)), t!("user-stat-files")))
                    .child(stat(
                        fmt::count(u64::from(folders)),
                        t!("user-stat-folders"),
                    ))
                    .child(stat(
                        if speed > 0 {
                            fmt::speed(u64::from(speed))
                        } else {
                            "—".to_owned()
                        },
                        t!("user-stat-speed"),
                    ))
                    .child(stat(
                        if p.free_slots { t!("yes") } else { t!("no") },
                        t!("user-stat-slots"),
                    ))
                    .child(stat(
                        fmt::count(u64::from(p.uploads_total)),
                        t!("user-stat-uploads"),
                    ))
                    .child(stat(
                        fmt::count(u64::from(p.queue_size)),
                        t!("user-stat-queue"),
                    ))
                    .child(stat(
                        if p.upload_allowed {
                            t!("yes")
                        } else {
                            t!("no")
                        },
                        t!("user-stat-allowed"),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(20.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(240.0))
                            .gap(px(8.0))
                            .child(caps(t!("user-description"), &t))
                            .child(description),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(240.0))
                            .gap(px(16.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(caps(t!("user-likes"), &t))
                                    .child(chips(&p.likes, "ulike")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(caps(t!("user-dislikes"), &t))
                                    .child(chips(&p.dislikes, "udislike")),
                            )
                            .when(!shared.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .child(caps(t!("user-similar"), &t))
                                        .child(div().text_color(t.muted).child(t!(
                                            "user-shared-interests",
                                            n = shared.len() as i64
                                        ))),
                                )
                            }),
                    ),
            );
        div()
            .id("user-page")
            .flex()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(phone, |d| d.flex_col())
            .gap(px(24.0))
            .px(px(24.0))
            .py(px(20.0))
            .child(aside)
            .child(main)
            .into_any_element()
    }
}
