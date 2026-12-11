// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The design system's components (`design/system/orf/DESIGN.md` §6).

mod badge;
mod button;
mod controls;
mod feedback;
mod icon;
pub mod input;
mod menu;
mod string;
mod table;

use std::sync::Arc;

use gpui::{FontFeatures, FontWeight, Styled};

pub use badge::{Avatar, Badge, Cover, Tone, caps, cc_label, dot, kbd};
pub use button::{Button, ButtonKind, IconButton};
pub use controls::{Check, Chip, Range, Segmented, Select, Switch, option_row};
pub use feedback::{Banner, EmptyState, Skeleton, Spinner, Toast, lyre, mark, tip};
pub use icon::{Icon, icon, icon_hover};
pub use input::{InputField, SecretField, TextField};
pub use menu::{Menu, MenuAction, MenuItem};
pub use string::{StringTone, string};
pub use table::{Column, ColumnAlign, body_row, header_row};

/// An element id derived from `id` for the `index`-th child.
pub(crate) fn sub_id(id: &gpui::ElementId, index: usize) -> gpui::ElementId {
    gpui::ElementId::from((gpui::SharedString::from(id.to_string()), index))
}

use crate::theme::{FONT_DISPLAY, font_mono, font_ui};

/// Text styles of the design system.
pub trait TextExt: Styled + Sized {
    /// Geist, regular, with tabular figures.
    fn ui(self) -> Self {
        self.font_family(font_ui()).font_features(tnum())
    }

    /// Geist, medium.
    fn medium(self) -> Self {
        self.font_weight(FontWeight::MEDIUM)
    }

    /// Geist, semibold.
    fn strong(self) -> Self {
        self.font_weight(FontWeight::SEMIBOLD)
    }

    /// Fraunces for music and page titles.
    fn serif(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .font_weight(FontWeight(450.0))
    }

    /// Geist Mono for ids and paths.
    fn mono(self) -> Self {
        self.font_family(font_mono())
            .font_weight(FontWeight::MEDIUM)
    }

    /// Tabular figures.
    fn num(self) -> Self {
        self.font_features(tnum())
    }
}

impl<T: Styled + Sized> TextExt for T {}

fn tnum() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)]))
}
