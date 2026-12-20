// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Text input (one line, or several with [`TextField::lines`]) over `gpui_ce_elements`' editable text element, which brings selection,
//! clipboard, IME, undo and a blinking caret. Ported from aulos' `widgets::input`.
//!
//! * [`InputField`] is the state handle a screen keeps: read, set, focus, and subscribe to
//!   `TextChanged` through [`InputField::state`].
//! * [`TextField`] is the element drawn from a handle, with `on_submit` (Enter) and `on_cancel`
//!   (Esc) callbacks.
//! * [`SecretField`] is a handle whose text is masked.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::theme::px;
use gpui::{
    App, AppContext as _, ElementId, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, RenderOnce, SharedString, StatefulInteractiveElement, Styled,
    Window, actions, div,
};
use gpui_ce_elements::editable_text::{
    EditableTextState, StringStorage, UnicodeTextStorage,
    actions::{DEFAULT_INPUT_CONTEXT, Enter, default_bindings},
    text_area, text_input,
};

use super::icon::{Icon, icon};
use crate::theme::{ThemeExt, fade, font_mono, font_ui, metric, size};

actions!(
    orf_input,
    [
        /// Escape inside a text field: the owner decides (clear, close, cancel).
        InputCancel
    ]
);

type Callback = Box<dyn Fn(&mut Window, &mut App) + 'static>;

/// Registers the editing key bindings of every text field. Escape is rebound to
/// [`InputCancel`] so the field's owner decides what it means.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(default_bindings().as_keybindings(Some(DEFAULT_INPUT_CONTEXT)));
    cx.bind_keys([gpui::KeyBinding::new(
        "escape",
        InputCancel,
        Some(DEFAULT_INPUT_CONTEXT),
    )]);
    // The browser has no synchronous clipboard read: the Paste action finds nothing, and its
    // handled key press would also swallow the browser's own `paste` event, the one that carries
    // the text. Without the binding the key falls through and gpui-ce inserts the event's text.
    #[cfg(target_arch = "wasm32")]
    cx.bind_keys([gpui::KeyBinding::new(
        "secondary-v",
        gpui::NoAction,
        Some(DEFAULT_INPUT_CONTEXT),
    )]);
}

/// The state behind one text field. Cheap to clone; all clones are the same field.
#[derive(Clone)]
pub struct InputField {
    id: ElementId,
    state: Entity<EditableTextState>,
}

impl InputField {
    pub fn new(cx: &mut App) -> Self {
        Self::from_state(cx.new(|cx| EditableTextState::new(StringStorage::default(), cx)))
    }

    /// A field with `text` in it.
    pub fn with_text(text: &str, cx: &mut App) -> Self {
        let field = Self::new(cx);
        field.set_text(text, cx);
        field
    }

    fn from_state(state: Entity<EditableTextState>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self {
            id: ElementId::from(("orf-input", n)),
            state,
        }
    }

    /// The editable-text entity; subscribe to its `TextChanged` event to follow typing.
    pub fn state(&self) -> Entity<EditableTextState> {
        self.state.clone()
    }

    pub fn text(&self, cx: &App) -> String {
        self.state.read(cx).as_str().to_owned()
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.state.read(cx).as_str().is_empty()
    }

    /// Replaces the content (the caret goes to the end); emits `TextChanged`.
    pub fn set_text(&self, text: &str, cx: &mut App) {
        self.state.update(cx, |state, cx| state.emplace(text, cx));
    }

    pub fn clear(&self, cx: &mut App) {
        if !self.is_empty(cx) {
            self.set_text("", cx);
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.focus_handle(cx)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle(cx), cx);
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle(cx).is_focused(window)
    }
}

/// The mark that stands for a character. In the browser, the text input's composition ranges
/// are measured in the characters typed, not in the mask, so the mask has to be one byte per
/// character or gpui-ce slices the mask in the middle of a bullet.
#[cfg(not(target_arch = "wasm32"))]
const BULLET: char = '\u{2022}';
#[cfg(target_arch = "wasm32")]
const BULLET: char = '*';
const BULLET_LEN: usize = BULLET.len_utf8();

struct MaskedStorage {
    real: Rc<RefCell<String>>,
    masked: String,
    version: u16,
}

impl UnicodeTextStorage for MaskedStorage {
    fn version(&self) -> u16 {
        self.version
    }

    fn content_utf8(&self) -> &str {
        &self.masked
    }

    fn len_utf16(&self) -> usize {
        self.masked.len() / BULLET_LEN
    }

    fn replace_range(&mut self, range: Range<usize>, text: &str) {
        let mut real = self.real.borrow_mut();
        let byte_of = |chars: usize| {
            real.char_indices()
                .nth(chars)
                .map_or(real.len(), |(at, _)| at)
        };
        let (start, end) = (
            byte_of(range.start / BULLET_LEN),
            byte_of(range.end / BULLET_LEN),
        );
        real.replace_range(start..end, text);
        self.masked = BULLET.to_string().repeat(real.chars().count());
        self.version = self.version.wrapping_add(1);
    }
}

/// A field whose content is masked: the element shows one bullet per character and only
/// [`SecretField::text`] returns the real text.
#[derive(Clone)]
pub struct SecretField {
    input: InputField,
    real: Rc<RefCell<String>>,
}

impl SecretField {
    pub fn new(cx: &mut App) -> Self {
        let real = Rc::new(RefCell::new(String::new()));
        let storage = MaskedStorage {
            real: real.clone(),
            masked: String::new(),
            version: 0,
        };
        let state = cx.new(|cx| EditableTextState::new(storage, cx));
        Self {
            input: InputField::from_state(state),
            real,
        }
    }

    /// The field to draw (`TextField::new`), to focus and to subscribe to.
    pub fn input(&self) -> &InputField {
        &self.input
    }

    pub fn text(&self) -> String {
        self.real.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.real.borrow().is_empty()
    }

    pub fn set_text(&self, text: &str, cx: &mut App) {
        self.input.set_text(text, cx);
    }
}

/// A bordered single-line field: 28 px high (`--h-control`), 5 px corners.
#[derive(IntoElement)]
pub struct TextField {
    field: InputField,
    placeholder: SharedString,
    leading: Option<Icon>,
    key_hint: Option<SharedString>,
    large: bool,
    error: bool,
    mono: bool,
    lines: u32,
    on_submit: Option<Callback>,
    on_cancel: Option<Callback>,
    width: Option<f32>,
}

impl TextField {
    pub fn new(field: &InputField) -> Self {
        Self {
            field: field.clone(),
            placeholder: SharedString::default(),
            leading: None,
            key_hint: None,
            large: false,
            error: false,
            mono: false,
            lines: 1,
            on_submit: None,
            on_cancel: None,
            width: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn leading(mut self, icon: Icon) -> Self {
        self.leading = Some(icon);
        self
    }

    /// A keycap on the right: the hint when idle.
    pub fn key_hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.key_hint = Some(hint.into());
        self
    }

    /// The 36 px "lg" variant with 14 px text.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// A text area `lines` lines high: Enter starts a new line, text wraps and scrolls.
    pub fn lines(mut self, lines: u32) -> Self {
        self.lines = lines.max(1);
        self
    }

    /// A fixed width; the field fills its parent otherwise.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Enter pressed in the field.
    pub fn on_submit(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_submit = Some(Box::new(handler));
        self
    }

    /// Escape pressed in the field. Without a handler Escape blurs the field.
    pub fn on_cancel(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for TextField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.theme().clone();
        let focused = self.field.is_focused(window, cx);
        let empty = self.field.is_empty(cx);
        let state = self.field.state();
        let field = self.field.clone();
        let on_cancel = self.on_cancel;
        let on_submit = self.on_submit;
        let text_size = if self.large { size::BASE } else { size::SM };
        let font = if self.mono { font_mono() } else { font_ui() };

        let area = self.lines > 1;
        let input = if area {
            text_area(self.field.id.clone())
                .whitespace_normal()
                .overflow_y_scroll()
                .h_full()
        } else {
            text_input(self.field.id.clone())
                .whitespace_nowrap()
                .overflow_x_scroll()
                .min_h_auto()
                .max_h_auto()
        }
        .state(state.downgrade())
        .placeholder(self.placeholder)
        .placeholder_color(gpui::rgb_to_hsla(t.meta))
        .caret_color(gpui::rgb_to_hsla(t.fg))
        .selection_color(gpui::rgb_to_hsla(fade(t.accent, 0.35)))
        .caret_blink_interval_500ms()
        .flex_1()
        .min_w_0();

        let border = if self.error {
            t.danger
        } else if focused {
            t.accent_fg
        } else {
            t.border
        };
        let mut root = div()
            .id(super::sub_id(&self.field.id, 0))
            .flex()
            .flex_row()
            .gap(px(8.0))
            .px(px(10.0))
            .rounded(px(metric::RADIUS_SM))
            .bg(t.surface)
            .border_1()
            .border_color(border)
            .font_family(font)
            .text_size(px(text_size))
            .text_color(t.fg)
            // A field inside centred text (an empty state's action) would otherwise centre its
            // text too, and every keystroke would move what was typed before.
            .text_left()
            .cursor_text()
            .relative()
            .on_action(move |_: &InputCancel, window, cx| match &on_cancel {
                Some(handler) => handler(window, cx),
                None => window.blur(cx),
            })
            .on_action(move |_: &Enter, window, cx| {
                if let Some(handler) = &on_submit {
                    handler(window, cx);
                }
            })
            .on_click(move |_, window, cx| field.focus(window, cx));
        root = if area {
            // A line of text is 20 px high at this size.
            root.items_start()
                .h(px(self.lines as f32 * 20.0 + 14.0))
                .py(px(6.0))
        } else {
            root.items_center()
                .h(px(if self.large { 36.0 } else { metric::CONTROL }))
        };
        root = match self.width {
            Some(width) => root.w(px(width)).flex_none(),
            None => root.w_full(),
        };
        if focused {
            root = root.shadow(vec![gpui::BoxShadow {
                color: fade(t.accent, 0.13).into(),
                offset: gpui::point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(3.0),
                inset: false,
            }]);
        }
        if let Some(leading) = self.leading {
            root = root.child(icon(leading, if self.large { 16.0 } else { 14.0 }, t.meta));
        }
        root = root.child(input);
        if let Some(hint) = self.key_hint
            && empty
            && !focused
        {
            root = root.child(super::badge::kbd(hint, &t));
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_edits_map_bullet_offsets_to_real_characters() {
        let mut s = MaskedStorage {
            real: Rc::default(),
            masked: String::new(),
            version: 0,
        };
        s.replace_range(0..0, "añb");
        assert_eq!(s.content_utf8(), BULLET.to_string().repeat(3));
        assert_eq!(s.len_utf16(), 3);
        s.replace_range(BULLET_LEN..2 * BULLET_LEN, "");
        assert_eq!(*s.real.borrow(), "ab");
        let end = s.masked.len();
        s.replace_range(end..end, "z!");
        assert_eq!(*s.real.borrow(), "abz!");
    }
}
