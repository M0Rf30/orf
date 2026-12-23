// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The orf UI on gpui-ce: the desktop window over an engine of its own or an `orfd`, and the
//! browser page over an `orfd`.

pub mod app;
pub mod assets;
pub mod backend;
pub mod desktop;
pub mod fmt;
#[cfg(target_os = "linux")]
pub mod host;
pub mod i18n;
#[cfg(not(target_arch = "wasm32"))]
pub mod instance;
#[cfg(not(target_arch = "wasm32"))]
pub mod local;
pub mod log;
pub mod model;
#[cfg(target_os = "linux")]
pub mod notify;
pub mod remote;
pub mod screens;
mod seed;
pub mod session;
pub mod system_look;
pub mod theme;
#[cfg(target_os = "linux")]
pub mod tray;
pub mod uiprefs;
pub mod widgets;

use gpui::{App, Window};

pub use crate::session::Boot;
use crate::uiprefs::UiPrefs;

/// The id of the app on the desktop.
pub const APP_ID: &str = "io.github.m0rf30.orf";

/// What every window needs before it opens: the fonts, the theme and the keys.
fn setup(cx: &mut App, prefs: &UiPrefs) {
    assets::install_fonts(cx);
    system_look::install(cx, prefs);
    app::bind_keys(cx);
}

/// Opens the one window on `root` and brings it forward.
fn open_window<V: gpui::Render>(
    cx: &mut App,
    options: gpui::WindowOptions,
    root: impl FnOnce(&mut Window, &mut App) -> gpui::Entity<V> + 'static,
) {
    if let Err(error) = cx.open_window(options, root) {
        tracing::error!(%error, "could not open the window");
        cx.quit();
        return;
    }
    cx.activate(true);
}

#[cfg(not(target_arch = "wasm32"))]
mod desktop_run {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gpui::AppContext as _;
    use gpui::{Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
    use orf_core::Config;
    use tokio::runtime::Handle;

    use super::{APP_ID, open_window, setup};
    use crate::app::OrfApp;
    use crate::backend::Backend;
    use crate::instance::Links;
    use crate::local::LocalBackend;
    use crate::log::LogHub;
    use crate::remote::Rt;
    use crate::session::{Boot, Root};
    use crate::uiprefs::UiPrefs;
    use crate::{assets, i18n};

    fn options(cx: &gpui::App) -> WindowOptions {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1440.0), px(900.0)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("orf".into()),
                ..Default::default()
            }),
            app_id: Some(APP_ID.to_owned()),
            window_min_size: Some(size(px(360.0), px(600.0))),
            ..Default::default()
        }
    }

    fn run_app<V: gpui::Render>(
        prefs: UiPrefs,
        root: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> gpui::Entity<V> + 'static,
    ) {
        gpui_platform::application()
            .with_assets(assets::Assets)
            .run(move |cx| {
                setup(cx, &prefs);
                cx.on_window_closed(|cx, _| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                let options = options(cx);
                open_window(cx, options, root);
            });
    }

    /// Opens the window over an in-process engine and runs until it closes.
    ///
    /// `handle` belongs to the runtime the engine runs on; the call blocks the calling thread,
    /// which must be the main thread. `serve_error` is why the desktop did not serve the API and
    /// the web UI though the preferences ask for it: the window says so.
    pub fn run(
        config: Config,
        config_path: Option<PathBuf>,
        log: LogHub,
        handle: Handle,
        links: Links,
        serve_error: Option<String>,
    ) {
        let prefs = UiPrefs::load();
        i18n::set_language(&prefs.language);
        let backend: Arc<dyn Backend> =
            Arc::new(LocalBackend::start(config, config_path, log, handle));
        let shown = prefs.clone();
        run_app(prefs, move |window, cx| {
            cx.new(|cx| {
                let mut app = OrfApp::new(backend, shown, window, cx);
                links.watch(window, cx, OrfApp::on_request);
                app.say_serve_failed(serve_error, cx);
                app
            })
        });
    }

    /// Opens the window over an `orfd` somewhere else (`orf --remote`) and runs until it closes.
    /// What `boot` leaves out comes from the saved preferences; the form asks for the rest. With
    /// `boot.served` the daemon is this desktop's own server and the window attaches at once.
    pub fn run_remote(boot: Boot, log: LogHub, handle: Handle, links: Links) {
        let prefs = UiPrefs::load();
        i18n::set_language(&prefs.language);
        let shown = prefs.clone();
        run_app(prefs, move |window, cx| {
            cx.new(|cx| {
                let root = Root::new(shown, boot, Rt::new(handle), log, window, cx);
                links.watch(window, cx, Root::on_request);
                root
            })
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use desktop_run::{run, run_remote};
#[cfg(not(target_arch = "wasm32"))]
pub use instance::Links;

/// The browser entry: logs to the console, then opens the one window on the page's canvas.
/// gpui-ce appends its own `<canvas>` to the body and drives it from the browser's event loop,
/// so this returns while the app runs.
///
/// The page's loading text is replaced by the reason when the browser has neither WebGPU nor
/// WebGL2 (gpui-ce would draw its own message under it and never start the app).
#[cfg(target_arch = "wasm32")]
pub fn run_web() {
    web::run();
}

#[cfg(target_arch = "wasm32")]
mod web {
    use gpui::AppContext as _;
    use gpui::WindowOptions;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use wasm_bindgen::JsCast;

    use super::{open_window, setup};
    use crate::log::LogHub;
    use crate::remote::Rt;
    use crate::session::{Boot, Root};
    use crate::uiprefs::UiPrefs;
    use crate::{assets, i18n};

    /// Whether the browser can draw at all: WebGPU, or a WebGL2 context on a scratch canvas.
    fn has_graphics() -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let webgpu = js_sys::Reflect::get(&window.navigator(), &"gpu".into())
            .is_ok_and(|gpu| !gpu.is_undefined() && !gpu.is_null());
        webgpu
            || window
                .document()
                .and_then(|document| document.create_element("canvas").ok())
                .and_then(|canvas| canvas.dyn_into::<web_sys::HtmlCanvasElement>().ok())
                .and_then(|canvas| canvas.get_context("webgl2").ok().flatten())
                .is_some()
    }

    /// Waits until the page lets the app start: its sign-in form comes first (`orfReady` in
    /// `crates/orf-web/index.html`).
    async fn page_ready() {
        let ready = web_sys::window()
            .and_then(|window| js_sys::Reflect::get(&window, &"orfReady".into()).ok())
            .and_then(|ready| ready.dyn_into::<js_sys::Promise>().ok());
        if let Some(ready) = ready {
            let _ = wasm_bindgen_futures::JsFuture::from(ready).await;
        }
    }

    /// The address of the directory the page was served from, `https://host:port/base`.
    fn page_base() -> Option<String> {
        let location = web_sys::window()?.location();
        let origin = location.origin().ok()?;
        let path = location.pathname().ok()?;
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        Some(format!("{origin}{dir}"))
    }

    pub(super) fn run() {
        let log = LogHub::new();
        // `try_init`: the subscriber also takes over `log` records (gpui's), and gpui's own
        // console logger then simply does not get installed.
        let _ = tracing_subscriber::registry()
            .with(tracing_subscriber::filter::LevelFilter::INFO)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .without_time()
                    .with_writer(tracing_web::MakeWebConsoleWriter::new()),
            )
            .with(log.layer())
            .try_init();
        gpui_platform::web_init();

        wasm_bindgen_futures::spawn_local(async move {
            page_ready().await;
            let loading = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.get_element_by_id("loading"));
            let prefs = UiPrefs::load();
            i18n::set_language(&prefs.language);
            if !has_graphics() {
                tracing::error!("orf failed to start: no WebGPU and no WebGL2");
                if let Some(loading) = loading {
                    loading.set_inner_html(&crate::t!("web-start-failed"));
                }
                return;
            }
            let boot = Boot {
                origin: page_base(),
                ..Boot::default()
            };
            gpui_platform::application()
                .with_assets(assets::Assets)
                .run(move |cx| {
                    setup(cx, &prefs);
                    open_window(cx, WindowOptions::default(), move |window, cx| {
                        cx.new(|cx| Root::new(prefs.clone(), boot, Rt::new(), log, window, cx))
                    });
                    if let Some(loading) = loading {
                        loading.remove();
                    }
                });
        });
    }
}
