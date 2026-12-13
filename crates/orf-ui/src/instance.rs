// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! One desktop window per session, and the `slsk://` links that reach it.
//!
//! The first desktop launch owns `io.github.m0rf30.orf` on the session bus and serves
//! `org.freedesktop.Application` at `/io/github/m0rf30/orf`. A later launch (`orf`, or
//! `orf slsk://…` as the link handler) hands its links to it with `Open`, or asks for the window
//! with `Activate`, passes the activation token it was started with so the compositor lets the
//! window come forward, and exits. Without a session bus the window runs on its own.
//!
//! zbus runs the connection on its own thread; what arrives becomes a [`Request`] for the
//! window's [`Links`].

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{Context, Window};

use crate::app::{OrfApp, Screen};
use crate::fmt;
use crate::t;
use crate::widgets::Icon;

/// What holds the name on the bus for as long as the window runs.
#[cfg(target_os = "linux")]
type Owner = zbus::Connection;
#[cfg(not(target_os = "linux"))]
type Owner = ();

/// What a launch asked of the window that is already running.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// The links to open; none for a plain `Activate`.
    pub links: Vec<String>,
    /// The activation token the launcher gave, for the compositor to allow the window forward.
    pub token: Option<String>,
}

/// The links the window has to act on: the ones the process was started with, and the requests
/// that later launches forward.
pub struct Links {
    initial: Vec<String>,
    requests: mpsc::UnboundedReceiver<Request>,
    /// Keeps the name on the bus for as long as the window runs.
    owner: Option<Owner>,
}

impl Links {
    /// Links with no bus behind them: the ones given at start only.
    #[must_use]
    pub fn new(initial: Vec<String>) -> Self {
        let (_, requests) = mpsc::unbounded();
        Self {
            initial,
            requests,
            owner: None,
        }
    }

    /// Runs `on` for the links given at start and for every request that arrives, on the
    /// window's thread, until `view` is gone.
    pub(crate) fn watch<V: 'static>(
        self,
        window: &mut Window,
        cx: &mut Context<V>,
        mut on: impl FnMut(&mut V, Request, &mut Window, &mut Context<V>) + 'static,
    ) {
        let Self {
            initial,
            mut requests,
            owner,
        } = self;
        cx.spawn_in(window, async move |this, cx| {
            let _owner = owner;
            if !initial.is_empty() {
                let first = Request {
                    links: initial,
                    token: None,
                };
                if this
                    .update_in(cx, |view, window, cx| on(view, first, window, cx))
                    .is_err()
                {
                    return;
                }
            }
            while let Some(request) = requests.next().await {
                if this
                    .update_in(cx, |view, window, cx| on(view, request, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
}

/// What [`claim`] decided.
pub enum Claim {
    /// This process is the window; act on these links.
    Owner(Links),
    /// Another window has them now; this process is done.
    Forwarded,
}

/// Becomes the one instance of the desktop, or hands `links` to the one that is running (`Open`
/// with them, `Activate` without) and says so.
///
/// Without a session bus the window runs on its own and nothing can forward to it.
///
/// # Errors
/// A readable reason when an instance owns the name but could not be reached.
#[cfg(target_os = "linux")]
pub fn claim(links: Vec<String>) -> Result<Claim, String> {
    futures::executor::block_on(async {
        let (tx, requests) = mpsc::unbounded();
        let taken = match bus::own(tx).await {
            Ok(connection) => {
                return Ok(Claim::Owner(Links {
                    initial: links,
                    requests,
                    owner: Some(connection),
                }));
            }
            Err(zbus::Error::NameTaken) => zbus::Connection::session().await,
            Err(error) => Err(error),
        };
        match taken {
            Ok(connection) => bus::forward(&connection, &links)
                .await
                .map(|()| Claim::Forwarded)
                .map_err(|error| format!("cannot reach the orf that is already running: {error}")),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "no session bus: running without single-instance activation and slsk:// links from other launches"
                );
                Ok(Claim::Owner(Links::new(links)))
            }
        }
    })
}

/// Without a session bus there is nothing to claim: the window is the instance.
///
/// # Errors
/// Never.
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unnecessary_wraps)]
pub fn claim(links: Vec<String>) -> Result<Claim, String> {
    Ok(Claim::Owner(Links::new(links)))
}

#[cfg(target_os = "linux")]
mod bus {
    use std::collections::HashMap;

    use futures::channel::mpsc;
    use zbus::connection::Builder;
    use zbus::{Connection, OwnedVariant, Variant, fdo};

    use super::Request;

    /// The well-known name of the desktop on the session bus: the app id.
    const NAME: &str = crate::APP_ID;
    /// Where `org.freedesktop.Application` is exported.
    const PATH: &str = "/io/github/m0rf30/orf";
    const INTERFACE: &str = "org.freedesktop.Application";

    /// `org.freedesktop.Application`, which turns each call into a [`Request`].
    struct Application {
        tx: mpsc::UnboundedSender<Request>,
    }

    impl Application {
        fn send(&self, links: Vec<String>, platform_data: &HashMap<String, OwnedVariant>) {
            let token = ["activation-token", "desktop-startup-id"]
                .iter()
                .find_map(|key| platform_data.get(*key)?.downcast_ref::<&str>().ok())
                .filter(|token| !token.is_empty())
                .map(str::to_owned);
            // The receiver only goes away when the window does.
            let _ = self.tx.unbounded_send(Request { links, token });
        }
    }

    #[zbus::interface(name = "org.freedesktop.Application")]
    impl Application {
        fn activate(&self, platform_data: HashMap<String, OwnedVariant>) {
            self.send(Vec::new(), &platform_data);
        }

        fn open(&self, uris: Vec<String>, platform_data: HashMap<String, OwnedVariant>) {
            self.send(uris, &platform_data);
        }

        /// The window has no actions.
        fn activate_action(
            &self,
            action_name: String,
            _parameter: Vec<OwnedVariant>,
            _platform_data: HashMap<String, OwnedVariant>,
        ) -> fdo::Result<()> {
            Err(fdo::Error::InvalidArgs(format!("no action {action_name}")))
        }
    }

    /// Connects to the session bus and tries to own [`NAME`], serving the object first so no
    /// call can arrive at a name without it.
    pub(super) async fn own(tx: mpsc::UnboundedSender<Request>) -> zbus::Result<Connection> {
        Builder::session()
            .serve_at(PATH, Application { tx })
            .name(NAME)
            // zbus asks to replace the owner by default; a second launch must not.
            .allow_name_replacements(false)
            .replace_existing_names(false)
            .build()
            .await
    }

    /// `Open` with `links` on the instance that owns the name, or `Activate` when there are none.
    pub(super) async fn forward(connection: &Connection, links: &[String]) -> zbus::Result<()> {
        let mut data: HashMap<&str, Variant<'_>> = HashMap::new();
        let token = |name: &str| std::env::var(name).ok().filter(|token| !token.is_empty());
        // The launcher's token lets the compositor bring the window forward for this launch.
        if let Some(token) = token("XDG_ACTIVATION_TOKEN") {
            data.insert("activation-token", Variant::from(token));
        } else if let Some(id) = token("DESKTOP_STARTUP_ID") {
            data.insert("activation-token", Variant::from(id.clone()));
            data.insert("desktop-startup-id", Variant::from(id));
        }
        if links.is_empty() {
            connection
                .call_method(Some(NAME), PATH, Some(INTERFACE), "Activate", &(data,))
                .await?;
        } else {
            connection
                .call_method(Some(NAME), PATH, Some(INTERFACE), "Open", &(links, data))
                .await?;
        }
        Ok(())
    }
}

/// Brings the window forward: with the launcher's token when it gave one and the platform takes
/// it, else by asking.
pub(crate) fn raise(window: &Window, token: Option<&str>) {
    if !token.is_some_and(|token| window.activate_with_token(token)) {
        window.activate();
    }
}

impl OrfApp {
    /// A launch asked for the window: bring it forward and open its links.
    pub(crate) fn on_request(
        &mut self,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        self.show_window(request.token.as_deref(), window, cx);
        #[cfg(not(target_os = "linux"))]
        raise(window, request.token.as_deref());
        self.open_links(request.links, cx);
    }

    /// Opens the `slsk://` links as Browse Shares tabs, each on the folder or file it names. A
    /// link that is not one is said so; browsing needs the session, so the rest wait for it.
    pub(crate) fn open_links(&mut self, links: Vec<String>, cx: &mut Context<Self>) {
        let mut valid = false;
        for link in links {
            if let Some(parsed) = fmt::parse_slsk_link(&link) {
                self.waiting_links.push(parsed);
                valid = true;
            } else {
                tracing::warn!(link, "not a slsk:// link");
                self.toast(Icon::Alert, t!("toast-link-invalid", link = link), cx);
            }
        }
        if valid && !self.conn.is_online() {
            self.toast(Icon::Info, t!("toast-link-waiting"), cx);
        }
        self.open_waiting_links(cx);
    }

    /// Acts on the links that waited for the connection, if it is there.
    pub(crate) fn open_waiting_links(&mut self, cx: &mut Context<Self>) {
        if !self.conn.is_online() || self.waiting_links.is_empty() {
            return;
        }
        for link in std::mem::take(&mut self.waiting_links) {
            if self.browse.open_link(&link, &self.backend, cx) {
                self.toast(Icon::Info, t!("toast-link-missing", user = link.user), cx);
            }
        }
        self.go(Screen::Browse, cx);
    }
}
