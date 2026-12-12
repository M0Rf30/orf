// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Scripts" page of the preferences: the scripts of the scripts folder, each with a switch.
//! Unlike the other pages it is not part of the settings draft: a switch takes effect at once
//! (the script is loaded or stopped) and is kept in `orf.toml` by the backend.

use crate::theme::px;
use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div};
use orf_api::v1::{ScriptInfo, ScriptState};

use super::prefs::{note, section_title};
use crate::app::OrfApp;
use crate::model::Command;
use crate::t;
use crate::theme::{Theme, size};
use crate::widgets::{Badge, Button, Icon, Switch, TextExt as _, Tone};

/// How many of a script's latest log lines the page shows.
const LOG_LINES: usize = 5;

/// What the backend last said of the scripts.
#[derive(Default)]
pub struct ScriptsView {
    scripts: Vec<ScriptInfo>,
    /// Why they could not be read (a daemon without scripts, or one that refused).
    error: Option<String>,
}

impl ScriptsView {
    pub fn set(&mut self, result: Result<Vec<ScriptInfo>, String>) {
        match result {
            Ok(scripts) => {
                self.scripts = scripts;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

impl OrfApp {
    pub(crate) fn pref_scripts(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.prefs_view.scripts;
        let reload = Button::new("scripts-reload", t!("scripts-reload"))
            .icon(Icon::Refresh)
            .on_click(cx.listener(|app, _, _, _| app.send(Command::ReloadScripts)));
        let mut list = div().flex().flex_col();
        if view.scripts.is_empty() {
            list = list.child(
                div()
                    .py(px(12.0))
                    .text_color(t.muted)
                    .child(t!("scripts-empty")),
            );
        }
        for (index, script) in view.scripts.iter().enumerate() {
            list = list.child(script_row(index, script, t, cx));
        }
        let mut page = self
            .page(t!("pref-scripts"), t)
            .child(note(t!("scripts-note"), t));
        if let Some(error) = &view.error {
            page = page.child(div().text_color(t.danger).child(error.clone()));
        }
        page.child(
            div()
                .flex()
                .flex_col()
                .child(section_title(t!("scripts-list"), t))
                .child(list)
                .child(div().pt(px(12.0)).child(reload)),
        )
        .into_any_element()
    }
}

fn script_row(
    index: usize,
    script: &ScriptInfo,
    t: &Theme,
    cx: &mut Context<OrfApp>,
) -> AnyElement {
    let (label, tone) = match script.state {
        ScriptState::Running => (t!("scripts-running"), Tone::Ok),
        ScriptState::Failed => (t!("scripts-failed"), Tone::Bad),
        _ => (t!("scripts-off"), Tone::Plain),
    };
    let name = script.name.clone();
    let enabled = script.enabled;
    let switch = Switch::new(("script-switch", index), enabled).on_click(cx.listener(
        move |app, _, _, _| {
            app.send(Command::SetScriptEnabled {
                name: name.clone(),
                enabled: !enabled,
            });
        },
    ));
    let mut details = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .min_w_0()
        .text_size(px(size::SM))
        .text_color(t.muted);
    if script.state == ScriptState::Running {
        let events = if script.events.is_empty() {
            t!("scripts-no-events")
        } else {
            script.events.join(", ")
        };
        details = details
            .child(t!("scripts-events", events = events))
            .child(t!(
                "scripts-counts",
                handled = i64::try_from(script.handled).unwrap_or(i64::MAX),
                errors = i64::try_from(script.errors).unwrap_or(i64::MAX)
            ));
    }
    if let Some(error) = &script.error {
        details = details.child(div().text_color(t.danger).child(error.clone()));
    }
    let skip = script.log.len().saturating_sub(LOG_LINES);
    for line in script.log.iter().skip(skip) {
        details = details.child(div().mono().child(line.clone()));
    }
    div()
        .flex()
        .items_start()
        .gap(px(16.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(t.border_soft)
        .child(switch)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(div().medium().text_color(t.fg).child(script.name.clone()))
                        .child(Badge::new(label).tone(tone).dot()),
                )
                .child(details),
        )
        .into_any_element()
}
