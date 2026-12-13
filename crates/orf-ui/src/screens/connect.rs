// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! First run, signing in and what a failed connection looks like: full-window cards.

use web_time::Instant;

use crate::theme::px;
use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Rgba, Styled, Window, div, linear_color_stop,
    linear_gradient,
};

use super::common::{fine, label};
use crate::app::{OrfApp, Screen};
use crate::fmt;
use crate::model::{Command, Conn, ImportSource, Settings, ShareRoot};
use crate::t;
use crate::theme::{FONT_DISPLAY, ThemeExt as _, size};
use crate::widgets::{
    Badge, Button, Icon, InputField, SecretField, StringTone, TextExt, TextField, Tone, icon, mark,
    string,
};

pub struct ConnectScreen {
    pub username: InputField,
    pub password: SecretField,
    pub port: InputField,
    pub share: InputField,
    /// Whether the session was started (by the first-run form or at launch).
    pub started: bool,
    /// The user signed in from the form: the port check and its result follow.
    pub after_signin: bool,
    /// The user chose to work without a connection.
    pub dismissed: bool,
    attempt: Option<Instant>,
    took: Option<f32>,
    failed_at: Option<i64>,
    loaded: bool,
}

/// How far a step of the sign-in has got.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Todo,
    Run,
    Ok,
    Bad,
}

impl ConnectScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            username: InputField::new(cx),
            password: SecretField::new(cx),
            port: InputField::new(cx),
            share: InputField::new(cx),
            started: false,
            after_signin: false,
            dismissed: false,
            attempt: None,
            took: None,
            failed_at: None,
            loaded: false,
        }
    }

    /// Fills the form from the saved settings, once.
    pub fn load(&mut self, settings: &Settings, cx: &mut gpui::App) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.username.set_text(&settings.username, cx);
        self.password.set_text(&settings.password, cx);
        self.port.set_text(&settings.listen_port.to_string(), cx);
        let share = settings
            .shares
            .first()
            .map(|s| s.path.clone())
            .unwrap_or_default();
        self.share.set_text(&share, cx);
    }

    pub fn on_conn(&mut self, conn: &Conn, was_online: bool) {
        match conn {
            Conn::Connecting => {
                self.attempt = Some(Instant::now());
                self.took = None;
                self.dismissed = false;
            }
            Conn::Online { .. } if !was_online => {
                self.took = self.attempt.map(|at| at.elapsed().as_secs_f32());
                self.dismissed = false;
            }
            Conn::Failed { .. } => self.failed_at = Some(crate::log::now_ms() / 1000),
            _ => {}
        }
    }
}

fn looks_like_bad_password(reason: &str) -> bool {
    let lower = reason.to_lowercase();
    lower.contains("password") || lower.contains("invalidpass") || lower.contains("authentic")
}

impl OrfApp {
    /// The card that replaces the screens while there is nothing to show yet, if any.
    pub(crate) fn render_gate(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.settings_loaded {
            return Some(self.stage(cx, vec![], None));
        }
        if !self.settings.has_account() && !self.connect.dismissed {
            return Some(self.first_run(cx));
        }
        if self.connect.dismissed {
            return None;
        }
        match self.conn.clone() {
            Conn::Failed { reason } if looks_like_bad_password(&reason) => {
                Some(self.login_failed(&reason, cx))
            }
            Conn::Failed { reason } => Some(self.disconnected(&reason, cx)),
            Conn::Connecting => Some(self.connecting(cx)),
            Conn::Online { .. } if self.connect.after_signin => match self.port.clone() {
                Some(report) if report.ok => Some(self.port_ok(cx)),
                Some(report) => {
                    Some(self.port_check(&report.advice, report.external.as_deref(), cx))
                }
                None => Some(self.connecting(cx)),
            },
            Conn::Offline if !self.connect.started => Some(self.connecting(cx)),
            _ => None,
        }
    }

    /// The stage: a faint glow from the top, the brass string coming down to the card.
    fn stage(
        &self,
        cx: &mut Context<Self>,
        children: Vec<AnyElement>,
        border: Option<Rgba>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let card = (!children.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(16.0))
                .w(px(440.0))
                .p(px(24.0))
                .bg(t.surface)
                .border_1()
                .border_color(border.unwrap_or(t.border))
                .rounded(px(12.0))
                .shadow(t.shadow_dialog.boxes())
                .children(children)
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .items_center()
            .overflow_hidden()
            .bg(linear_gradient(
                180.0,
                linear_color_stop(t.surface_2, 0.0),
                linear_color_stop(t.panel, 0.7),
            ))
            .child(
                div()
                    .flex_1()
                    .w(px(2.0))
                    .bg(crate::theme::alpha(t.accent, 0.7)),
            )
            .children(card)
            .child(div().flex_1())
            .into_any_element()
    }

    fn heading(&self, text: String, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme();
        div()
            .font_family(FONT_DISPLAY)
            .font_weight(gpui::FontWeight(450.0))
            .text_size(px(size::XL))
            .line_height(gpui::relative(1.1))
            .text_color(t.fg)
            .child(text)
    }

    fn field(
        &self,
        name: String,
        input: impl IntoElement,
        hint: Option<(String, bool)>,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let t = cx.theme();
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(label(name, t))
            .child(input)
            .children(hint.map(|(text, bad)| {
                let mut f = fine(text, t);
                if bad {
                    f = f.text_color(t.danger);
                }
                f
            }))
    }

    fn stepper(&self, steps: Vec<(Step, String, String)>, cx: &Context<Self>) -> gpui::Div {
        let t = cx.theme().clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .children(steps.into_iter().map(|(step, text, detail)| {
                let (color, glyph) = match step {
                    Step::Ok => (t.success, Icon::Check),
                    Step::Bad => (t.danger, Icon::X),
                    Step::Run => (t.accent, Icon::Refresh),
                    Step::Todo => (t.string_track, Icon::Clock),
                };
                let glyph_color = match step {
                    Step::Todo => t.meta,
                    Step::Run => t.accent_fg,
                    _ => color,
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_none()
                            .size(px(22.0))
                            .rounded_full()
                            .border_2()
                            .border_color(color)
                            .child(icon(glyph, 12.0, glyph_color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if step == Step::Todo { t.muted } else { t.fg })
                            .child(text),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .max_w(gpui::relative(0.6))
                            .text_size(px(size::XS))
                            .num()
                            .text_color(t.muted)
                            .child(detail),
                    )
            }))
    }

    fn first_run(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let c = &self.connect;
        let submit = |app: &mut OrfApp, _: &mut Window, cx: &mut Context<OrfApp>| app.sign_in(cx);
        let user = TextField::new(&c.username)
            .large()
            .on_submit(crate::app::act_on(cx, submit));
        let pass = TextField::new(c.password.input())
            .large()
            .on_submit(crate::app::act_on(cx, submit));
        let port = TextField::new(&c.port).large();
        let share = TextField::new(&c.share).large().placeholder("~/Music");
        let children = vec![
            div()
                .flex()
                .justify_center()
                .child(mark(44.0, t.fg, t.accent))
                .into_any_element(),
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(self.heading(t!("connect-welcome"), cx))
                .child(div().text_color(t.muted).child(t!("connect-welcome-body")))
                .into_any_element(),
            self.field(t!("connect-username"), user, None, cx)
                .into_any_element(),
            self.field(
                t!("connect-password"),
                div().relative().child(pass).child(
                    div().absolute().right(px(10.0)).top(px(10.0)).child(icon(
                        Icon::Lock,
                        16.0,
                        t.meta,
                    )),
                ),
                Some((t!("connect-password-hint"), false)),
                cx,
            )
            .into_any_element(),
            div()
                .flex()
                .gap(px(12.0))
                .items_start()
                .child(div().flex_1().child(self.field(
                    t!("connect-port"),
                    port,
                    Some((t!("connect-port-hint"), false)),
                    cx,
                )))
                .child(
                    div()
                        .flex_1()
                        .child(self.field(t!("connect-share"), share, None, cx)),
                )
                .into_any_element(),
            Button::new("sign-in", t!("connect-sign-in"))
                .primary()
                .large()
                .full()
                .on_click(cx.listener(|app, _, _, cx| app.sign_in(cx)))
                .into_any_element(),
            div().h(px(1.0)).bg(t.border).into_any_element(),
            // The question on its own line and the two buttons sharing the card's width: side by
            // side they are wider than the card, in English already and more so in Italian.
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(div().text_color(t.muted).child(t!("connect-other-client")))
                .child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            div().flex_1().min_w_0().child(
                                Button::new("import-nicotine", t!("connect-import-nicotine"))
                                    .full()
                                    .on_click(cx.listener(|app, _, _, _| {
                                        app.send(Command::Import(ImportSource::Nicotine))
                                    })),
                            ),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Button::new("import-slskd", t!("connect-import-slskd"))
                                    .full()
                                    .on_click(cx.listener(|app, _, _, _| {
                                        app.send(Command::Import(ImportSource::Slskd))
                                    })),
                            ),
                        ),
                )
                .into_any_element(),
        ];
        self.stage(cx, children, None)
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let c = &self.connect;
        let mut settings = self.settings.clone();
        settings.username = c.username.text(cx).trim().to_owned();
        let typed = c.password.text();
        if !typed.is_empty() {
            settings.password = typed;
        }
        if let Ok(port) = c.port.text(cx).trim().parse::<u16>() {
            settings.listen_port = port;
        }
        let share = c.share.text(cx).trim().to_owned();
        if !share.is_empty() {
            let share = expand_home(&share);
            let name = fmt::folder_name(&share).to_owned();
            settings.shares = vec![ShareRoot {
                path: share,
                name,
                level: "public".into(),
            }];
        }
        if settings.username.is_empty() || settings.password.is_empty() {
            self.toast(Icon::Alert, t!("connect-need-credentials"), cx);
            return;
        }
        self.connect.started = true;
        self.connect.after_signin = true;
        self.connect.dismissed = false;
        self.port = None;
        self.send(Command::SaveSettings {
            settings: Box::new(settings),
            connect: true,
        });
        cx.notify();
    }

    fn connecting(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let online = self.conn.is_online();
        let user = if self.settings.username.is_empty() {
            "…".to_owned()
        } else {
            self.settings.username.clone()
        };
        let took = self
            .connect
            .took
            .map(|s| format!("{s:.1} s"))
            .unwrap_or_default();
        let port_step = match (&self.port, online) {
            (Some(report), true) if report.ok => (Step::Ok, String::new()),
            (Some(_), true) => (Step::Bad, String::new()),
            (None, true) => (Step::Run, "…".into()),
            _ => (Step::Todo, String::new()),
        };
        let shared = self.stats.shared_files;
        let steps = vec![
            (
                if online { Step::Ok } else { Step::Run },
                t!("connect-step-server", server = self.settings.server.clone()),
                took.clone(),
            ),
            (
                if online { Step::Ok } else { Step::Todo },
                t!("connect-step-sign-in", user = user),
                String::new(),
            ),
            (
                port_step.0,
                t!(
                    "connect-step-port",
                    port = i64::from(self.settings.listen_port)
                ),
                port_step.1,
            ),
            (
                if shared > 0 && online {
                    Step::Ok
                } else {
                    Step::Todo
                },
                t!("connect-step-shares", n = fmt::count(shared)),
                String::new(),
            ),
        ];
        let done = steps.iter().filter(|(s, _, _)| *s == Step::Ok).count() as f32;
        let fraction = (done / steps.len() as f32).max(0.08);
        let children = vec![
            div()
                .flex()
                .justify_center()
                .child(mark(44.0, t.fg, t.accent))
                .into_any_element(),
            self.heading(t!("connect-connecting"), cx)
                .flex()
                .justify_center()
                .into_any_element(),
            self.stepper(steps, cx).into_any_element(),
            div()
                .my(px(6.0))
                .child(string(fraction, StringTone::Active, true, &t))
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().child(fine(t!("connect-slow"), &t)))
                .child(
                    Button::new("cancel-connect", t!("cancel"))
                        .small()
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.send(Command::Disconnect);
                            app.connect.dismissed = true;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        ];
        self.stage(cx, children, None)
    }

    fn disconnected(&mut self, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let at = self.connect.failed_at.map(fmt::hhmm).unwrap_or_default();
        let held = self
            .transfers
            .iter()
            .filter(|x| x.state.is_active())
            .count();
        let children = vec![
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::WifiOff, 24.0, t.warn))
                .child(self.heading(t!("connect-disconnected"), cx))
                .into_any_element(),
            div()
                .text_size(px(size::BASE))
                .text_color(t.muted)
                .child(t!(
                    "connect-disconnected-body",
                    at = at,
                    reason = reason.to_owned()
                ))
                .into_any_element(),
            self.stepper(
                vec![(Step::Bad, t!("connect-attempt-failed"), reason.to_owned())],
                cx,
            )
            .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("reconnect", t!("connect-reconnect"))
                        .primary()
                        .on_click(cx.listener(|app, _, _, _| app.send(Command::Connect))),
                )
                .child(
                    Button::new("work-offline", t!("connect-work-offline")).on_click(cx.listener(
                        |app, _, _, cx| {
                            app.connect.dismissed = true;
                            cx.notify();
                        },
                    )),
                )
                .child(div().flex_1())
                .child(fine(t!("connect-queue-kept", n = held as i64), &t))
                .into_any_element(),
        ];
        self.stage(cx, children, Some(t.warn))
    }

    fn login_failed(&mut self, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let user = self.settings.username.clone();
        let pass = TextField::new(self.connect.password.input())
            .large()
            .error(true)
            .on_submit(crate::app::act_on(cx, |app, _, cx| app.retry_login(cx)));
        let children = vec![
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(Icon::Alert, 24.0, t.danger))
                .child(self.heading(t!("connect-wrong-password"), cx))
                .into_any_element(),
            div()
                .text_size(px(size::BASE))
                .text_color(t.muted)
                .child(t!("connect-wrong-password-body", user = user))
                .into_any_element(),
            self.field(
                t!("connect-password"),
                pass,
                Some((reason.to_owned(), true)),
                cx,
            )
            .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("try-again", t!("connect-try-again"))
                        .primary()
                        .on_click(cx.listener(|app, _, _, cx| app.retry_login(cx))),
                )
                .child(
                    Button::new("other-name", t!("connect-other-name")).on_click(cx.listener(
                        |app, _, _, cx| {
                            app.settings.username.clear();
                            app.connect.started = false;
                            cx.notify();
                        },
                    )),
                )
                .into_any_element(),
        ];
        self.stage(cx, children, Some(t.danger))
    }

    fn retry_login(&mut self, cx: &mut Context<Self>) {
        let mut settings = self.settings.clone();
        let typed = self.connect.password.text();
        if !typed.is_empty() {
            settings.password = typed;
        }
        self.connect.after_signin = true;
        self.send(Command::SaveSettings {
            settings: Box::new(settings),
            connect: true,
        });
        cx.notify();
    }

    fn port_check(
        &mut self,
        advice: &str,
        external: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let port = self.settings.listen_port;
        let seen = external.map_or(Step::Todo, |_| Step::Ok);
        let children = vec![
            div()
                .flex()
                .child(
                    Badge::new(t!("connect-port-closed", port = i64::from(port))).tone(Tone::Bad),
                )
                .into_any_element(),
            self.heading(t!("connect-unreachable"), cx)
                .into_any_element(),
            div()
                .text_size(px(size::BASE))
                .text_color(t.muted)
                .child(t!("connect-unreachable-body"))
                .into_any_element(),
            self.stepper(
                vec![
                    (
                        seen,
                        t!("connect-sees-you"),
                        external.unwrap_or_default().to_owned(),
                    ),
                    (
                        Step::Bad,
                        t!("connect-tcp-outside", port = i64::from(port)),
                        String::new(),
                    ),
                ],
                cx,
            )
            .into_any_element(),
            fine(advice.to_owned(), &t).into_any_element(),
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("check-again", t!("connect-check-again"))
                        .primary()
                        .icon(Icon::Refresh)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.port = None;
                            app.send(Command::CheckPort);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("other-port", t!("connect-other-port")).on_click(cx.listener(
                        |app, _, _, cx| {
                            app.connect.after_signin = false;
                            app.go(Screen::Prefs, cx);
                        },
                    )),
                )
                .child(div().flex_1())
                .child(
                    Button::new("continue-anyway", t!("connect-continue"))
                        .ghost()
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.connect.after_signin = false;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        ];
        self.stage(cx, children, None)
    }

    fn port_ok(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let port = self.settings.listen_port;
        let files = self.stats.shared_files;
        let children = vec![
            div()
                .flex()
                .child(Badge::new(t!("connect-port-open", port = i64::from(port))).tone(Tone::Ok))
                .into_any_element(),
            self.heading(t!("connect-reachable"), cx).into_any_element(),
            div()
                .text_color(t.muted)
                .child(t!("connect-reachable-body", files = fmt::count(files)))
                .into_any_element(),
            Button::new("start-searching", t!("connect-start"))
                .primary()
                .large()
                .on_click(cx.listener(|app, _, _, cx| {
                    app.connect.after_signin = false;
                    app.go(Screen::Search, cx);
                }))
                .into_any_element(),
        ];
        self.stage(cx, children, None)
    }
}

/// `~/Music` as a path under the home folder; other paths stay as typed.
#[cfg(not(target_arch = "wasm32"))]
fn expand_home(path: &str) -> String {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix("~/")
    };
    match (rest, dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).display().to_string(),
        _ => path.to_owned(),
    }
}

/// The folder is on the daemon's machine, which the browser knows nothing about: as typed.
#[cfg(target_arch = "wasm32")]
fn expand_home(path: &str) -> String {
    path.to_owned()
}
