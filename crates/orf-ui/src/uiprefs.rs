// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the window remembers: the theme, the language and where the user was. Kept next to
//! `orf.toml` as `ui.json`; the engine's settings stay in `orf.toml`.

use serde::{Deserialize, Serialize};

/// The daemon the window talks to instead of an engine of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemotePrefs {
    /// Whether the desktop attaches to the daemon (the browser always does).
    pub enabled: bool,
    /// The daemon's address, like `https://nas.lan:5030`; `orf --remote` sets it.
    pub url: String,
    /// The login token the last sign-in gave, sent as `Authorization: Bearer`.
    pub token: String,
    /// An API key of the daemon, sent as `X-API-Key`; used when there is no token.
    pub api_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    /// `system` (light or dark as the desktop says), `night` or `paper`.
    pub theme: String,
    /// Whether the colours of the desktop's theme replace orf's brass. Off by default.
    pub system_colours: bool,
    /// `auto` or a code of [`crate::i18n::LANGUAGES`].
    pub language: String,
    /// The scale of the whole window in percent, or none to follow the system. A copy of
    /// `[ui] scale` of the settings, kept here so the first frame is already the right size.
    pub scale: Option<u16>,
    /// The screen last shown (`Screen::id`).
    pub screen: String,
    /// The lowest level the Log shows: `info` or `debug`.
    pub log_level: String,
    /// Searches typed lately, newest first.
    pub recent_searches: Vec<String>,
    /// The daemon to attach to.
    pub remote: RemotePrefs,
    /// Whether the desktop serves the API and the web UI from its own engine, so a browser
    /// or another program can use it too. Attaching to a daemon (`remote`) wins over it.
    pub serve: bool,
    /// Whether the desktop shows a tray icon (Linux).
    pub tray: bool,
    /// Whether closing the window hides it in the tray instead of quitting, while the tray icon
    /// shows (Linux).
    pub close_to_tray: bool,
    /// Whether the window starts hidden in the tray (Linux).
    pub start_in_tray: bool,
    /// Which events pop a desktop notification while the window is not in front (Linux).
    pub notifications: Notifications,
    /// What the `ORF_UI_*` variables replaced, so a save does not make them permanent.
    #[serde(skip)]
    run_only: RunOnly,
}

/// The events that pop a desktop notification, as Nicotine+'s Notifications page lists them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    /// The master switch: off, nothing pops up.
    pub enabled: bool,
    /// A file finished downloading.
    pub download_file: bool,
    /// Every file of a folder finished downloading.
    pub download_folder: bool,
    /// A file finished uploading.
    pub upload_file: bool,
    /// A private message arrived.
    pub private_message: bool,
    /// A room message names us.
    pub room_mention: bool,
    /// A buddy marked "notify" came online.
    pub buddy_online: bool,
    /// An automation job ended.
    pub automation: bool,
    /// The scan of the shares finished.
    pub share_scan: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            enabled: true,
            download_file: true,
            download_folder: true,
            upload_file: false,
            private_message: true,
            room_mention: true,
            buddy_online: true,
            automation: true,
            share_scan: false,
        }
    }
}

/// The saved value and the one set for this run, per overridden field.
#[derive(Clone, Debug, Default, PartialEq)]
struct RunOnly {
    screen: Option<(String, String)>,
    theme: Option<(String, String)>,
    scale: Option<(Option<u16>, Option<u16>)>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            system_colours: false,
            language: "auto".into(),
            scale: None,
            screen: "search".into(),
            log_level: "info".into(),
            recent_searches: Vec::new(),
            remote: RemotePrefs::default(),
            serve: false,
            tray: true,
            close_to_tray: false,
            start_in_tray: false,
            notifications: Notifications::default(),
            run_only: RunOnly::default(),
        }
    }
}

impl UiPrefs {
    /// Reads the saved preferences; anything unreadable gives the defaults, and is kept aside
    /// so the next save does not destroy what it held (a daemon address, a login).
    #[must_use]
    pub fn load() -> Self {
        let saved = store::read().and_then(|bytes| {
            serde_json::from_slice::<Self>(&bytes).ok().or_else(|| {
                tracing::warn!("the saved preferences are unreadable; they are kept as a backup");
                store::keep_unreadable(&bytes);
                None
            })
        });
        saved.unwrap_or_default().with_env_overrides()
    }

    /// `ORF_UI_SCREEN` (a screen id) and `ORF_UI_THEME` (`system`, `night` or `paper`) replace the saved
    /// values for this run, so a screen can be opened without input (screenshots, bug reports).
    #[cfg(not(target_arch = "wasm32"))]
    fn with_env_overrides(mut self) -> Self {
        if let Ok(screen) = std::env::var("ORF_UI_SCREEN") {
            self.run_only.screen =
                Some((screen.clone(), std::mem::replace(&mut self.screen, screen)));
        }
        if let Ok(theme) = std::env::var("ORF_UI_THEME") {
            self.run_only.theme = Some((theme.clone(), std::mem::replace(&mut self.theme, theme)));
        }
        if let Some(scale) = scale_override() {
            self.run_only.scale = Some((Some(scale), self.scale.replace(scale)));
        }
        self
    }

    #[cfg(target_arch = "wasm32")]
    fn with_env_overrides(self) -> Self {
        self
    }

    /// Writes the preferences; a failure is logged, not shown.
    pub fn save(&self) {
        let mut kept = self.clone();
        let run_only = &self.run_only;
        if let Some((set, saved)) = &run_only.screen
            && *set == self.screen
        {
            kept.screen.clone_from(saved);
        }
        if let Some((set, saved)) = &run_only.theme
            && *set == self.theme
        {
            kept.theme.clone_from(saved);
        }
        if let Some((set, saved)) = run_only.scale
            && set == self.scale
        {
            kept.scale = saved;
        }
        match serde_json::to_vec_pretty(&kept) {
            Ok(json) => {
                if let Err(error) = store::write(&json) {
                    tracing::warn!("cannot save the preferences: {error}");
                }
            }
            Err(error) => tracing::warn!("cannot save the preferences: {error}"),
        }
    }
}

/// `ORF_UI_SCALE` (a percent) fixes the scale for this run.
#[cfg(not(target_arch = "wasm32"))]
fn scale_override() -> Option<u16> {
    std::env::var("ORF_UI_SCALE").ok()?.trim().parse().ok()
}

/// Whether the scale of this run was fixed by `ORF_UI_SCALE`: the saved one does not replace it.
#[must_use]
pub fn scale_pinned() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        scale_override().is_some()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Next to `orf.toml` as `ui.json` on the desktop.
#[cfg(not(target_arch = "wasm32"))]
mod store {
    use std::path::PathBuf;

    fn path() -> Option<PathBuf> {
        let config = orf_core::Config::path()?;
        Some(config.parent()?.join("ui.json"))
    }

    pub fn read() -> Option<Vec<u8>> {
        std::fs::read(path()?).ok()
    }

    /// Sets the unreadable file aside as `ui.json.bak`.
    pub fn keep_unreadable(_bytes: &[u8]) {
        if let Some(path) = path() {
            let _ = std::fs::rename(&path, path.with_extension("json.bak"));
        }
    }

    /// The file may hold a login token: only its owner reads it. It is written beside the
    /// file and moved over it, so a crash leaves the old one whole, and the move also
    /// tightens the mode of a file an older build created readable by others.
    pub fn write(bytes: &[u8]) -> Result<(), String> {
        use std::io::Write as _;

        let path = path().ok_or("there is no configuration folder")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let temporary = path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let result = options
            .open(&temporary)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            })
            .and_then(|()| std::fs::rename(&temporary, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.map_err(|e| e.to_string())
    }
}

/// The page's `localStorage`.
#[cfg(target_arch = "wasm32")]
mod store {
    const KEY: &str = "orf.ui";

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok()?
    }

    pub fn read() -> Option<Vec<u8>> {
        storage()?.get_item(KEY).ok()??.into_bytes().into()
    }

    /// Keeps the unreadable text under another key.
    pub fn keep_unreadable(bytes: &[u8]) {
        if let (Some(storage), Ok(text)) = (storage(), std::str::from_utf8(bytes)) {
            let _ = storage.set_item("orf.ui.bak", text);
        }
    }

    pub fn write(bytes: &[u8]) -> Result<(), String> {
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        storage()
            .ok_or("the browser keeps no storage for this page")?
            .set_item(KEY, text)
            .map_err(|_| "the browser refused to store the preferences".to_owned())
    }
}
