// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Now playing" page of the preferences: where the track playing now is read from and how
//! `/now` words it. Part of the settings draft; Apply saves it.

use crate::theme::px;
use gpui::{AnyElement, Context, Div, IntoElement, ParentElement, Styled, div};

use super::prefs::{field, note, section_title};
use crate::app::OrfApp;
use crate::model::{Command, NowPlayingPrefs, NowPlayingSource};
use crate::t;
use crate::theme::{Theme, size};
use crate::widgets::{Button, Chip, Icon, InputField, SecretField, TextExt, TextField};

/// The formats Nicotine+ offers.
const FORMAT_PRESETS: [&str; 5] = [
    "$n",
    "$a - $t",
    "[$a] $t",
    "$a - $b - $t",
    "$a - $b - $t ($l/$r KBps) from $y $c",
];

/// What the placeholders of a format stand for: the placeholder and its description.
fn legend() -> [(&'static str, String); 11] {
    [
        ("$n", t!("np-var-n")),
        ("$t", t!("np-var-t")),
        ("$a", t!("np-var-a")),
        ("$b", t!("np-var-b")),
        ("$c", t!("np-var-c")),
        ("$k", t!("np-var-k")),
        ("$l", t!("np-var-l")),
        ("$y", t!("np-var-y")),
        ("$r", t!("np-var-r")),
        ("$f", t!("np-var-f")),
        ("$p", t!("np-var-p")),
    ]
}

/// What the page edits besides the source: a field for each text, and the answer of the last
/// test.
pub struct NowPlayingForm {
    player: InputField,
    username: InputField,
    lastfm_key: SecretField,
    command: InputField,
    format: InputField,
    /// What the last test read; none before the first test and while one is out.
    preview: Option<Result<Option<String>, String>>,
    testing: bool,
}

impl NowPlayingForm {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            player: InputField::new(cx),
            username: InputField::new(cx),
            lastfm_key: SecretField::new(cx),
            command: InputField::new(cx),
            format: InputField::new(cx),
            preview: None,
            testing: false,
        }
    }

    /// Fills the form from the saved settings.
    pub fn load(&mut self, n: &NowPlayingPrefs, cx: &mut gpui::App) {
        self.player.set_text(&n.player, cx);
        self.username.set_text(&n.username, cx);
        self.lastfm_key
            .set_text(n.lastfm_api_key.as_deref().unwrap_or_default(), cx);
        self.command.set_text(&n.command, cx);
        self.format.set_text(&n.format, cx);
    }

    /// The settings the form describes; `base` holds the source.
    pub fn collect(&self, base: &NowPlayingPrefs, cx: &gpui::App) -> NowPlayingPrefs {
        let key = self.lastfm_key.text();
        NowPlayingPrefs {
            source: base.source,
            player: self.player.text(cx).trim().to_owned(),
            username: self.username.text(cx).trim().to_owned(),
            lastfm_api_key: (!key.trim().is_empty()).then(|| key.trim().to_owned()),
            command: self.command.text(cx).trim().to_owned(),
            format: self.format.text(cx),
        }
    }

    /// What a test read.
    pub fn on_preview(&mut self, result: Result<Option<String>, String>) {
        self.preview = Some(result);
        self.testing = false;
    }
}

impl OrfApp {
    pub(crate) fn pref_now_playing(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let source = self.prefs_view.draft.now_playing.source;
        let form = &self.prefs_view.now_playing;
        let picker = div().flex().flex_wrap().gap(px(6.0)).children(
            NowPlayingSource::ALL.iter().enumerate().map(|(i, choice)| {
                let choice = *choice;
                let label = match choice {
                    NowPlayingSource::Mpris => t!("np-source-mpris"),
                    NowPlayingSource::Listenbrainz => t!("np-source-listenbrainz"),
                    NowPlayingSource::Lastfm => t!("np-source-lastfm"),
                    NowPlayingSource::Librefm => t!("np-source-librefm"),
                    NowPlayingSource::Command => t!("np-source-command"),
                };
                Chip::new(("np-source", i), label)
                    .on(choice == source)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.prefs_view.draft.now_playing.source = choice;
                        cx.notify();
                    }))
            }),
        );

        let mut from =
            div()
                .flex()
                .flex_col()
                .child(field(t!("np-source"), t!("np-source-hint"), picker, t));
        match source {
            NowPlayingSource::Mpris => {
                from = from.child(field(
                    t!("np-player"),
                    t!("np-player-hint"),
                    TextField::new(&form.player)
                        .width(240.0)
                        .mono()
                        .placeholder("aulos"),
                    t,
                ));
            }
            NowPlayingSource::Listenbrainz
            | NowPlayingSource::Lastfm
            | NowPlayingSource::Librefm => {
                from = from.child(field(
                    t!("np-username"),
                    t!("np-username-hint"),
                    TextField::new(&form.username).width(240.0),
                    t,
                ));
                if source == NowPlayingSource::Lastfm {
                    from = from.child(field(
                        t!("np-lastfm-key"),
                        t!("np-lastfm-key-hint"),
                        TextField::new(form.lastfm_key.input())
                            .width(380.0)
                            .mono()
                            .leading(Icon::Key),
                        t,
                    ));
                }
            }
            NowPlayingSource::Command => {
                from = from.child(field(
                    t!("np-command"),
                    t!("np-command-hint"),
                    TextField::new(&form.command).width(380.0).mono(),
                    t,
                ));
            }
        }

        let current = form.format.text(cx);
        let presets =
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(FORMAT_PRESETS.iter().enumerate().map(|(i, preset)| {
                    Chip::new(("np-format-preset", i), *preset)
                        .on(current == *preset)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.prefs_view.now_playing.format.set_text(preset, cx);
                            cx.notify();
                        }))
                }));
        let legend = div()
            .flex()
            .flex_wrap()
            .gap_x(px(16.0))
            .gap_y(px(2.0))
            .text_size(px(size::XS))
            .text_color(t.muted)
            .children(legend().into_iter().map(|(token, meaning)| {
                div()
                    .flex()
                    .gap(px(6.0))
                    .child(div().mono().text_color(t.fg_2).child(token))
                    .child(meaning)
            }));
        let format = div()
            .flex()
            .flex_col()
            .child(section_title(t!("np-format"), t))
            .child(field(
                t!("np-format"),
                t!("np-format-hint"),
                TextField::new(&form.format).width(380.0).mono(),
                t,
            ))
            .child(field(t!("np-presets"), "", presets, t))
            .child(field(t!("np-legend"), "", legend, t));

        let test = Button::new("np-test", t!("np-test"))
            .icon(Icon::Play)
            .disabled(form.testing)
            .on_click(cx.listener(|app, _, _, cx| {
                let settings = {
                    let view = &mut app.prefs_view;
                    view.now_playing.preview = None;
                    view.now_playing.testing = true;
                    view.now_playing.collect(&view.draft.now_playing, cx)
                };
                app.send(Command::PreviewNowPlaying { settings });
                cx.notify();
            }));
        let answer = preview_line(form, t);
        let tester = div()
            .flex()
            .flex_col()
            .child(section_title(t!("np-try"), t))
            .child(field(
                t!("np-test"),
                t!("np-test-hint"),
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.0))
                    .child(test)
                    .child(answer),
                t,
            ));

        self.page(t!("pref-nowplaying"), t)
            .child(note(t!("np-note"), t))
            .child(from)
            .child(format)
            .child(tester)
            .into_any_element()
    }
}

/// The answer of the last test under the button.
fn preview_line(form: &NowPlayingForm, t: &Theme) -> Div {
    let line = div().max_w(px(520.0)).min_w_0();
    if form.testing {
        return line.text_color(t.muted).child(t!("np-testing"));
    }
    match &form.preview {
        None => line,
        Some(Ok(Some(text))) => line.mono().text_color(t.fg).child(text.clone()),
        Some(Ok(None)) => line.text_color(t.muted).child(t!("np-nothing")),
        Some(Err(error)) => line.text_color(t.danger).child(error.clone()),
    }
}
