// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The string: a thin brass line that fills with progress and ends in a bead.

use crate::theme::px;
use gpui::{Div, ParentElement, Styled, div, relative};

use crate::theme::{Theme, metric};

/// What colour the string's fill has.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StringTone {
    /// Brass, with a bead: in motion.
    #[default]
    Active,
    /// Green, no bead.
    Done,
    /// Grey, no bead: paused or waiting.
    Idle,
    Err,
    /// Blue: waiting on the other side.
    Remote,
}

/// A progress string; `fraction` is clamped to 0..=1. `large` is the 4 px stream/buffer string.
pub fn string(fraction: f32, tone: StringTone, large: bool, t: &Theme) -> Div {
    let fraction = fraction.clamp(0.0, 1.0);
    let height = if large {
        metric::STRING_LG
    } else {
        metric::STRING
    };
    let color = match tone {
        StringTone::Active => t.accent,
        StringTone::Done => t.success,
        StringTone::Idle => t.meta,
        StringTone::Err => t.danger,
        StringTone::Remote => t.remote,
    };
    let bead = if large { 12.0 } else { metric::BEAD - 2.0 };
    let mut fill = div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(relative(fraction))
        .rounded(px(height / 2.0))
        .bg(color);
    if tone == StringTone::Active && fraction > 0.0 {
        fill = fill.child(
            div()
                .absolute()
                .right(px(-bead / 2.0 + 1.0))
                .top(px((height - bead) / 2.0))
                .size(px(bead))
                .rounded_full()
                .bg(color),
        );
    }
    div()
        .relative()
        .flex_none()
        .w_full()
        .min_w(px(40.0))
        .h(px(height))
        .rounded(px(height / 2.0))
        .bg(t.string_track)
        .child(fill)
}
