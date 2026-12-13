// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Integrations" page of the preferences: the webhooks and the external scripts the engine
//! runs on events (slskd's `integration.webhooks` and `integration.scripts`). Part of the
//! settings draft; Apply saves it.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, ElementId, IntoElement, ParentElement, SharedString, Styled, div,
};
use orf_api::v1::{
    EVENT_TYPES, HeaderPair, HookRun, HookScript, Integrations, WebhookConfig, WebhookDelivery,
};

use super::prefs::{Section, field, note, section_title};
use crate::app::{OrfApp, act_on_index};
use crate::fmt;
use crate::model::Command;
use crate::t;
use crate::theme::{Theme, metric, size};
use crate::widgets::{
    Badge, Button, Chip, Icon, IconButton, InputField, SecretField, Segmented, Switch, TextExt,
    TextField, Tone,
};

/// The timeout and the attempts a new webhook starts with.
const DEFAULT_TIMEOUT_MS: u64 = 5000;
const DEFAULT_ATTEMPTS: u32 = 1;

/// An element id for the `index`-th control of the `row`-th row of a list.
fn id(name: &'static str, row: usize, index: usize) -> ElementId {
    ElementId::from((SharedString::from(format!("{name}-{row}")), index))
}

struct HeaderRow {
    name: InputField,
    value: SecretField,
}

impl HeaderRow {
    fn new(header: &HeaderPair, cx: &mut gpui::App) -> Self {
        let row = Self {
            name: InputField::new(cx),
            value: SecretField::new(cx),
        };
        row.name.set_text(&header.name, cx);
        row.value.set_text(&header.value, cx);
        row
    }

    fn collect(&self, cx: &gpui::App) -> HeaderPair {
        HeaderPair {
            name: self.name.text(cx).trim().to_owned(),
            value: self.value.text(),
        }
    }
}

struct WebhookRow {
    name: InputField,
    url: InputField,
    timeout: InputField,
    attempts: InputField,
    on: Vec<String>,
    headers: Vec<HeaderRow>,
    ignore_certificate_errors: bool,
    /// What a number that does not parse falls back to.
    timeout_ms: u64,
    attempts_made: u32,
}

impl WebhookRow {
    fn new(hook: &WebhookConfig, cx: &mut gpui::App) -> Self {
        let row = Self {
            name: InputField::new(cx),
            url: InputField::new(cx),
            timeout: InputField::new(cx),
            attempts: InputField::new(cx),
            on: hook.on.clone(),
            headers: hook.headers.iter().map(|h| HeaderRow::new(h, cx)).collect(),
            ignore_certificate_errors: hook.ignore_certificate_errors,
            timeout_ms: hook.timeout_ms,
            attempts_made: hook.attempts,
        };
        row.name.set_text(&hook.name, cx);
        row.url.set_text(&hook.url, cx);
        row.timeout.set_text(&hook.timeout_ms.to_string(), cx);
        row.attempts.set_text(&hook.attempts.to_string(), cx);
        row
    }

    fn blank(cx: &mut gpui::App) -> Self {
        Self::new(
            &WebhookConfig {
                name: String::new(),
                on: Vec::new(),
                url: String::new(),
                headers: Vec::new(),
                ignore_certificate_errors: false,
                timeout_ms: DEFAULT_TIMEOUT_MS,
                attempts: DEFAULT_ATTEMPTS,
            },
            cx,
        )
    }

    fn collect(&self, cx: &gpui::App) -> WebhookConfig {
        WebhookConfig {
            name: self.name.text(cx).trim().to_owned(),
            on: self.on.clone(),
            url: self.url.text(cx).trim().to_owned(),
            headers: self.headers.iter().map(|h| h.collect(cx)).collect(),
            ignore_certificate_errors: self.ignore_certificate_errors,
            timeout_ms: self
                .timeout
                .text(cx)
                .trim()
                .parse()
                .unwrap_or(self.timeout_ms),
            attempts: self
                .attempts
                .text(cx)
                .trim()
                .parse()
                .unwrap_or(self.attempts_made),
        }
    }
}

struct ScriptRow {
    name: InputField,
    on: Vec<String>,
    /// Whether it runs a program rather than a shell command.
    program: bool,
    command: InputField,
    executable: InputField,
    args: InputField,
}

impl ScriptRow {
    fn new(script: &HookScript, cx: &mut gpui::App) -> Self {
        let row = Self {
            name: InputField::new(cx),
            on: script.on.clone(),
            program: matches!(script.run, HookRun::Executable { .. }),
            command: InputField::new(cx),
            executable: InputField::new(cx),
            args: InputField::new(cx),
        };
        row.name.set_text(&script.name, cx);
        match &script.run {
            HookRun::Command { command } => row.command.set_text(command, cx),
            HookRun::Executable { executable, args } => {
                row.executable.set_text(executable, cx);
                row.args.set_text(&join_args(args), cx);
            }
        }
        row
    }

    fn blank(cx: &mut gpui::App) -> Self {
        Self::new(
            &HookScript {
                name: String::new(),
                on: Vec::new(),
                run: HookRun::Command {
                    command: String::new(),
                },
            },
            cx,
        )
    }

    fn collect(&self, cx: &gpui::App) -> HookScript {
        HookScript {
            name: self.name.text(cx).trim().to_owned(),
            on: self.on.clone(),
            run: if self.program {
                HookRun::Executable {
                    executable: self.executable.text(cx).trim().to_owned(),
                    args: split_args(&self.args.text(cx)),
                }
            } else {
                HookRun::Command {
                    command: self.command.text(cx).trim().to_owned(),
                }
            },
        }
    }
}

/// What the page edits: a row for each webhook and script, and what the engine said of the
/// webhooks' calls.
#[derive(Default)]
pub struct IntegrationsForm {
    webhooks: Vec<WebhookRow>,
    scripts: Vec<ScriptRow>,
    /// The last call of each webhook.
    deliveries: Vec<WebhookDelivery>,
    /// The last test, and the webhook it was for.
    tested: Option<(String, Result<WebhookDelivery, String>)>,
    /// The webhook a test is out for.
    testing: Option<String>,
}

impl IntegrationsForm {
    /// Fills the form from the saved integrations.
    pub fn load(&mut self, i: &Integrations, cx: &mut gpui::App) {
        self.webhooks = i.webhooks.iter().map(|h| WebhookRow::new(h, cx)).collect();
        self.scripts = i.scripts.iter().map(|s| ScriptRow::new(s, cx)).collect();
    }

    /// The integrations the form describes.
    pub fn collect(&self, cx: &gpui::App) -> Integrations {
        Integrations {
            webhooks: self.webhooks.iter().map(|h| h.collect(cx)).collect(),
            scripts: self.scripts.iter().map(|s| s.collect(cx)).collect(),
        }
    }

    pub fn on_deliveries(&mut self, deliveries: Vec<WebhookDelivery>) {
        self.deliveries = deliveries;
    }

    /// The answer of a test: the webhook it was for and how it went.
    pub fn on_tested(&mut self, result: Result<WebhookDelivery, String>) {
        let name = match (&result, self.testing.take()) {
            (Ok(delivery), _) => delivery.name.clone(),
            (Err(_), asked) => asked.unwrap_or_default(),
        };
        if let Ok(delivery) = &result {
            // The test is the newest call of that webhook.
            self.deliveries.retain(|d| d.name != delivery.name);
            self.deliveries.push(delivery.clone());
        }
        self.tested = Some((name, result));
    }
}

impl OrfApp {
    pub(crate) fn pref_integrations(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let remote = self.backend.endpoint().is_some();
        let served = self.backend.served().is_some();
        let form = &self.prefs_view.integrations;
        let now = fmt::now_secs();

        let mut hooks = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(section_title(t!("hook-webhooks"), t))
            .child(note(t!("hook-webhooks-note"), t));
        for (row, hook) in form.webhooks.iter().enumerate() {
            hooks = hooks.child(self.webhook_card(row, hook, now, t, cx));
        }
        hooks = hooks.child(
            div().child(
                Button::new("hook-webhook-add", t!("hook-webhook-add"))
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, _, cx| {
                        let row = WebhookRow::blank(cx);
                        app.prefs_view.integrations.webhooks.push(row);
                        cx.notify();
                    })),
            ),
        );

        let mut scripts = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(section_title(t!("hook-scripts"), t))
            .child(note(t!("hook-scripts-note"), t));
        for (row, script) in form.scripts.iter().enumerate() {
            scripts = scripts.child(self.script_card(row, script, t, cx));
        }
        scripts = scripts.child(
            div().child(
                Button::new("hook-script-add", t!("hook-script-add"))
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, _, cx| {
                        let row = ScriptRow::blank(cx);
                        app.prefs_view.integrations.scripts.push(row);
                        cx.notify();
                    })),
            ),
        );

        let libraries = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title(t!("hook-libraries"), t))
            .child(note(t!("hook-libraries-note"), t))
            .child(
                div().child(
                    Button::new("hook-open-automation", t!("hook-open-automation"))
                        .icon(Icon::Auto)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.prefs_view.open(Section::Automation);
                            cx.notify();
                        })),
                ),
            );

        self.page(t!("pref-integrations"), t)
            .child(note(
                if served {
                    t!("hook-applies-served")
                } else if remote {
                    t!("hook-applies-remote")
                } else {
                    t!("hook-applies-local")
                },
                t,
            ))
            .child(hooks)
            .child(scripts)
            .child(libraries)
            .into_any_element()
    }

    fn webhook_card(
        &self,
        row: usize,
        hook: &WebhookRow,
        now: i64,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let form = &self.prefs_view.integrations;
        let name = hook.name.text(cx).trim().to_owned();
        let title = if name.is_empty() {
            t!("hook-webhook-new")
        } else {
            name.clone()
        };
        let events = events_row(row, &hook.on, "hook-event", cx, move |app, event, cx| {
            if let Some(hook) = app.prefs_view.integrations.webhooks.get_mut(row) {
                toggle(&mut hook.on, event);
            }
            cx.notify();
        });

        let mut headers = div().flex().flex_col().gap(px(6.0));
        for (index, header) in hook.headers.iter().enumerate() {
            headers = headers.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        TextField::new(&header.name)
                            .width(160.0)
                            .placeholder(t!("hook-header-name")),
                    )
                    .child(
                        TextField::new(header.value.input())
                            .width(220.0)
                            .mono()
                            .placeholder(t!("hook-header-value")),
                    )
                    .child(
                        IconButton::new(id("hook-header-del", row, index), Icon::Trash)
                            .small()
                            .tooltip(t!("xfer-remove"))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(hook) =
                                    app.prefs_view.integrations.webhooks.get_mut(row)
                                    && index < hook.headers.len()
                                {
                                    hook.headers.remove(index);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        headers = headers.child(
            div().child(
                Button::new(id("hook-header-add", row, 0), t!("hook-header-add"))
                    .small()
                    .icon(Icon::Plus)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let blank = HeaderRow::new(
                            &HeaderPair {
                                name: String::new(),
                                value: String::new(),
                            },
                            cx,
                        );
                        if let Some(hook) = app.prefs_view.integrations.webhooks.get_mut(row) {
                            hook.headers.push(blank);
                        }
                        cx.notify();
                    })),
            ),
        );

        let ignore = Switch::new(id("hook-insecure", row, 0), hook.ignore_certificate_errors)
            .on_click(cx.listener(move |app, _, _, cx| {
                if let Some(hook) = app.prefs_view.integrations.webhooks.get_mut(row) {
                    hook.ignore_certificate_errors = !hook.ignore_certificate_errors;
                }
                cx.notify();
            }));

        let busy = form.testing.as_ref() == Some(&name) && !name.is_empty();
        let test = Button::new(id("hook-test", row, 0), t!("hook-test"))
            .small()
            .icon(Icon::Send)
            .disabled(busy)
            .on_click(cx.listener(move |app, _, _, cx| {
                let view = &mut app.prefs_view.integrations;
                let Some(hook) = view.webhooks.get(row) else {
                    return;
                };
                let webhook = hook.collect(cx);
                view.testing = Some(webhook.name.clone());
                view.tested = None;
                app.send(Command::TestWebhook { webhook });
                cx.notify();
            }));
        let last = form
            .deliveries
            .iter()
            .find(|d| !name.is_empty() && d.name == name);
        let mut delivery = div().flex().flex_col().items_start().gap(px(6.0));
        delivery = delivery.child(match last {
            Some(d) => delivery_line(d, now, t),
            None => div().text_color(t.muted).child(t!("hook-never")),
        });
        delivery = delivery.child(div().child(test));
        if busy {
            delivery = delivery.child(div().text_color(t.muted).child(t!("hook-testing")));
        }
        match &form.tested {
            Some((tested, Ok(d))) if *tested == name => {
                delivery = delivery.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(div().text_color(t.muted).child(t!("hook-test-result")))
                        .child(delivery_line(d, now, t)),
                );
            }
            Some((tested, Err(error))) if *tested == name => {
                delivery = delivery.child(div().text_color(t.danger).child(error.clone()));
            }
            _ => {}
        }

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
        div()
            .flex()
            .flex_col()
            .p(px(12.0))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .rounded(px(metric::RADIUS_MD))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .medium()
                            .text_color(t.fg)
                            .child(title),
                    )
                    .child(
                        IconButton::new(id("hook-del", row, 0), Icon::Trash)
                            .small()
                            .tooltip(t!("xfer-remove"))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let hooks = &mut app.prefs_view.integrations.webhooks;
                                if row < hooks.len() {
                                    hooks.remove(row);
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(field(
                t!("hook-name"),
                t!("hook-name-hint"),
                TextField::new(&hook.name).width(240.0),
                t,
            ))
            .child(field(
                t!("hook-url"),
                t!("hook-url-hint"),
                TextField::new(&hook.url)
                    .width(420.0)
                    .mono()
                    .placeholder("https://"),
                t,
            ))
            .child(field(t!("hook-events"), t!("hook-events-hint"), events, t))
            .child(field(
                t!("hook-headers"),
                t!("hook-headers-hint"),
                headers,
                t,
            ))
            .child(field(
                t!("hook-timeout"),
                t!("hook-timeout-hint"),
                number(&hook.timeout, t!("hook-unit-ms")),
                t,
            ))
            .child(field(
                t!("hook-attempts"),
                t!("hook-attempts-hint"),
                number(&hook.attempts, String::new()),
                t,
            ))
            .child(field(
                t!("hook-insecure"),
                t!("hook-insecure-hint"),
                ignore,
                t,
            ))
            .child(field(t!("hook-last"), t!("hook-last-hint"), delivery, t))
    }

    fn script_card(
        &self,
        row: usize,
        script: &ScriptRow,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let name = script.name.text(cx).trim().to_owned();
        let title = if name.is_empty() {
            t!("hook-script-new")
        } else {
            name
        };
        let events = events_row(
            row,
            &script.on,
            "hook-script-event",
            cx,
            move |app, event, cx| {
                if let Some(script) = app.prefs_view.integrations.scripts.get_mut(row) {
                    toggle(&mut script.on, event);
                }
                cx.notify();
            },
        );
        let kind = Segmented::new(id("hook-run", row, 0), usize::from(script.program))
            .item(t!("hook-run-command"), None)
            .item(t!("hook-run-program"), None)
            .on_select(act_on_index(cx, move |app, i, _, cx| {
                if let Some(script) = app.prefs_view.integrations.scripts.get_mut(row) {
                    script.program = i == 1;
                }
                cx.notify();
            }));
        let mut card = div()
            .flex()
            .flex_col()
            .p(px(12.0))
            .bg(t.surface)
            .border_1()
            .border_color(t.border)
            .rounded(px(metric::RADIUS_MD))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .medium()
                            .text_color(t.fg)
                            .child(title),
                    )
                    .child(
                        IconButton::new(id("hook-script-del", row, 0), Icon::Trash)
                            .small()
                            .tooltip(t!("xfer-remove"))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let scripts = &mut app.prefs_view.integrations.scripts;
                                if row < scripts.len() {
                                    scripts.remove(row);
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(field(
                t!("hook-name"),
                t!("hook-script-name-hint"),
                TextField::new(&script.name).width(240.0),
                t,
            ))
            .child(field(t!("hook-events"), t!("hook-events-hint"), events, t))
            .child(field(t!("hook-run"), t!("hook-run-hint"), kind, t));
        card = if script.program {
            card.child(field(
                t!("hook-program"),
                t!("hook-program-hint"),
                TextField::new(&script.executable).width(420.0).mono(),
                t,
            ))
            .child(field(
                t!("hook-args"),
                t!("hook-args-hint"),
                TextField::new(&script.args).width(420.0).mono(),
                t,
            ))
        } else {
            card.child(field(
                t!("hook-command"),
                t!("hook-command-hint"),
                TextField::new(&script.command).width(420.0).mono(),
                t,
            ))
        };
        card
    }
}

/// The event types as chips, those in `on` lit; a click calls `toggle` with the type.
fn events_row(
    row: usize,
    on: &[String],
    name: &'static str,
    cx: &mut Context<OrfApp>,
    toggle: impl Fn(&mut OrfApp, String, &mut Context<OrfApp>) + Clone + 'static,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(6.0))
        .children(EVENT_TYPES.iter().enumerate().map(|(index, event)| {
            let toggle = toggle.clone();
            Chip::new(id(name, row, index), *event)
                .on(on.iter().any(|e| e == event))
                .on_click(cx.listener(move |app, _, _, cx| toggle(app, (*event).to_owned(), cx)))
        }))
}

/// Adds `event` to `on`, or takes it out if it is there.
fn toggle(on: &mut Vec<String>, event: String) {
    match on.iter().position(|e| *e == event) {
        Some(at) => {
            on.remove(at);
        }
        None => on.push(event),
    }
}

/// A delivery in one line: how it went, the event, when, and the status or the error.
fn delivery_line(d: &WebhookDelivery, now: i64, t: &Theme) -> Div {
    let mut detail = vec![d.event.clone(), fmt::ago(d.at_ms.div_euclid(1000), now)];
    if let Some(status) = d.status {
        detail.push(t!("hook-status", status = i64::from(status)));
    }
    detail.push(t!("hook-attempts-made", n = i64::from(d.attempts)));
    let mut line = div().flex().flex_col().gap(px(2.0)).child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                Badge::new(if d.ok {
                    t!("hook-ok")
                } else {
                    t!("hook-failed")
                })
                .tone(if d.ok { Tone::Ok } else { Tone::Bad })
                .dot(),
            )
            .child(
                div()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(detail.join(" \u{b7} ")),
            ),
    );
    if let Some(error) = &d.error {
        line = line.child(
            div()
                .text_size(px(size::XS))
                .text_color(t.danger)
                .child(error.clone()),
        );
    }
    line
}

/// One argument as it is written in the arguments field.
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains(|c: char| c.is_whitespace() || c == '"' || c == '\\') {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    for c in arg.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The arguments of a program as one line: spaces separate them, and an argument with a space
/// in it is in double quotes.
fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The arguments in a line, as [`join_args`] writes them.
fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_with_spaces_and_quotes_survive_a_round_trip() {
        let args: Vec<String> = ["--name", "My Album", "", "say \"hi\"", "a\\b", "plain"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(split_args(&join_args(&args)), args);
    }

    #[test]
    fn arguments_split_on_spaces_outside_quotes() {
        assert_eq!(
            split_args("  -v  \"two words\" three "),
            vec!["-v", "two words", "three"]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn an_event_toggles_in_and_out() {
        let mut on = vec!["Any".to_owned()];
        toggle(&mut on, "WantAdded".to_owned());
        assert_eq!(on, ["Any", "WantAdded"]);
        toggle(&mut on, "Any".to_owned());
        assert_eq!(on, ["WantAdded"]);
    }
}
