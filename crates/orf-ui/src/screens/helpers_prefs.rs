// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Built-in helpers" page of the preferences: the `[helpers]` section of the settings, one
//! block for each helper. They are the helpers Nicotine+ ships as plugins. Part of the settings
//! draft; Apply saves it.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, Context, Div, IntoElement, ParentElement, Styled, div};

use super::prefs::{field, note, section_title, split};
use crate::app::OrfApp;
use crate::model::HelperPrefs;
use crate::t;
use crate::theme::Theme;
use crate::widgets::{Button, Chip, Icon, InputField, Switch, TextField};

/// The fields of the page; the switches and the list of users to browse live in the draft.
pub struct HelpersForm {
    shout_caps: InputField,
    shout_length: InputField,
    spam_length: InputField,
    spam_diff: InputField,
    spam_max: InputField,
    spam_phrases: InputField,
    paste_public: InputField,
    paste_private: InputField,
    leech_files: InputField,
    leech_folders: InputField,
    leech_message: InputField,
    browse_add: InputField,
    sender_rooms: InputField,
}

impl HelpersForm {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            shout_caps: InputField::new(cx),
            shout_length: InputField::new(cx),
            spam_length: InputField::new(cx),
            spam_diff: InputField::new(cx),
            spam_max: InputField::new(cx),
            spam_phrases: InputField::new(cx),
            paste_public: InputField::new(cx),
            paste_private: InputField::new(cx),
            leech_files: InputField::new(cx),
            leech_folders: InputField::new(cx),
            leech_message: InputField::new(cx),
            browse_add: InputField::new(cx),
            sender_rooms: InputField::new(cx),
        }
    }

    /// Fills the form from the saved settings.
    pub fn load(&mut self, h: &HelperPrefs, cx: &mut gpui::App) {
        let number = |f: &InputField, n: u32, cx: &mut gpui::App| f.set_text(&n.to_string(), cx);
        number(&self.shout_caps, h.anti_shout.max_caps_percent, cx);
        number(&self.shout_length, h.anti_shout.min_length, cx);
        number(&self.spam_length, h.spam_filter.min_length, cx);
        number(&self.spam_diff, h.spam_filter.max_diff_characters, cx);
        number(&self.spam_max, h.spam_filter.max_length, cx);
        self.spam_phrases
            .set_text(&h.spam_filter.phrases.join(", "), cx);
        number(&self.paste_public, h.multipaste.max_public_lines, cx);
        number(&self.paste_private, h.multipaste.max_private_lines, cx);
        number(&self.leech_files, h.leech_detector.min_files, cx);
        number(&self.leech_folders, h.leech_detector.min_folders, cx);
        self.leech_message.set_text(&h.leech_detector.message, cx);
        self.sender_rooms
            .set_text(&h.now_playing_sender.rooms.join(", "), cx);
    }

    /// The settings the form describes; `base` holds what it has no field for (the switches and
    /// the users to browse).
    pub fn collect(&self, base: &HelperPrefs, cx: &gpui::App) -> HelperPrefs {
        let mut h = base.clone();
        let small = |f: &InputField, keep: u32| f.text(cx).trim().parse::<u32>().unwrap_or(keep);
        h.anti_shout.max_caps_percent = small(&self.shout_caps, h.anti_shout.max_caps_percent);
        h.anti_shout.min_length = small(&self.shout_length, h.anti_shout.min_length);
        h.spam_filter.min_length = small(&self.spam_length, h.spam_filter.min_length);
        h.spam_filter.max_diff_characters =
            small(&self.spam_diff, h.spam_filter.max_diff_characters);
        h.spam_filter.max_length = small(&self.spam_max, h.spam_filter.max_length);
        h.spam_filter.phrases = split(&self.spam_phrases.text(cx));
        h.multipaste.max_public_lines = small(&self.paste_public, h.multipaste.max_public_lines);
        h.multipaste.max_private_lines = small(&self.paste_private, h.multipaste.max_private_lines);
        h.leech_detector.min_files = small(&self.leech_files, h.leech_detector.min_files);
        h.leech_detector.min_folders = small(&self.leech_folders, h.leech_detector.min_folders);
        h.leech_detector.message = self.leech_message.text(cx);
        h.now_playing_sender.rooms = split(&self.sender_rooms.text(cx));
        h
    }
}

impl OrfApp {
    fn helper_switch(
        &self,
        id: &'static str,
        on: bool,
        pick: fn(&mut HelperPrefs) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id, on).on_click(cx.listener(move |app, _, _, cx| {
            let flag = pick(&mut app.prefs_view.draft.helpers);
            *flag = !*flag;
            cx.notify();
        }))
    }

    pub(crate) fn pref_helpers(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let draft = self.prefs_view.draft.helpers.clone();
        let form = &self.prefs_view.helpers;
        let number = |f: &InputField, unit: String| {
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(TextField::new(f).width(90.0).mono())
                .when(!unit.is_empty(), |el| {
                    el.child(div().text_color(t.muted).child(unit))
                })
        };
        let block = |title: String, hint: String| {
            div()
                .flex()
                .flex_col()
                .child(section_title(title, t))
                .child(note(hint, t))
        };

        let shout = block(t!("helper-shout"), t!("helper-shout-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-shout",
                    draft.anti_shout.enabled,
                    |h| &mut h.anti_shout.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-shout-caps"),
                t!("helper-shout-caps-hint"),
                number(&form.shout_caps, "%".to_owned()),
                t,
            ))
            .child(field(
                t!("helper-shout-length"),
                t!("helper-shout-length-hint"),
                number(&form.shout_length, t!("helper-unit-characters")),
                t,
            ));

        let spam = block(t!("helper-spam"), t!("helper-spam-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-spam",
                    draft.spam_filter.enabled,
                    |h| &mut h.spam_filter.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-spam-length"),
                t!("helper-spam-length-hint"),
                number(&form.spam_length, t!("helper-unit-characters")),
                t,
            ))
            .child(field(
                t!("helper-spam-diff"),
                t!("helper-spam-diff-hint"),
                number(&form.spam_diff, String::new()),
                t,
            ))
            .child(field(
                t!("helper-spam-max"),
                t!("helper-spam-max-hint"),
                number(&form.spam_max, t!("helper-unit-characters")),
                t,
            ))
            .child(field(
                t!("helper-spam-phrases"),
                t!("helper-spam-phrases-hint"),
                TextField::new(&form.spam_phrases).width(380.0),
                t,
            ));

        let paste = block(t!("helper-paste"), t!("helper-paste-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-paste",
                    draft.multipaste.enabled,
                    |h| &mut h.multipaste.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-paste-public"),
                t!("helper-paste-public-hint"),
                number(&form.paste_public, t!("helper-unit-lines")),
                t,
            ))
            .child(field(
                t!("helper-paste-private"),
                t!("helper-paste-private-hint"),
                number(&form.paste_private, t!("helper-unit-lines")),
                t,
            ));

        let leech = block(t!("helper-leech"), t!("helper-leech-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-leech",
                    draft.leech_detector.enabled,
                    |h| &mut h.leech_detector.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-leech-files"),
                t!("helper-leech-files-hint"),
                number(&form.leech_files, String::new()),
                t,
            ))
            .child(field(
                t!("helper-leech-folders"),
                t!("helper-leech-folders-hint"),
                number(&form.leech_folders, String::new()),
                t,
            ))
            .child(field(
                t!("helper-leech-message"),
                t!("helper-leech-message-hint"),
                TextField::new(&form.leech_message).width(420.0).lines(3),
                t,
            ));

        let browse = block(t!("helper-browse"), t!("helper-browse-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-browse",
                    draft.auto_browse.enabled,
                    |h| &mut h.auto_browse.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-browse-users"),
                t!("helper-browse-users-hint"),
                self.browse_users(&draft, t, cx),
                t,
            ));

        let sender = block(t!("helper-sender"), t!("helper-sender-note"))
            .child(field(
                t!("helper-enabled"),
                "",
                self.helper_switch(
                    "helper-sender",
                    draft.now_playing_sender.enabled,
                    |h| &mut h.now_playing_sender.enabled,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("helper-sender-rooms"),
                t!("helper-sender-rooms-hint"),
                TextField::new(&form.sender_rooms)
                    .width(380.0)
                    .placeholder("nicotine, soulseek"),
                t,
            ));

        self.page(t!("pref-helpers"), t)
            .child(note(t!("helpers-note"), t))
            .child(shout)
            .child(spam)
            .child(paste)
            .child(leech)
            .child(browse)
            .child(sender)
            .into_any_element()
    }

    /// The users to browse: an add field and a chip for each, which drops it.
    fn browse_users(&self, draft: &HelperPrefs, t: &Theme, cx: &mut Context<Self>) -> Div {
        let add = crate::app::act_on(cx, |app, _, cx| app.add_browse_user(cx));
        let chips = draft.auto_browse.users.iter().enumerate().map(|(i, user)| {
            Chip::new(("helper-browse-user", i), user.clone())
                .removable()
                .on_click(cx.listener(move |app, _, _, cx| {
                    let users = &mut app.prefs_view.draft.helpers.auto_browse.users;
                    if i < users.len() {
                        users.remove(i);
                    }
                    cx.notify();
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        TextField::new(&self.prefs_view.helpers.browse_add)
                            .width(220.0)
                            .leading(Icon::Plus)
                            .placeholder(t!("pref-user-add"))
                            .on_submit(add),
                    )
                    .child(
                        Button::new("helper-browse-add", t!("helper-browse-add"))
                            .small()
                            .on_click(cx.listener(|app, _, _, cx| app.add_browse_user(cx))),
                    ),
            )
            .child(if draft.auto_browse.users.is_empty() {
                div()
                    .text_color(t.muted)
                    .child(t!("pref-user-none"))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(chips)
                    .into_any_element()
            })
    }

    fn add_browse_user(&mut self, cx: &mut Context<Self>) {
        let user = self
            .prefs_view
            .helpers
            .browse_add
            .text(cx)
            .trim()
            .to_owned();
        if user.is_empty() {
            return;
        }
        self.prefs_view.helpers.browse_add.clear(cx);
        let users = &mut self.prefs_view.draft.helpers.auto_browse.users;
        if !users.contains(&user) {
            users.push(user);
        }
        cx.notify();
    }
}
