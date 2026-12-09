// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Table columns: one description drives the header and every row, like the mockups' `--cols`.

use crate::theme::px;
use gpui::{Div, IntoElement, ParentElement, SharedString, Styled, div};

use super::{Icon, TextExt, icon};
use crate::theme::{Theme, size};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColumnAlign {
    Left,
    Right,
}

/// A column: a fixed width, or a share of the room left.
#[derive(Clone, Debug)]
pub struct Column {
    pub label: SharedString,
    /// Pixels; `None` for a column that takes the room left.
    pub width: Option<f32>,
    /// The grow factor of a filling column.
    pub grow: f32,
    pub min: f32,
    pub align: ColumnAlign,
    pub sorted: bool,
}

impl Column {
    pub fn fixed(label: impl Into<SharedString>, width: f32) -> Self {
        Self {
            label: label.into(),
            width: Some(width),
            grow: 0.0,
            min: 0.0,
            align: ColumnAlign::Left,
            sorted: false,
        }
    }

    pub fn fill(label: impl Into<SharedString>, grow: f32) -> Self {
        Self {
            label: label.into(),
            width: None,
            grow,
            min: 0.0,
            align: ColumnAlign::Left,
            sorted: false,
        }
    }

    pub fn right(mut self) -> Self {
        self.align = ColumnAlign::Right;
        self
    }

    pub fn min(mut self, min: f32) -> Self {
        self.min = min;
        self
    }

    pub fn sorted(mut self) -> Self {
        self.sorted = true;
        self
    }

    /// A cell of this column holding `child`.
    pub fn cell(&self, child: impl IntoElement) -> Div {
        let mut cell = div()
            .flex()
            .items_center()
            .min_w(px(self.min))
            .overflow_hidden();
        match self.width {
            Some(width) => cell = cell.w(px(width)).flex_none(),
            None => {
                cell = cell
                    .flex_shrink(1.0)
                    .flex_basis(px(0.0))
                    .min_w(px(self.min));
                cell.style().flex_grow = Some(self.grow);
            }
        }
        if self.align == ColumnAlign::Right {
            cell = cell.justify_end().text_right();
        }
        cell.child(child)
    }
}

/// The 28 px header row: micro caps labels on the surface colour.
pub fn header_row(columns: &[Column], t: &Theme) -> Div {
    let mut row = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.0))
        .h(px(28.0))
        .px(px(12.0))
        .bg(t.surface)
        .border_b_1()
        .border_color(t.border);
    for column in columns {
        let color = if column.sorted { t.fg } else { t.muted };
        let mut label = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(px(size::MICRO))
            .medium()
            .text_color(color)
            .whitespace_nowrap()
            .child(column.label.to_uppercase());
        if column.sorted {
            label = label.child(icon(Icon::ChevDown, 12.0, color));
        }
        row = row.child(column.cell(label));
    }
    row
}

/// A body row: 28 px, soft bottom border, columns laid out like the header.
pub fn body_row(columns: &[Column], cells: Vec<gpui::AnyElement>, t: &Theme) -> Div {
    let mut row = div()
        .relative()
        .flex()
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(10.0))
        .h(px(28.0))
        .px(px(12.0))
        .text_size(px(size::SM))
        .text_color(t.fg_2)
        .border_b_1()
        .border_color(t.border_soft);
    for (column, cell) in columns.iter().zip(cells) {
        row = row.child(column.cell(cell));
    }
    row
}
