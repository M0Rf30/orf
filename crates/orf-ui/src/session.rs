// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window of a UI that attaches to an `orfd`: the browser's, and the desktop's with
//! `--remote`. It finds the daemon, asks for the credentials when it needs them, and then hands
//! the window to [`OrfApp`] over a [`RemoteBackend`].

use std::future::Future;
use std::sync::Arc;

use crate::theme::px;
use futures::channel::oneshot;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div,
    linear_color_stop, linear_gradient, relative,
};
use orf_api::client::{Auth, Client, Error as ApiError};

use crate::app::{OrfApp, SignedOut};
use crate::backend::{Backend, Served};
use crate::log::LogHub;
use crate::remote::{Endpoint, MaybeSend, RemoteBackend, Rt, label};
use crate::screens::common::{fine, label as field_label};
use crate::t;
use crate::theme::{FONT_DISPLAY, ThemeExt as _, font_ui, metric, size};
use crate::uiprefs::UiPrefs;
use crate::widgets::{Button, Icon, IconButton, InputField, SecretField, TextField, icon, mark};

/// What the window knows about the daemon before the user says anything.
#[derive(Clone, Default)]
pub struct Boot {
    /// The address of the daemon the page itself was served by (the browser only): sign-in then
    /// rides on a cookie that JavaScript never sees.
    pub origin: Option<String>,
    /// An address from the command line, tried in front of what was saved.
    pub url: Option<String>,
    /// An API key from the command line or the environment.
    pub api_key: Option<String>,
    /// The server this desktop runs from its own engine (the desktop only): the window attaches
    /// to it at once, with the key made up for this run, and remembers nothing of it.
    pub served: Option<Served>,
}

/// How a try to reach the daemon ended.
enum Reached {
    Daemon(Endpoint),
    /// The daemon wants credentials.
    Locked(Endpoint),
    Failed(String),
}

enum Phase {
    /// Looking for the daemon the window was started with.
    Probing,
    Gate,
    App(Entity<OrfApp>),
}

/// Which credentials the form takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Key,
    Account,
}

/// The window's root view.
pub struct Root {
    phase: Phase,
    rt: Rt,
    log: LogHub,
    boot: Boot,
    prefs: UiPrefs,
    way: Way,
    address: InputField,
    key: SecretField,
    user: InputField,
    password: SecretField,
    /// What went wrong, for the form to show.
    problem: Option<Problem>,
    busy: bool,
    /// The `slsk://` links that came before the app was there to open them.
    #[cfg(not(target_arch = "wasm32"))]
    links: Vec<String>,
}

/// Why the form is showing.
enum Problem {
    /// The daemon could not be reached; the text says why.
    Unreachable(String),
    /// The credentials were not accepted, or ended.
    Refused(String),
}

/// Runs `work` where the network lives and gives its result back to the window's executor.
fn offload<T: MaybeSend + 'static>(
    rt: &Rt,
    work: impl Future<Output = T> + MaybeSend + 'static,
) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    rt.spawn(async move {
        let _ = tx.send(work.await);
    });
    rx
}

/// Whether `url` is where the page came from.
fn same_origin(boot: &Boot, url: &str) -> bool {
    boot.origin
        .as_deref()
        .is_some_and(|origin| origin.trim_end_matches('/') == url.trim_end_matches('/'))
}

/// The `scheme://host` a typed address means; a bare `host:port` is plain HTTP.
fn normalize(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    if address.contains("://") {
        address.to_owned()
    } else {
        format!("http://{address}")
    }
}

async fn reach(endpoint: Endpoint) -> Reached {
    let client = Client::new(&endpoint.url, endpoint.auth.clone());
    match client.session().await {
        Ok(_) => Reached::Daemon(endpoint),
        Err(ApiError::Status {
            status: 401 | 403, ..
        }) => Reached::Locked(endpoint),
        Err(error) => Reached::Failed(error.to_string()),
    }
}

/// Signs in with an account: the cookie where the page and the daemon share an origin, the
/// token otherwise.
async fn sign_in(url: String, same_origin: bool, user: String, password: String) -> Reached {
    let client = Client::new(&url, Auth::None);
    let token = match client.login(&user, &password).await {
        Ok(token) => token,
        Err(ApiError::Status { status: 401, .. }) => {
            return Reached::Locked(Endpoint {
                url,
                auth: Auth::None,
            });
        }
        Err(error) => return Reached::Failed(error.to_string()),
    };
    if same_origin {
        let cookie = Endpoint {
            url: url.clone(),
            auth: Auth::Cookie,
        };
        if matches!(reach(cookie.clone()).await, Reached::Daemon(_)) {
            return Reached::Daemon(cookie);
        }
    }
    reach(Endpoint {
        url,
        auth: Auth::Bearer(token.token),
    })
    .await
}

impl Root {
    pub fn new(
        prefs: UiPrefs,
        boot: Boot,
        rt: Rt,
        log: LogHub,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut root = Self {
            phase: Phase::Probing,
            rt,
            log,
            way: Way::Key,
            address: InputField::new(cx),
            key: SecretField::new(cx),
            user: InputField::new(cx),
            password: SecretField::new(cx),
            problem: None,
            busy: false,
            #[cfg(not(target_arch = "wasm32"))]
            links: Vec::new(),
            boot,
            prefs,
        };
        root.start(window, cx);
        root
    }

    /// The first thing to try: what the command line says, what was saved, the page's own
    /// daemon.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The server of this desktop is already up and the key is made up for this run: there is
        // nothing to ask, and its address is not the user's to remember. The backend keeps
        // trying should the server restart.
        if let Some(served) = self.boot.served.clone() {
            let endpoint = Endpoint {
                url: served.url.clone(),
                auth: Auth::ApiKey(served.api_key.clone()),
            };
            self.attach(endpoint, Some(served), window, cx);
            return;
        }
        let saved = &self.prefs.remote;
        let url = self
            .boot
            .url
            .clone()
            .or_else(|| (!saved.url.is_empty()).then(|| saved.url.clone()));
        let remembered = url
            .as_deref()
            .is_some_and(|url| saved.url.trim_end_matches('/') == url.trim_end_matches('/'));
        let endpoint = match (url, &self.boot.origin) {
            (Some(url), _) => {
                let auth = if let Some(key) = &self.boot.api_key {
                    Auth::ApiKey(key.clone())
                } else if remembered && !saved.token.is_empty() {
                    Auth::Bearer(saved.token.clone())
                } else if remembered && !saved.api_key.is_empty() {
                    Auth::ApiKey(saved.api_key.clone())
                } else if same_origin(&self.boot, &url) {
                    Auth::Cookie
                } else {
                    Auth::None
                };
                Some(Endpoint {
                    url: url.trim_end_matches('/').to_owned(),
                    auth,
                })
            }
            (None, Some(origin)) => Some(Endpoint {
                url: origin.trim_end_matches('/').to_owned(),
                auth: Auth::Cookie,
            }),
            (None, None) => None,
        };
        let Some(endpoint) = endpoint else {
            self.phase = Phase::Gate;
            return;
        };
        self.address.set_text(&endpoint.url, cx);
        // On the page's own address nothing is said when there is no daemon behind it: the
        // form just opens.
        let quiet = self.boot.url.is_none() && saved.url.is_empty();
        self.try_endpoint(endpoint, quiet, window, cx);
    }

    fn try_endpoint(
        &mut self,
        endpoint: Endpoint,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        let rx = offload(&self.rt, reach(endpoint));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(reached) = rx.await else { return };
            let _ = this.update_in(cx, |root, window, cx| {
                root.reached(reached, quiet, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn reached(
        &mut self,
        reached: Reached,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match reached {
            Reached::Daemon(endpoint) => self.open(endpoint, window, cx),
            Reached::Locked(endpoint) => {
                self.address.set_text(&endpoint.url, cx);
                let signed_in = !matches!(endpoint.auth, Auth::None | Auth::Cookie);
                self.problem = signed_in.then(|| Problem::Refused(t!("gate-refused")));
                self.phase = Phase::Gate;
            }
            Reached::Failed(reason) => {
                self.problem = (!quiet).then_some(Problem::Unreachable(reason));
                self.phase = Phase::Gate;
            }
        }
        cx.notify();
    }

    /// Opens the app over the daemon and keeps what lets the next start skip the form.
    fn open(&mut self, endpoint: Endpoint, window: &mut Window, cx: &mut Context<Self>) {
        let remote = &mut self.prefs.remote;
        remote.url = if same_origin(&self.boot, &endpoint.url) {
            String::new()
        } else {
            endpoint.url.clone()
        };
        remote.token.clear();
        remote.api_key.clear();
        match &endpoint.auth {
            Auth::Bearer(token) => remote.token.clone_from(token),
            Auth::ApiKey(key) => remote.api_key.clone_from(key),
            Auth::None | Auth::Cookie => {}
        }
        self.prefs.save();
        self.attach(endpoint, None, window, cx);
    }

    /// Opens the app over the daemon at `endpoint`; `served` when it is this desktop's own.
    fn attach(
        &mut self,
        endpoint: Endpoint,
        served: Option<Served>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let backend: Arc<dyn Backend> = Arc::new(RemoteBackend::start(
            endpoint,
            served,
            self.rt.clone(),
            self.log.clone(),
        ));
        let prefs = self.prefs.clone();
        let app = cx.new(|cx| OrfApp::new(backend, prefs, window, cx));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let links = std::mem::take(&mut self.links);
            app.update(cx, |app, cx| app.open_links(links, cx));
        }
        cx.subscribe_in(&app, window, |root, _, _: &SignedOut, window, cx| {
            root.signed_out(window, cx);
        })
        .detach();
        self.problem = None;
        self.phase = Phase::App(app);
    }

    /// A launch asked for the window: bring it forward, and open its links in the app, or keep
    /// them for when the form lets it in.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn on_request(
        &mut self,
        request: crate::instance::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.phase {
            Phase::App(app) => app.update(cx, |app, cx| app.on_request(request, window, cx)),
            Phase::Probing | Phase::Gate => {
                crate::instance::raise(window, request.token.as_deref());
                self.links.extend(request.links);
            }
        }
    }

    fn signed_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // In the browser the page's own HTML form signs in (so that paste and password managers
        // work): a reload finds no session and brings it back.
        #[cfg(target_arch = "wasm32")]
        if let Some(window) = web_sys::window() {
            let _ = window.location().reload();
            return;
        }
        // The app kept the preferences while it ran; what Root holds is from before.
        if let Phase::App(app) = &self.phase {
            self.prefs = app.read(cx).prefs.clone();
        }
        self.prefs.remote.token.clear();
        self.prefs.remote.api_key.clear();
        self.prefs.save();
        // The form is what the window shows now, and the tray went with the app.
        #[cfg(target_os = "linux")]
        window.set_visible(true);
        #[cfg(not(target_os = "linux"))]
        let _ = window;
        self.problem = Some(Problem::Refused(t!("gate-ended")));
        self.password.set_text("", cx);
        self.key.set_text("", cx);
        self.phase = Phase::Gate;
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let url = normalize(&self.address.text(cx));
        if url == "http://" {
            self.problem = Some(Problem::Unreachable(t!("gate-need-address")));
            cx.notify();
            return;
        }
        self.address.set_text(&url, cx);
        self.busy = true;
        self.problem = None;
        let same = same_origin(&self.boot, &url);
        let rx = match self.way {
            Way::Key => {
                let key = self.key.text();
                let endpoint = Endpoint {
                    url,
                    auth: if key.is_empty() {
                        Auth::None
                    } else {
                        Auth::ApiKey(key)
                    },
                };
                offload(&self.rt, reach(endpoint))
            }
            Way::Account => {
                let (user, password) = (self.user.text(cx).trim().to_owned(), self.password.text());
                offload(&self.rt, sign_in(url, same, user, password))
            }
        };
        let account = self.way == Way::Account;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(reached) = rx.await else { return };
            let _ = this.update_in(cx, |root, window, cx| {
                root.busy = false;
                match reached {
                    Reached::Locked(_) => {
                        root.problem = Some(Problem::Refused(if account {
                            t!("gate-wrong-account")
                        } else {
                            t!("gate-wrong-key")
                        }));
                        cx.notify();
                    }
                    other => root.reached(other, false, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        crate::system_look::toggle_theme(&mut self.prefs, cx);
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let theme_icon = if t.dark { Icon::Sun } else { Icon::Moon };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .h(px(metric::TITLEBAR))
            .pl(px(16.0))
            .pr(px(12.0))
            .bg(t.titlebar)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .child(mark(26.0, t.fg, t.accent))
                    .child(
                        div()
                            .font_family(FONT_DISPLAY)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(px(22.0))
                            .line_height(relative(1.0))
                            .text_color(t.fg)
                            .child("orf"),
                    ),
            )
            .child(div().flex_1())
            .child(
                IconButton::new("theme", theme_icon)
                    .tooltip(t!("tip-theme"))
                    .on_click(cx.listener(|root, _, _, cx| root.toggle_theme(cx))),
            )
    }

    /// The stage of the connect screens: the brass string comes down to the card.
    fn stage(&self, card: AnyElement, wide: bool, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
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
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w_full()
                    .px(px(if wide { 0.0 } else { 24.0 }))
                    .justify_center()
                    .child(card),
            )
            .child(div().flex_1())
            .into_any_element()
    }

    fn form(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let wide = window.viewport_size().width >= px(520.0);
        let https = self
            .boot
            .origin
            .as_deref()
            .is_some_and(|origin| origin.starts_with("https:"));
        let typed = self.address.text(cx);
        let blocked = https && normalize(&typed).starts_with("http://");
        let unreachable = matches!(self.problem, Some(Problem::Unreachable(_)));
        let submit = |root: &mut Root, window: &mut Window, cx: &mut Context<Root>| {
            root.connect(window, cx);
        };
        let me = cx.entity();
        let on_submit = move |window: &mut Window, cx: &mut gpui::App| {
            me.update(cx, |root, cx| submit(root, window, cx));
        };
        let address = TextField::new(&self.address)
            .large()
            .error(unreachable)
            .on_submit(on_submit.clone());
        let mut children: Vec<AnyElement> = Vec::new();
        if unreachable {
            children.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(icon(Icon::Alert, 20.0, t.danger))
                    .child(heading(t!("gate-unreachable"), cx))
                    .into_any_element(),
            );
        } else {
            children.push(
                div()
                    .flex()
                    .justify_center()
                    .child(mark(44.0, t.fg, t.accent))
                    .into_any_element(),
            );
            children.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(heading(t!("gate-title"), cx))
                    .child({
                        let before = t!("gate-body-before");
                        let range = before.len() + 1..before.len() + 1 + "orfd".len();
                        let text = format!("{before} orfd {}", t!("gate-body-after"));
                        div().text_color(t.muted).child(
                            gpui::StyledText::new(text).with_highlights([(
                                range,
                                gpui::HighlightStyle {
                                    font_weight: Some(gpui::FontWeight::SEMIBOLD),
                                    ..Default::default()
                                },
                            )]),
                        )
                    })
                    .into_any_element(),
            );
        }
        children.push(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(field_label(t!("gate-address"), &t))
                .child(address)
                .child(match &self.problem {
                    Some(Problem::Unreachable(reason)) if blocked => {
                        fine(t!("gate-https-blocks"), &t).text_color(t.danger)
                    }
                    Some(Problem::Unreachable(reason)) => {
                        fine(reason.clone(), &t).text_color(t.danger)
                    }
                    _ => fine(t!("gate-address-hint"), &t),
                })
                .into_any_element(),
        );
        if unreachable && blocked {
            children.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .p(px(14.0))
                    .rounded(px(metric::RADIUS_MD))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.panel)
                    .text_size(px(size::SM))
                    .text_color(t.muted)
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.fg)
                            .child(t!("gate-fix-title")),
                    )
                    .child(t!("gate-fix-https"))
                    .child(t!("gate-fix-direct"))
                    .child(t!("gate-fix-cors"))
                    .into_any_element(),
            );
        }
        match self.way {
            Way::Key => {
                let key = TextField::new(self.key.input())
                    .large()
                    .on_submit(on_submit.clone());
                children.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field_label(t!("gate-api-key"), &t))
                        .child(key)
                        .child(match &self.problem {
                            Some(Problem::Refused(text)) => {
                                fine(text.clone(), &t).text_color(t.danger)
                            }
                            _ => fine(t!("gate-api-key-hint"), &t),
                        })
                        .into_any_element(),
                );
            }
            Way::Account => {
                let user = TextField::new(&self.user)
                    .large()
                    .on_submit(on_submit.clone());
                let password = TextField::new(self.password.input())
                    .large()
                    .on_submit(on_submit.clone());
                children.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(field_label(t!("gate-username"), &t))
                                .child(user),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(field_label(t!("gate-password"), &t))
                                .child(password)
                                .child(match &self.problem {
                                    Some(Problem::Refused(text)) => {
                                        fine(text.clone(), &t).text_color(t.danger)
                                    }
                                    _ => fine(t!("gate-account-hint"), &t),
                                }),
                        )
                        .into_any_element(),
                );
            }
        }
        let primary = if unreachable && blocked {
            t!("gate-use-https")
        } else if self.busy {
            t!("gate-connecting")
        } else {
            t!("gate-connect")
        };
        let mut actions = div().flex().gap(px(8.0)).child(
            Button::new("connect", primary)
                .primary()
                .large()
                .full()
                .disabled(self.busy)
                .on_click(cx.listener(|root, _, window, cx| {
                    let typed = normalize(&root.address.text(cx));
                    if let Some(rest) = typed.strip_prefix("http://")
                        && root
                            .problem
                            .as_ref()
                            .is_some_and(|p| matches!(p, Problem::Unreachable(_)))
                        && root
                            .boot
                            .origin
                            .as_deref()
                            .is_some_and(|o| o.starts_with("https:"))
                    {
                        root.address.set_text(&format!("https://{rest}"), cx);
                    }
                    root.connect(window, cx);
                })),
        );
        if unreachable && blocked {
            actions = actions.child(
                Button::new("retry", t!("gate-retry"))
                    .large()
                    .on_click(cx.listener(|root, _, window, cx| root.connect(window, cx))),
            );
        }
        children.push(actions.into_any_element());
        children.push(
            div()
                .id("way")
                .cursor_pointer()
                .text_size(px(size::SM))
                .text_color(t.accent)
                .on_click(cx.listener(|root, _, _, cx| {
                    root.way = if root.way == Way::Key {
                        Way::Account
                    } else {
                        Way::Key
                    };
                    root.problem = None;
                    cx.notify();
                }))
                .child(if self.way == Way::Key {
                    t!("gate-use-account")
                } else {
                    t!("gate-use-key")
                })
                .into_any_element(),
        );
        children.push(fine(t!("gate-remembered"), &t).into_any_element());
        let border = if unreachable { t.danger } else { t.border };
        let card = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(16.0))
            .w_full()
            .max_w(px(440.0))
            .p(px(24.0))
            .bg(t.surface)
            .border_1()
            .border_color(border)
            .rounded(px(12.0))
            .shadow(t.shadow_dialog.boxes())
            .children(children)
            .into_any_element();
        self.stage(card, wide, cx)
    }
}

fn heading(text: String, cx: &Context<Root>) -> gpui::Div {
    let t = cx.theme();
    div()
        .font_family(FONT_DISPLAY)
        .font_weight(gpui::FontWeight(450.0))
        .text_size(px(size::XL))
        .line_height(relative(1.1))
        .text_color(t.fg)
        .child(text)
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        if let Phase::App(app) = &self.phase {
            return div().size_full().child(app.clone()).into_any_element();
        }
        let body = match self.phase {
            Phase::Probing => self.stage(
                div()
                    .text_color(t.muted)
                    .child(t!("gate-looking", host = label(&self.address.text(cx))))
                    .into_any_element(),
                true,
                cx,
            ),
            _ => self.form(window, cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.fg_2)
            .font_family(font_ui())
            .text_size(px(size::SM))
            .line_height(relative(1.45))
            .child(self.bar(cx))
            .child(body)
            .into_any_element()
    }
}
