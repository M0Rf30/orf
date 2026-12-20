// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Icons: a vendored subset of Phosphor (MIT), drawn as masks in the colour of the text.

use crate::theme::px;
use gpui::{InteractiveElement as _, Rgba, Styled, Svg, svg};

macro_rules! icons {
    ($($name:ident => $file:literal,)*) => {
        /// An icon of the vendored set; the names follow the mockups' icon table.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($name,)* }

        impl Icon {
            /// The asset path of the icon's SVG.
            #[must_use]
            pub const fn path(self) -> &'static str {
                match self { $(Self::$name => concat!("icons/", $file, ".svg"),)* }
            }
        }
    };
}

icons! {
    Search => "magnifying-glass",
    Download => "download-simple",
    Upload => "upload-simple",
    Stream => "waveform",
    Auto => "flow-arrow",
    Browse => "folder-simple",
    FolderOpen => "folder-open",
    FolderLock => "folder-simple-lock",
    FolderPlus => "folder-plus",
    User => "user",
    UserPlus => "user-plus",
    UserCircle => "user-circle",
    Users => "users",
    Hash => "hash",
    Chat => "chat-text",
    Heart => "heart",
    Star => "star",
    StarFill => "star-fill",
    Gear => "gear-six",
    Log => "terminal-window",
    Stats => "chart-bar",
    Lock => "lock-simple",
    Unlock => "lock-simple-open",
    Check => "check",
    CheckCircle => "check-circle",
    X => "x",
    XCircle => "x-circle",
    Alert => "warning",
    Clock => "clock",
    Hourglass => "hourglass",
    Play => "play",
    Pause => "pause",
    Stop => "stop",
    Plus => "plus",
    Minus => "minus",
    Refresh => "arrows-clockwise",
    Undo => "arrow-counter-clockwise",
    Filter => "funnel-simple",
    ChevDown => "caret-down",
    ChevRight => "caret-right",
    ChevUp => "caret-up",
    Sun => "sun",
    Moon => "moon",
    Cloud => "cloud",
    CloudOff => "cloud-slash",
    SignOut => "sign-out",
    WifiOff => "wifi-slash",
    Plug => "plugs",
    Key => "key",
    Trash => "trash",
    Copy => "copy",
    Music => "music-notes",
    MusicNote => "music-note",
    File => "file",
    FileAudio => "file-audio",
    FileText => "file-text",
    Image => "image",
    Dots => "dots-three",
    Sort => "sort-ascending",
    Swap => "arrows-down-up",
    Ban => "prohibit",
    Bell => "bell",
    BellOff => "bell-slash",
    Shield => "shield-check",
    Globe => "globe",
    Link => "link",
    Tag => "tag",
    Books => "books",
    Pin => "push-pin",
    Mic => "microphone",
    Cpu => "cpu",
    Menu => "list",
    External => "arrow-square-out",
    ArrowLeft => "arrow-left",
    ArrowDown => "arrow-down",
    ArrowUp => "arrow-up",
    Info => "info",
    Eye => "eye",
    EyeOff => "eye-slash",
    Sliders => "sliders-horizontal",
    Send => "paper-plane-tilt",
    Spinner => "circle-notch",
    Queue => "queue",
    Drive => "hard-drives",
    Pencil => "pencil-simple",
    Save => "floppy-disk",
    Bolt => "lightning",
    Broadcast => "broadcast",
    Database => "database",
    At => "at",
    MarkBody => "mark-body",
    MarkString => "mark-string",
    LyreBody => "lyre-body",
    LyreString => "lyre-string",
}

/// An icon of `size` pixels in `color`.
pub fn icon(icon: Icon, size: f32, color: Rgba) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// An icon that changes colour while the group `group` is hovered.
pub fn icon_hover(
    icon: Icon,
    size: f32,
    color: Rgba,
    group: impl Into<gpui::SharedString>,
    hover: Rgba,
) -> Svg {
    self::icon(icon, size, color).group_hover(group, move |s| s.text_color(hover))
}
