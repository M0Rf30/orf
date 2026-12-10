// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Log: what the engine says, newest at the bottom.

use crate::theme::px;
use gpui::{
    AnyElement, Context, FollowMode, IntoElement, ListAlignment, ListState, ParentElement, Styled,
    Window, div, list,
};

use super::common::toolbar;
use crate::app::OrfApp;
use crate::fmt;
use crate::model::{Level, LogLine};
use crate::t;
use crate::theme::{ThemeExt as _, size};
use crate::widgets::{Segmented, TextExt};

const KEEP: usize = 5000;

pub struct LogScreen {
    lines: Vec<LogLine>,
    shown: Vec<LogLine>,
    min: Level,
    list: ListState,
}

impl Default for LogScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl LogScreen {
    pub fn new() -> Self {
        // From the top, so a few lines start at the top of the page, and following the tail,
        // so the newest line stays in view until the reader scrolls up.
        let list = ListState::new(0, ListAlignment::Top, px(400.0));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            lines: Vec::new(),
            shown: Vec::new(),
            min: Level::Info,
            list,
        }
    }

    /// Measures the lines again, after the scale changed.
    pub fn remeasure(&mut self) {
        super::common::reset_keep(&self.list, self.shown.len());
    }

    pub fn set_debug(&mut self, debug: bool) {
        self.set_min(if debug { Level::Debug } else { Level::Info });
    }

    fn set_min(&mut self, min: Level) {
        self.min = min;
        self.shown = self
            .lines
            .iter()
            .filter(|l| l.level >= min)
            .cloned()
            .collect();
        self.list.reset(self.shown.len());
    }

    pub fn push(&mut self, line: LogLine) {
        if self.lines.len() == KEEP {
            let evicted = self.lines.remove(0);
            // `shown` is an ordered subset of `lines`: the evicted line leads it.
            if evicted.level >= self.min {
                self.shown.remove(0);
                self.list.splice(0..1, 0);
            }
        }
        self.lines.push(line.clone());
        if line.level >= self.min {
            self.shown.push(line);
            let n = self.shown.len();
            self.list.splice(n - 1..n - 1, 1);
        }
    }
}

impl OrfApp {
    pub(crate) fn render_log(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let selected = match self.log_view.min {
            Level::Debug => 0,
            Level::Info => 1,
            Level::Warn => 2,
            Level::Error => 3,
        };
        let seg = Segmented::new("log-level", selected)
            .item(t!("log-debug"), None)
            .item(t!("log-info"), None)
            .item(t!("log-warn"), None)
            .item(t!("log-error"), None)
            .on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
                app.log_view
                    .set_min([Level::Debug, Level::Info, Level::Warn, Level::Error][i.min(3)]);
                cx.notify();
            }));
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(t!("nav-log")),
            )
            .child(
                div()
                    .num()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(t!("log-count", n = self.log_view.shown.len() as i64)),
            )
            .child(div().flex_1())
            .child(seg);
        let body = if self.log_view.shown.is_empty() {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(t.muted)
                .child(t!("log-empty"))
                .into_any_element()
        } else {
            list(
                self.log_view.list.clone(),
                cx.processor(|app, ix: usize, _window, cx| {
                    let t = cx.theme().clone();
                    let Some(line) = app.log_view.shown.get(ix) else {
                        return div().into_any_element();
                    };
                    let color = match line.level {
                        Level::Debug => t.meta,
                        Level::Info => t.fg_2,
                        Level::Warn => t.warn,
                        Level::Error => t.danger,
                    };
                    div()
                        .flex()
                        .w_full()
                        .gap(px(10.0))
                        .px(px(16.0))
                        .py(px(2.0))
                        .mono()
                        .text_size(px(size::XS))
                        .text_color(color)
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.meta)
                                .child(fmt::clock(line.at)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(180.0))
                                .truncate()
                                .text_color(t.muted)
                                .child(line.target.clone()),
                        )
                        .child(div().flex_1().min_w_0().child(line.message.clone()))
                        .into_any_element()
                }),
            )
            .flex_1()
            .into_any_element()
        };
        super::super::app::screen_root()
            .child(bar)
            .child(body)
            .into_any_element()
    }
}
