// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Menus: a popover list of actions, placed by the caller (see `app` for the overlay).

use std::rc::Rc;

use crate::theme::px;
use gpui::{
    App, ElementId, InteractiveElement, IntoElement, ParentElement, RenderOnce, SharedString,
    StatefulInteractiveElement, Styled, Window, div,
};

use super::{Icon, TextExt, icon, kbd};
use crate::theme::{ThemeExt, metric, size};

pub type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// One row of a menu.
pub struct MenuItem {
    pub icon: Option<Icon>,
    pub label: SharedString,
    pub kbd: Option<SharedString>,
    pub on_select: Option<MenuAction>,
    pub separator: bool,
    pub highlighted: bool,
    pub danger: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            icon: None,
            label: label.into(),
            kbd: None,
            on_select: None,
            separator: false,
            highlighted: false,
            danger: false,
        }
    }

    pub fn separator() -> Self {
        Self {
            separator: true,
            ..Self::new("")
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn kbd(mut self, kbd: impl Into<SharedString>) -> Self {
        self.kbd = Some(kbd.into());
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn on_select(mut self, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(action));
        self
    }
}

/// A list of [`MenuItem`]s on a raised surface.
#[derive(IntoElement)]
pub struct Menu {
    id: ElementId,
    items: Vec<MenuItem>,
    min_width: f32,
}

impl Menu {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            items: Vec::new(),
            min_width: 220.0,
        }
    }

    pub fn item(mut self, item: MenuItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }
}

impl RenderOnce for Menu {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme();
        let (hover, fg) = (t.surface_3, t.fg);
        let mut root = div()
            .id(self.id.clone())
            .occlude()
            .flex()
            .flex_col()
            .min_w(px(self.min_width))
            .p(px(4.0))
            .rounded(px(metric::RADIUS_MD))
            .bg(t.surface_2)
            .shadow(t.shadow_pop.boxes())
            .ui()
            .text_size(px(size::SM));
        for (index, item) in self.items.into_iter().enumerate() {
            if item.separator {
                root = root.child(div().h(px(1.0)).my(px(4.0)).bg(t.border));
                continue;
            }
            let color = if item.danger { t.danger } else { t.fg_2 };
            let mut row = div()
                .id(super::sub_id(&self.id, index))
                .flex()
                .items_center()
                .gap(px(10.0))
                .h(px(28.0))
                .px(px(10.0))
                .rounded(px(4.0))
                .text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(fg));
            if item.highlighted {
                row = row.bg(t.surface_3).text_color(t.fg);
            }
            if let Some(glyph) = item.icon {
                row = row.child(icon(glyph, 14.0, color));
            }
            row = row.child(div().flex_1().min_w_0().truncate().child(item.label));
            if let Some(hint) = item.kbd {
                row = row.child(kbd(hint, t));
            }
            if let Some(action) = item.on_select {
                row = row.on_click(move |_, window, cx| action(window, cx));
            }
            root = root.child(row);
        }
        root
    }
}
