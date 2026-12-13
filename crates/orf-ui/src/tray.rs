// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon (Linux): a StatusNotifierItem served over D-Bus by `ksni` (KDE Plasma, GNOME with
//! the AppIndicator extension, waybar, …). Its menu and clicks come back to the window as
//! [`Event`]s; the window owns everything the tray acts on.

use futures::channel::mpsc;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Icon, MenuItem, OfflineReason, Status, ToolTip, Tray, TrayMethods};

/// What the user asked of the app through the tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Shows the window, or hides it when it is in front (left click, the first entry).
    Toggle,
    /// Connects, or disconnects when the session is up.
    Connection,
    /// Holds the upload queue, or releases it.
    PauseUploads,
    Downloads,
    Private,
    Preferences,
    Quit,
}

/// Something the tray reports to the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Command {
        command: Command,
        /// The activation token of the click, for the compositor to allow the window forward.
        token: Option<String>,
    },
    /// The desktop's tray host went away: the icon is not visible any more, so the window must
    /// not stay hidden.
    Offline,
    /// The host is back.
    Online,
}

/// The words of the menu, in the language of the window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels {
    pub show: String,
    pub hide: String,
    pub connect: String,
    pub disconnect: String,
    pub hold_uploads: String,
    pub downloads: String,
    pub private: String,
    pub preferences: String,
    pub quit: String,
}

/// What the tray shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The window is shown (not hidden in the tray): picks Show or Hide.
    pub window_visible: bool,
    /// The session is up or being brought up: picks Connect or Disconnect.
    pub connected: bool,
    /// The upload queue is held: the checkmark.
    pub uploads_held: bool,
    /// There are private messages not read: the item asks for attention.
    pub attention: bool,
    /// The tooltip's text: the connection and the transfers, as markup-escaped lines.
    pub tooltip: String,
    pub labels: Labels,
}

struct OrfTray {
    tx: mpsc::UnboundedSender<Event>,
    view: View,
    icon: Vec<Icon>,
}

impl OrfTray {
    fn send(&self, command: Command) {
        // The receiver only goes away with the window.
        let _ = self.tx.unbounded_send(Event::Command {
            command,
            token: ksni::current_xdg_activation_token(),
        });
    }

    fn item(&self, label: &str, icon: &str, command: Command) -> MenuItem<Self> {
        StandardItem {
            label: label.to_owned(),
            icon_name: icon.to_owned(),
            activate: Box::new(move |tray: &mut Self| tray.send(command)),
            ..Default::default()
        }
        .into()
    }
}

impl Tray for OrfTray {
    fn id(&self) -> String {
        crate::APP_ID.into()
    }

    fn title(&self) -> String {
        "orf".into()
    }

    fn status(&self) -> Status {
        if self.view.attention {
            Status::NeedsAttention
        } else {
            Status::Active
        }
    }

    fn icon_name(&self) -> String {
        crate::APP_ID.into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icon.clone()
    }

    fn attention_icon_name(&self) -> String {
        crate::APP_ID.into()
    }

    fn attention_icon_pixmap(&self) -> Vec<Icon> {
        self.icon.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: crate::APP_ID.into(),
            icon_pixmap: self.icon.clone(),
            title: "orf".into(),
            description: self.view.tooltip.clone(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Command::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let labels = &self.view.labels;
        let (toggle, toggle_icon) = if self.view.window_visible {
            (&labels.hide, "window-minimize")
        } else {
            (&labels.show, "view-restore")
        };
        let (connection, connection_icon) = if self.view.connected {
            (&labels.disconnect, "network-disconnect")
        } else {
            (&labels.connect, "network-connect")
        };
        vec![
            self.item(toggle, toggle_icon, Command::Toggle),
            MenuItem::Separator,
            self.item(connection, connection_icon, Command::Connection),
            CheckmarkItem {
                label: labels.hold_uploads.clone(),
                checked: self.view.uploads_held,
                activate: Box::new(|tray: &mut Self| tray.send(Command::PauseUploads)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            self.item(&labels.downloads, "folder-download", Command::Downloads),
            self.item(&labels.private, "mail-message-new", Command::Private),
            self.item(
                &labels.preferences,
                "preferences-system",
                Command::Preferences,
            ),
            MenuItem::Separator,
            self.item(&labels.quit, "application-exit", Command::Quit),
        ]
    }

    fn watcher_offline(&self, _reason: OfflineReason) -> bool {
        let _ = self.tx.unbounded_send(Event::Offline);
        // Keep the service: shells restart, and the watcher comes back.
        true
    }

    fn watcher_online(&self) {
        let _ = self.tx.unbounded_send(Event::Online);
    }
}

/// The app icon as an ARGB32 (network byte order) pixmap, so the icon shows without being
/// installed in a theme.
fn icon_pixmap() -> Vec<Icon> {
    let Some(bytes) = crate::assets::bytes("icon-256.png") else {
        return Vec::new();
    };
    let Ok(icon) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) else {
        return Vec::new();
    };
    let icon = icon.into_rgba8();
    let (width, height) = icon.dimensions();
    let mut data = icon.into_raw();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1); // RGBA -> ARGB
    }
    vec![Icon {
        width: i32::try_from(width).unwrap_or(0),
        height: i32::try_from(height).unwrap_or(0),
        data,
    }]
}

/// A running tray icon. Dropping it removes the icon.
pub struct TrayIcon(ksni::Handle<OrfTray>);

impl TrayIcon {
    /// Registers the icon with the desktop's tray host.
    ///
    /// # Errors
    /// A readable reason when there is no session bus or no tray host.
    pub async fn start(tx: mpsc::UnboundedSender<Event>, view: View) -> Result<Self, String> {
        let tray = OrfTray {
            tx,
            view,
            icon: icon_pixmap(),
        };
        // Inside a Flatpak the well-known bus name cannot be owned.
        let sandboxed = std::path::Path::new("/.flatpak-info").exists();
        tray.disable_dbus_name(sandboxed)
            .spawn()
            .await
            .map(Self)
            .map_err(|error| error.to_string())
    }

    /// Something that can show a new view from another task.
    #[must_use]
    pub fn updater(&self) -> Updater {
        Updater(self.0.clone())
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // The request is queued when it is made; there is nothing to wait for.
        drop(self.0.shutdown());
    }
}

/// Shows a new [`View`] on a tray icon, from any task.
pub struct Updater(ksni::Handle<OrfTray>);

impl Updater {
    /// Shows `view` from now on.
    pub async fn show(self, view: View) {
        self.0.update(move |tray| tray.view = view).await;
    }
}
