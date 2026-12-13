// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads and uploads: groups of transfers with a string for each.

use std::collections::HashSet;

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClickEvent, Context, InteractiveElement, IntoElement, KeyDownEvent, ListAlignment,
    ListState, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, list,
};

use super::common::{reset_keep, toolbar};
use super::search::describe_folder;
use super::selection::{Mark, RowId, SelRow, Selection};
use crate::app::{Act, MenuEntry, OrfApp, Overlay, Screen};
use crate::fmt;
use crate::model::{Clear, Command, Dir, Transfer, XferFilter, XferState};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, metric, size};
use crate::widgets::{
    Banner, Button, Check, Chip, Column, Cover, EmptyState, Icon, IconButton, InputField,
    Segmented, StringTone, TextExt, TextField, Tone, body_row, header_row, icon, kbd, string,
};

const PREVIEW: usize = 5;

/// What can be done to transfers, a few at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxOp {
    /// Stop downloads and keep what arrived.
    Pause,
    /// Continue paused downloads.
    Resume,
    /// Start failed downloads again.
    Retry,
    /// Stop what is not over.
    Cancel,
    /// Take what is over off the list.
    Remove,
    /// The Delete key: cancel what is not over, remove what is.
    Delete,
}

impl TxOp {
    /// Whether the op does anything to `x`.
    #[must_use]
    pub fn applies(self, x: &Transfer) -> bool {
        match self {
            Self::Pause => x.dir == Dir::Down && x.state.is_active(),
            Self::Resume => x.state.is_paused(),
            Self::Retry => x.dir == Dir::Down && x.state.is_retryable(),
            Self::Cancel => !x.state.is_over(),
            Self::Remove => x.state.is_over(),
            Self::Delete => true,
        }
    }

    /// Whether the op can lose what arrived of a transfer that is not over.
    #[must_use]
    fn destructive(self) -> bool {
        matches!(self, Self::Cancel | Self::Delete)
    }
}

/// The question before transfers are stopped.
pub struct Confirm {
    pub op: TxOp,
    pub keys: Vec<String>,
    /// How many of them are not over.
    pub live: usize,
}

#[derive(Clone, Copy)]
enum TRow {
    /// A folder: its group and its row in the selection.
    Header(usize, usize),
    /// A file: its group, its place in the group and its row in the selection.
    Item(usize, usize, usize),
    More(usize),
}

struct TGroup {
    key: String,
    user: String,
    title: String,
    sub: String,
    /// Indices into `OrfApp::transfers`.
    items: Vec<usize>,
    done: u64,
    total: u64,
}

pub struct TransfersScreen {
    pub dirty: bool,
    pub filter: InputField,
    expanded: HashSet<String>,
    groups: Vec<TGroup>,
    rows: Vec<TRow>,
    /// The rows the selection moves over, in order.
    nav: Vec<SelRow>,
    pub sel: Selection,
    /// Which transfers the chips let through.
    chip: XferFilter,
    seen_chip: XferFilter,
    list: ListState,
    dir: Option<Dir>,
    seen_filter: String,
}

impl TransfersScreen {
    /// Measures the rows again, after the scale changed.
    pub fn remeasure(&mut self) {
        reset_keep(&self.list, self.rows.len());
    }

    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            dirty: true,
            filter: InputField::new(cx),
            expanded: HashSet::new(),
            groups: Vec::new(),
            rows: Vec::new(),
            nav: Vec::new(),
            sel: Selection::default(),
            chip: XferFilter::All,
            seen_chip: XferFilter::All,
            list: ListState::new(0, ListAlignment::Top, px(600.0)),
            dir: None,
            seen_filter: String::new(),
        }
    }
}

/// How a transfer reads: icon, words, colour, and what to put in the last numeric column.
struct Look {
    icon: Icon,
    text: String,
    tone: Tone,
    string: StringTone,
    /// Shown instead of a percentage when the transfer has not started.
    waiting: bool,
    place: Option<String>,
}

fn look(x: &Transfer) -> Look {
    let up = x.dir == Dir::Up;
    match &x.state {
        XferState::Running => Look {
            icon: Icon::Download,
            text: if up {
                t!("xfer-uploading")
            } else {
                t!("xfer-transferring")
            },
            tone: Tone::Plain,
            string: StringTone::Active,
            waiting: false,
            place: None,
        },
        XferState::Done => Look {
            icon: Icon::Check,
            text: t!("xfer-finished"),
            tone: Tone::Ok,
            string: StringTone::Done,
            waiting: false,
            place: None,
        },
        XferState::Queued { place } => Look {
            icon: Icon::Hourglass,
            text: if up {
                t!("xfer-queued-them")
            } else {
                t!("xfer-queued-remote")
            },
            tone: Tone::Remote,
            string: StringTone::Idle,
            waiting: true,
            place: place.map(|p| format!("#{p}")),
        },
        XferState::Requested => Look {
            icon: Icon::Clock,
            text: t!("xfer-waiting"),
            tone: Tone::Plain,
            string: StringTone::Idle,
            waiting: true,
            place: None,
        },
        XferState::Failed { reason } => Look {
            icon: if up { Icon::Ban } else { Icon::Alert },
            text: reason.clone(),
            tone: Tone::Bad,
            string: StringTone::Err,
            waiting: false,
            place: None,
        },
        XferState::TimedOut => Look {
            icon: Icon::Refresh,
            text: t!("xfer-timed-out"),
            tone: Tone::Warn,
            string: StringTone::Idle,
            waiting: false,
            place: None,
        },
        XferState::Paused => Look {
            icon: Icon::Pause,
            text: t!("xfer-paused"),
            tone: Tone::Plain,
            string: StringTone::Idle,
            waiting: false,
            place: None,
        },
        XferState::Cancelled => Look {
            icon: Icon::XCircle,
            text: t!("xfer-cancelled"),
            tone: Tone::Plain,
            string: StringTone::Idle,
            waiting: false,
            place: None,
        },
    }
}

fn tone_color(tone: Tone, t: &Theme) -> gpui::Rgba {
    match tone {
        Tone::Ok => t.success,
        Tone::Warn => t.warn,
        Tone::Bad => t.danger,
        Tone::Remote => t.remote,
        Tone::Plain => t.muted,
        _ => t.accent_fg,
    }
}

impl OrfApp {
    /// Groups the transfers of `dir` that match the filter, and lays out the rows.
    fn build_transfers(&mut self, dir: Dir, cx: &gpui::App) {
        let filter = self.transfers_view.filter.text(cx).to_lowercase();
        let v = &mut self.transfers_view;
        if !v.dirty && v.dir == Some(dir) && v.seen_filter == filter && v.seen_chip == v.chip {
            return;
        }
        v.dirty = false;
        v.dir = Some(dir);
        v.seen_filter = filter.clone();
        v.seen_chip = v.chip;
        let chip = v.chip;
        let mut groups: Vec<TGroup> = Vec::new();
        for (ix, x) in self
            .transfers
            .iter()
            .enumerate()
            .filter(|(_, x)| x.dir == dir && chip.admits(&x.state))
        {
            if !filter.is_empty()
                && !format!("{} {}", x.user, x.path)
                    .to_lowercase()
                    .contains(&filter)
            {
                continue;
            }
            let folder = fmt::folder(&x.path);
            // Downloads group by folder, uploads by the user they go to.
            let key = match dir {
                Dir::Down => format!("{}\u{1}{folder}", x.user),
                Dir::Up => x.user.clone(),
            };
            let at = match groups.iter().position(|g| g.key == key) {
                Some(at) => at,
                None => {
                    let (title, sub) = match dir {
                        Dir::Down => describe_folder(folder),
                        Dir::Up => (t!("xfer-to", user = x.user.clone()), String::new()),
                    };
                    groups.push(TGroup {
                        key,
                        user: x.user.clone(),
                        title,
                        sub,
                        items: Vec::new(),
                        done: 0,
                        total: 0,
                    });
                    groups.len() - 1
                }
            };
            let g = &mut groups[at];
            g.items.push(ix);
            g.total += x.size;
            g.done += if x.state == XferState::Done {
                x.size
            } else {
                x.bytes
            };
        }
        let mut rows = Vec::new();
        let mut nav: Vec<SelRow> = Vec::new();
        for (gi, g) in groups.iter().enumerate() {
            rows.push(TRow::Header(gi, nav.len()));
            nav.push(SelRow {
                id: RowId::Group(g.key.clone()),
                keys: g
                    .items
                    .iter()
                    .map(|&i| self.transfers[i].key.clone())
                    .collect(),
            });
            let open = v.expanded.contains(&g.key);
            let shown = if open {
                g.items.len()
            } else {
                PREVIEW.min(g.items.len())
            };
            for ii in 0..shown {
                let key = self.transfers[g.items[ii]].key.clone();
                rows.push(TRow::Item(gi, ii, nav.len()));
                nav.push(SelRow {
                    id: RowId::Item(key.clone()),
                    keys: vec![key],
                });
            }
            if g.items.len() > PREVIEW {
                rows.push(TRow::More(gi));
            }
        }
        reset_keep(&v.list, rows.len());
        // What a filter hides cannot be acted on by accident.
        v.sel.retain_in(&nav);
        v.groups = groups;
        v.rows = rows;
        v.nav = nav;
    }

    pub(crate) fn render_transfers(
        &mut self,
        dir: Dir,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        self.build_transfers(dir, cx);
        let settled = self.transfers.iter().all(|x| x.state.is_over());
        if dir == Dir::Down
            && settled
            && let Some(pose) = self.seed.take_pose(self.transfers_view.nav.len())
        {
            let v = &mut self.transfers_view;
            v.sel.click(&v.nav, 1);
            v.sel.extend(&v.nav, 4);
            match pose.as_str() {
                "menu" => {
                    self.transfers_context(2, gpui::point(gpui::px(420.0), gpui::px(300.0)), cx);
                }
                "shortcuts" => self.overlay = crate::app::Overlay::Shortcuts,
                _ => {}
            }
        }
        let count = |d: Dir| self.transfers.iter().filter(|x| x.dir == d).count();
        let n = |pred: &dyn Fn(&Transfer) -> bool| {
            self.transfers
                .iter()
                .filter(|x| x.dir == dir && pred(x))
                .count()
        };
        let running = n(&|x| x.state == XferState::Running);
        let queued = n(&|x| matches!(x.state, XferState::Queued { .. }));
        let waiting = n(&|x| x.state == XferState::Requested);
        let paused = n(&|x| x.state.is_paused());
        let failed = n(&|x| x.state.is_failed());
        let finished = n(&|x| x.state.is_finished());
        let over_failed = n(&|x| x.state.is_retryable());
        let total = n(&|_| true);
        let session: u64 = self
            .transfers
            .iter()
            .filter(|x| x.dir == dir)
            .map(|x| x.bytes)
            .sum();

        let toolbar = toolbar(&t)
            .child(
                Segmented::new("xfer-dir", usize::from(dir == Dir::Up))
                    .item(
                        t!("xfer-downloads-n", n = count(Dir::Down) as i64),
                        Some(Icon::Download),
                    )
                    .item(
                        t!("xfer-uploads-n", n = count(Dir::Up) as i64),
                        Some(Icon::Upload),
                    )
                    .on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
                        app.go(
                            if i == 0 {
                                Screen::Downloads
                            } else {
                                Screen::Uploads
                            },
                            cx,
                        );
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .when(!phone, |el| el.max_w(px(280.0)))
                    .min_w(px(200.0))
                    .child(
                        TextField::new(&self.transfers_view.filter)
                            .leading(Icon::Search)
                            .placeholder(t!("xfer-filter")),
                    ),
            )
            .child(div().flex_1())
            .when(dir == Dir::Down, |el| {
                let keys: Vec<String> = self
                    .transfers
                    .iter()
                    .filter(|x| x.dir == Dir::Down && x.state.is_failed())
                    .map(|x| x.key.clone())
                    .collect();
                el.child(
                    Button::new("retry-failed", t!("xfer-retry-failed", n = failed as i64))
                        .icon(Icon::Refresh)
                        .disabled(failed == 0)
                        .on_click(act_click(cx, Act::Transfers(TxOp::Retry, keys))),
                )
            })
            .when(dir == Dir::Up, |el| {
                let held = self.uploads_paused;
                el.child(
                    Button::new(
                        "hold-uploads",
                        if held {
                            t!("xfer-release-uploads")
                        } else {
                            t!("xfer-hold-uploads")
                        },
                    )
                    .icon(if held { Icon::Play } else { Icon::Pause })
                    .on_click(act_click(cx, Act::PauseUploads(!held))),
                )
            });

        let chips = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(t.border)
            .children(XferFilter::ALL.into_iter().enumerate().map(|(i, f)| {
                let count = n(&|x| f.admits(&x.state)) as i64;
                let label = match f {
                    XferFilter::All => t!("xfer-chip-all", n = count),
                    XferFilter::Active => t!("xfer-chip-active", n = count),
                    XferFilter::Queued => t!("xfer-chip-queued", n = count),
                    XferFilter::Finished => t!("xfer-chip-finished", n = count),
                    XferFilter::Failed => t!("xfer-chip-failed", n = count),
                };
                Chip::new(("xchip", i), label)
                    .on(self.transfers_view.chip == f)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.transfers_view.chip = f;
                        app.transfers_view.dirty = true;
                        cx.notify();
                    }))
            }))
            .child(div().flex_1())
            .child(
                Button::new("clear-finished", t!("xfer-clear-finished"))
                    .ghost()
                    .small()
                    .icon(Icon::Trash)
                    .disabled(finished == 0)
                    .on_click(act_click(cx, Act::ClearList(dir, Clear::Finished))),
            )
            .child(
                Button::new("clear-failed", t!("xfer-clear-failed"))
                    .ghost()
                    .small()
                    .icon(Icon::Trash)
                    .disabled(over_failed == 0)
                    .on_click(act_click(cx, Act::ClearList(dir, Clear::Failed))),
            );

        let stat = |value: String, label: String, color: gpui::Rgba| {
            div()
                .flex()
                .gap(px(4.0))
                .child(div().medium().num().text_color(color).child(value))
                .child(div().child(label))
        };
        let mut summary = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.0))
            .when(!phone, |el| el.h(px(32.0)))
            .when(phone, |el| el.flex_wrap().gap_y(px(2.0)).py(px(6.0)))
            .px(px(12.0))
            .border_b_1()
            .border_color(t.border)
            .text_size(px(size::SM))
            .text_color(t.muted);
        summary = match dir {
            Dir::Down => summary
                .child(stat(running.to_string(), t!("xfer-sum-transferring"), t.fg))
                .child(stat(queued.to_string(), t!("xfer-sum-queued-remote"), t.fg))
                .child(stat(waiting.to_string(), t!("xfer-sum-waiting"), t.fg))
                .when(paused > 0, |el| {
                    el.child(stat(paused.to_string(), t!("xfer-sum-paused"), t.fg))
                })
                .child(div().text_color(t.warn).child(stat(
                    failed.to_string(),
                    t!("xfer-sum-failed"),
                    t.warn,
                ))),
            Dir::Up => summary
                .child(stat(running.to_string(), t!("xfer-sum-uploading"), t.fg))
                .child(stat(queued.to_string(), t!("xfer-sum-queued-them"), t.fg))
                .child(stat(
                    format!("{running} / {}", self.settings.upload_slots),
                    t!("xfer-sum-slots"),
                    t.fg,
                )),
        };
        summary = summary.child(div().flex_1()).child(stat(
            fmt::bytes(session),
            t!("xfer-sum-session"),
            t.fg,
        ));

        let mut root = super::super::app::screen_root().child(toolbar);
        if total == 0 && self.transfers_view.seen_filter.is_empty() {
            return root.child(self.transfers_empty(dir, cx)).into_any_element();
        }
        root = root.child(chips);
        if !self.transfers_view.sel.is_empty() {
            root = root.child(self.selection_bar(cx));
        }
        root = root.child(summary);
        if dir == Dir::Up && self.uploads_paused {
            root = root.child(
                Banner::new(Tone::Warn, Icon::Pause)
                    .child(
                        div()
                            .child(
                                div()
                                    .strong()
                                    .text_color(t.fg)
                                    .child(t!("xfer-held"))
                                    .into_any_element(),
                            )
                            .child(format!(" {}", t!("xfer-held-body"))),
                    )
                    .action(div().flex_1())
                    .action(
                        Button::new("release-uploads", t!("xfer-release-uploads"))
                            .small()
                            .icon(Icon::Play)
                            .on_click(act_click(cx, Act::PauseUploads(false))),
                    ),
            );
        }
        if !self.conn.is_online() {
            root = root.child(
                Banner::new(Tone::Bad, Icon::WifiOff)
                    .child(
                        div()
                            .child(
                                div()
                                    .strong()
                                    .text_color(t.fg)
                                    .child(t!("xfer-offline"))
                                    .into_any_element(),
                            )
                            .child(format!(" {}", t!("xfer-offline-body"))),
                    )
                    .action(div().flex_1())
                    .action(
                        Button::new("xfer-reconnect", t!("search-reconnect"))
                            .small()
                            .on_click(cx.listener(|app, _, _, _| app.send(Command::Connect))),
                    ),
            );
        } else if dir == Dir::Down && failed >= 3 && self.port.as_ref().is_some_and(|p| !p.ok) {
            root = root.child(
                Banner::new(Tone::Plain, Icon::Refresh)
                    .child(
                        div()
                            .child(
                                div()
                                    .strong()
                                    .text_color(t.fg)
                                    .child(t!("xfer-failing", n = failed as i64))
                                    .into_any_element(),
                            )
                            .child(format!(
                                " {}",
                                t!(
                                    "xfer-failing-body",
                                    port = i64::from(self.settings.listen_port)
                                )
                            )),
                    )
                    .action(div().flex_1())
                    .action(
                        Button::new("check-port", t!("xfer-check-port"))
                            .small()
                            .on_click(cx.listener(|app, _, _, _| app.send(Command::CheckPort))),
                    ),
            );
        }
        if self.transfers_view.rows.is_empty() {
            return root
                .child(
                    div().flex().flex_1().items_center().justify_center().child(
                        EmptyState::new(t!("xfer-no-match"))
                            .body(t!("xfer-no-match-body"))
                            .action(Button::new("xfer-show-all", t!("xfer-show-all")).on_click(
                                cx.listener(|app, _, _, cx| {
                                    app.transfers_view.filter.clear(cx);
                                    app.transfers_view.chip = XferFilter::All;
                                    app.transfers_view.dirty = true;
                                    cx.notify();
                                }),
                            )),
                    ),
                )
                .into_any_element();
        }
        let cols = Self::xfer_columns(dir);
        let state = self.transfers_view.list.clone();
        root.when(!phone, |el| el.child(header_row(&cols, &t)))
            .child(
                list(
                    state,
                    cx.processor(move |app, ix, window, cx| {
                        div()
                            .w_full()
                            .child(app.transfer_row(dir, ix, window, cx))
                            .into_any_element()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn xfer_columns(dir: Dir) -> Vec<Column> {
        vec![
            Column::fixed("", 24.0),
            Column::fill(t!("col-file"), 1.5).sorted().min(120.0),
            Column::fixed(t!("col-status"), 170.0),
            Column::fill(t!("col-progress"), 1.0).min(110.0),
            Column::fixed(t!("col-size"), 62.0).right(),
            Column::fixed(t!("col-speed"), 76.0).right(),
            Column::fixed(
                if dir == Dir::Up {
                    t!("col-slot")
                } else {
                    t!("col-eta-place")
                },
                82.0,
            )
            .right(),
            Column::fixed("", 84.0),
        ]
    }

    fn transfers_empty(&self, dir: Dir, cx: &mut Context<Self>) -> AnyElement {
        let up = dir == Dir::Up;
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(if up {
                    t!("xfer-empty-up")
                } else {
                    t!("xfer-empty-down")
                })
                .lyre()
                .body(if up {
                    t!("xfer-empty-up-body")
                } else {
                    t!("xfer-empty-down-body")
                })
                .action(
                    Button::new(
                        "empty-action",
                        if up {
                            t!("xfer-choose-shares")
                        } else {
                            t!("xfer-start-search")
                        },
                    )
                    .primary()
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.go(if up { Screen::Prefs } else { Screen::Search }, cx);
                    })),
                ),
            )
            .into_any_element()
    }

    fn transfer_row(
        &mut self,
        dir: Dir,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        let Some(row) = self.transfers_view.rows.get(ix).copied() else {
            return div().into_any_element();
        };
        match row {
            TRow::Header(gi, nav) => self.transfer_group(dir, gi, ix, nav, phone, &t, cx),
            TRow::Item(gi, ii, nav) => {
                let Some(x) = self
                    .transfers_view
                    .groups
                    .get(gi)
                    .and_then(|g| g.items.get(ii))
                    .and_then(|&i| self.transfers.get(i))
                    .cloned()
                else {
                    return div().into_any_element();
                };
                self.transfer_item(dir, &x, ix, nav, phone, &t, cx)
            }
            TRow::More(gi) => {
                let Some(g) = self.transfers_view.groups.get(gi) else {
                    return div().into_any_element();
                };
                let key = g.key.clone();
                let open = self.transfers_view.expanded.contains(&key);
                let rest = g.items.len().saturating_sub(PREVIEW);
                div()
                    .id(("xmore", ix))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .pl(px(if phone { 12.0 } else { 48.0 }))
                    .cursor_pointer()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .hover(|s| s.text_color(t.fg))
                    .child(icon(
                        if open { Icon::ChevUp } else { Icon::ChevDown },
                        14.0,
                        t.muted,
                    ))
                    .child(if open {
                        t!("search-fewer")
                    } else {
                        t!("xfer-more-files", n = rest as i64)
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let v = &mut app.transfers_view;
                        if !v.expanded.remove(&key) {
                            v.expanded.insert(key.clone());
                        }
                        v.dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn transfer_group(
        &mut self,
        dir: Dir,
        gi: usize,
        ix: usize,
        nav: usize,
        phone: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(g) = self.transfers_view.groups.get(gi) else {
            return div().into_any_element();
        };
        let fraction = if g.total == 0 {
            0.0
        } else {
            (g.done as f64 / g.total as f64) as f32
        };
        let items: Vec<&Transfer> = g
            .items
            .iter()
            .filter_map(|&i| self.transfers.get(i))
            .collect();
        let tone = if items.iter().all(|x| x.state == XferState::Done) {
            StringTone::Done
        } else if items.iter().any(|x| x.state == XferState::Running) {
            StringTone::Active
        } else if items.iter().any(|x| x.state.is_failed()) {
            StringTone::Err
        } else {
            StringTone::Idle
        };
        let user = g.user.clone();
        let keys_for = |op: TxOp| -> Vec<String> {
            items
                .iter()
                .filter(|x| op.applies(x))
                .map(|x| x.key.clone())
                .collect()
        };
        let active = keys_for(TxOp::Cancel);
        let pausable = keys_for(TxOp::Pause);
        let resumable = keys_for(TxOp::Resume);
        let total_text = if g.total == 0 {
            "—".to_owned()
        } else {
            fmt::bytes(g.total)
        };
        let progress = t!(
            "xfer-done-of",
            done = fmt::bytes(g.done),
            total = total_text
        );
        let mark = self
            .transfers_view
            .nav
            .get(nav)
            .map_or(Mark::None, |row| self.transfers_view.sel.mark(row));
        let cursor = self.transfers_cursor(nav);
        let row = div()
            .id(("xgrp", ix))
            .relative()
            .flex()
            .items_center()
            .gap(px(12.0))
            .h(px(54.0))
            .px(px(12.0))
            .bg(t.surface)
            .border_t_1()
            .border_b_1()
            .border_color(t.border)
            .child(
                Check::new(("xgrp-check", ix), mark == Mark::All)
                    .partial(mark == Mark::Partial)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        cx.stop_propagation();
                        app.transfers_pick(nav, true, false);
                        cx.notify();
                    })),
            )
            .child(Cover::new(36.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id(("xgrp-title", ix))
                                    .serif()
                                    .text_size(px(size::MD))
                                    .text_color(t.fg)
                                    .truncate()
                                    .tooltip(crate::widgets::tip(g.title.clone()))
                                    .child(g.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(size::XS))
                                    .text_color(t.muted)
                                    .child(g.sub.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(div().text_color(t.fg).child(user.clone()))
                            .child(div().num().child(progress))
                            .child(
                                div()
                                    .when(!phone, |el| el.w(px(160.0)))
                                    .when(phone, |el| el.flex_1().min_w(px(40.0)))
                                    .child(string(fraction, tone, false, t)),
                            )
                            .child(div().num().child(format!("{:.0}%", fraction * 100.0))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.0))
                    .when(!phone, |el| {
                        el.when(!pausable.is_empty(), |el| {
                            el.child(
                                IconButton::new(("pause-folder", ix), Icon::Pause)
                                    .tooltip(t!("xfer-pause-folder"))
                                    .on_click(act_click(cx, Act::Transfers(TxOp::Pause, pausable))),
                            )
                        })
                        .when(!resumable.is_empty(), |el| {
                            el.child(
                                IconButton::new(("resume-folder", ix), Icon::Play)
                                    .tooltip(t!("xfer-resume-folder"))
                                    .on_click(act_click(
                                        cx,
                                        Act::Transfers(TxOp::Resume, resumable),
                                    )),
                            )
                        })
                        // A folder with nothing left to stop has no Cancel.
                        .when(
                            dir == Dir::Up || !active.is_empty(),
                            |el| {
                                el.child(match dir {
                                    Dir::Down => {
                                        Button::new(("cancel-folder", ix), t!("xfer-cancel-folder"))
                                            .small()
                                            .ghost()
                                            .icon(Icon::X)
                                            .on_click(act_click(
                                                cx,
                                                Act::AskTransfers(TxOp::Cancel, active),
                                            ))
                                    }
                                    Dir::Up => Button::new(("ban-user", ix), t!("xfer-ban"))
                                        .small()
                                        .ghost()
                                        .icon(Icon::Ban)
                                        .on_click(act_click(cx, Act::Ban(user.clone()))),
                                })
                            },
                        )
                    })
                    .child(
                        IconButton::new(("xgrp-menu", ix), Icon::Dots)
                            .tooltip(t!("tip-more"))
                            .on_click(cx.listener(move |app, ev: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                app.transfers_context(nav, ev.position(), cx);
                            })),
                    ),
            )
            .on_click(cx.listener(move |app, ev: &ClickEvent, window, cx| {
                window.focus(&app.focus, cx);
                let m = ev.modifiers();
                app.transfers_pick(nav, m.control || m.platform, m.shift);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    app.transfers_context(nav, ev.position, cx);
                }),
            );
        decorate(row, mark, cursor, t).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn transfer_item(
        &mut self,
        dir: Dir,
        x: &Transfer,
        ix: usize,
        nav: usize,
        phone: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cols = Self::xfer_columns(dir);
        let look = look(x);
        let selected = self.transfers_view.sel.contains(&x.key);
        let cursor = self.transfers_cursor(nav);
        let can_open = self.can_open_files();
        let check =
            Check::new(("xcheck", ix), selected).on_click(cx.listener(move |app, _, _, cx| {
                cx.stop_propagation();
                app.transfers_pick(nav, true, false);
                cx.notify();
            }));
        let key = x.key.clone();
        let name = if dir == Dir::Up {
            x.path.replace('\\', "/")
        } else {
            fmt::file_name(&x.path).to_owned()
        };
        let full_name = format!("{}\n{}", x.path.replace('\\', "/"), x.user);
        let pct = if look.waiting {
            "—".to_owned()
        } else {
            format!("{:.0}%", x.fraction() * 100.0)
        };
        let fraction = if look.waiting { 0.0 } else { x.fraction() };
        let eta = if x.state == XferState::Running && x.speed > 0 && x.size > x.bytes {
            Some(fmt::eta((x.size - x.bytes) / x.speed))
        } else {
            None
        };
        let color = tone_color(look.tone, t);
        let status = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .w_full()
            .text_size(px(size::SM))
            .text_color(
                if look.tone == Tone::Plain && x.state == XferState::Running {
                    t.accent_fg
                } else {
                    color
                },
            )
            .child(icon(
                look.icon,
                14.0,
                if look.tone == Tone::Plain && x.state == XferState::Running {
                    t.accent_fg
                } else {
                    color
                },
            ))
            .child(
                div()
                    .id(("xstatus", ix))
                    .min_w_0()
                    .truncate()
                    .child(look.text.clone())
                    .tooltip(crate::widgets::tip(look.text.clone())),
            );
        let acts = {
            let mut row = div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(2.0))
                .when(!phone, |el| el.w_full());
            let one = vec![key.clone()];
            match &x.state {
                s if s.is_retryable() && dir == Dir::Down => {
                    row = row.child(
                        Button::new(("retry", ix), t!("xfer-retry"))
                            .small()
                            .icon(Icon::Refresh)
                            .on_click(act_click(cx, Act::Transfers(TxOp::Retry, one))),
                    );
                }
                XferState::Done => {
                    if let Some(file) = x.file.clone().filter(|_| can_open) {
                        row = row.child(
                            IconButton::new(("open", ix), Icon::FolderOpen)
                                .tooltip(t!("xfer-open-folder"))
                                .on_click(act_click(cx, Act::OpenFolder(file))),
                        );
                    }
                }
                s if s.is_over() => {}
                state => {
                    if dir == Dir::Down && state.is_paused() {
                        row = row.child(
                            IconButton::new(("resume", ix), Icon::Play)
                                .tooltip(t!("xfer-resume"))
                                .on_click(act_click(cx, Act::Transfers(TxOp::Resume, one.clone()))),
                        );
                    } else if dir == Dir::Down {
                        row = row.child(
                            IconButton::new(("pause", ix), Icon::Pause)
                                .tooltip(t!("xfer-pause"))
                                .on_click(act_click(cx, Act::Transfers(TxOp::Pause, one.clone()))),
                        );
                    }
                    row = row.child(
                        IconButton::new(("cancel", ix), Icon::X)
                            .tooltip(t!("xfer-cancel"))
                            .on_click(act_click(cx, Act::Transfers(TxOp::Cancel, one))),
                    );
                }
            }
            row
        };
        let base = if phone {
            // A card: the name and its action, the string, then the facts in one muted line.
            let mut facts = Vec::new();
            if x.size > 0 {
                facts.push(fmt::bytes(x.size));
            }
            if x.speed > 0 {
                facts.push(fmt::speed(x.speed));
            }
            if let Some(extra) = look.place.clone().or(eta) {
                facts.push(extra);
            }
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .gap(px(4.0))
                .py(px(8.0))
                .px(px(12.0))
                .text_size(px(size::SM))
                .text_color(t.fg_2)
                .border_b_1()
                .border_color(t.border_soft)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(check)
                        .child(
                            div()
                                .id(("xname", ix))
                                .flex_1()
                                .min_w_0()
                                .text_color(t.fg)
                                .truncate()
                                .tooltip(crate::widgets::tip(full_name.clone()))
                                .child(name),
                        )
                        .child(acts),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .child(string(fraction, look.string, false, t)),
                        )
                        .child(
                            div()
                                .w(px(34.0))
                                .text_right()
                                .num()
                                .text_color(t.fg_2)
                                .child(pct),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x(px(8.0))
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(status)
                        .child(div().num().child(facts.join(" · "))),
                )
        } else {
            let cells: Vec<AnyElement> = vec![
                check.into_any_element(),
                div()
                    .id(("xname", ix))
                    .text_color(t.fg)
                    .truncate()
                    .tooltip(crate::widgets::tip(full_name.clone()))
                    .child(name)
                    .into_any_element(),
                status.into_any_element(),
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .child(string(fraction, look.string, false, t)),
                    )
                    .child(
                        div()
                            .w(px(34.0))
                            .text_right()
                            .num()
                            .text_color(t.fg_2)
                            .child(pct),
                    )
                    .into_any_element(),
                div()
                    .num()
                    .child(if x.size == 0 {
                        "—".to_owned()
                    } else {
                        fmt::bytes(x.size)
                    })
                    .into_any_element(),
                div()
                    .num()
                    .text_color(if x.speed > 0 { t.fg } else { t.meta })
                    .child(if x.speed > 0 {
                        fmt::speed(x.speed)
                    } else {
                        "—".to_owned()
                    })
                    .into_any_element(),
                div()
                    .num()
                    .text_color(if look.place.is_some() {
                        t.remote
                    } else {
                        t.fg_2
                    })
                    .child(look.place.clone().or(eta).unwrap_or_else(|| "—".to_owned()))
                    .into_any_element(),
                acts.into_any_element(),
            ];
            body_row(&cols, cells, t)
        };
        let row = base
            .id(("xrow", ix))
            .relative()
            .px(px(12.0))
            .when(!selected, |el| el.hover(|s| s.bg(t.surface_2)))
            .on_click(cx.listener(move |app, ev: &ClickEvent, window, cx| {
                window.focus(&app.focus, cx);
                let m = ev.modifiers();
                app.transfers_pick(nav, m.control || m.platform, m.shift);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    app.transfers_context(nav, ev.position, cx);
                }),
            );
        decorate(
            row,
            if selected { Mark::All } else { Mark::None },
            cursor,
            t,
        )
        .into_any_element()
    }
}

/// A button handler that does `act` and keeps the click from also selecting the row.
fn act_click(
    cx: &mut Context<OrfApp>,
    act: Act,
) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |app, _, window, cx| {
        cx.stop_propagation();
        app.act(act.clone(), window, cx);
    })
}

/// The look of a selected row: the tint and the brass bar at its left edge, a quieter version
/// for a folder with only some of its files selected, a ring where the keyboard is.
pub(super) fn decorate(
    row: gpui::Stateful<gpui::Div>,
    mark: Mark,
    cursor: bool,
    t: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let bar = |color: gpui::Rgba| {
        div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(px(2.0))
            .bg(color)
    };
    row.map(|el| match mark {
        Mark::All => el.bg(t.accent_tint).child(bar(t.accent)),
        Mark::Partial => el.bg(t.surface_2).child(bar(t.border_strong)),
        Mark::None => el,
    })
    .when(cursor, |el| {
        el.child(
            div()
                .absolute()
                .inset_0()
                .border_1()
                .border_color(t.accent)
                .rounded(px(2.0)),
        )
    })
}

impl OrfApp {
    /// The transfers under the selected keys, in list order.
    fn selected_transfers(&self) -> Vec<Transfer> {
        let sel = &self.transfers_view.sel;
        self.transfers
            .iter()
            .filter(|x| sel.contains(&x.key))
            .cloned()
            .collect()
    }

    /// Whether the files of finished downloads are on this machine, to be opened.
    pub(crate) fn can_open_files(&self) -> bool {
        if cfg!(target_arch = "wasm32") {
            return false;
        }
        match self.backend.endpoint() {
            None => true,
            Some(label) => is_loopback_host(&label),
        }
    }

    /// Whether the keyboard is on the row `nav` and there is a selection to move.
    fn transfers_cursor(&self, nav: usize) -> bool {
        let v = &self.transfers_view;
        !v.sel.is_empty() && v.nav.get(nav).is_some_and(|row| v.sel.is_cursor(&row.id))
    }

    /// A click on the row `nav`, with the keys held.
    pub(crate) fn transfers_pick(&mut self, nav: usize, ctrl: bool, shift: bool) {
        let v = &mut self.transfers_view;
        if shift {
            v.sel.extend(&v.nav, nav);
        } else if ctrl {
            v.sel.toggle(&v.nav, nav);
        } else {
            v.sel.click(&v.nav, nav);
        }
    }

    /// Scrolls the list to the row of the selection `nav`.
    fn transfers_reveal(&self, nav: usize) {
        let v = &self.transfers_view;
        let at = v.rows.iter().position(|row| match row {
            TRow::Header(_, n) | TRow::Item(_, _, n) => *n == nav,
            TRow::More(_) => false,
        });
        if let Some(at) = at {
            v.list.scroll_to_reveal_item(at);
        }
    }

    /// The keys of the lists: arrows, Space, Ctrl+A, Delete and Enter.
    pub(crate) fn transfers_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transfers_view.filter.is_focused(window, cx) {
            return;
        }
        let m = ev.keystroke.modifiers;
        if m.alt || m.platform {
            return;
        }
        let v = &mut self.transfers_view;
        match (ev.keystroke.key.as_str(), m.control) {
            ("down" | "up", false) => {
                let delta = if ev.keystroke.key == "down" { 1 } else { -1 };
                if let Some(at) = v.sel.step(&v.nav, delta, m.shift) {
                    self.transfers_reveal(at);
                }
            }
            ("space", false) => {
                v.sel.toggle_cursor(&v.nav);
            }
            ("a", true) => {
                v.sel.all(&v.nav);
            }
            ("delete", false) => {
                let keys: Vec<String> = v.sel.keys().cloned().collect();
                self.ask_transfers(TxOp::Delete, keys, m.shift, cx);
            }
            ("enter", false) => self.open_selected(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Enter: opens the file of the row under the keyboard, or the folder of a folder.
    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_files() {
            return;
        }
        let v = &self.transfers_view;
        let Some(row) = v.sel.cursor_index(&v.nav).and_then(|at| v.nav.get(at)) else {
            return;
        };
        let single = matches!(row.id, RowId::Item(_));
        let file = self
            .transfers
            .iter()
            .filter(|x| row.keys.contains(&x.key))
            .find_map(|x| x.file.clone());
        if let Some(file) = file {
            let act = if single {
                Act::OpenFile(file)
            } else {
                Act::OpenFolder(file)
            };
            self.act(act, window, cx);
        }
    }

    /// Does `op` to what it applies to among `keys`, and says so.
    pub(crate) fn run_transfers(&mut self, op: TxOp, keys: &[String], cx: &mut Context<Self>) {
        let (live, over): (Vec<&Transfer>, Vec<&Transfer>) = self
            .transfers
            .iter()
            .filter(|x| keys.contains(&x.key) && op.applies(x))
            .partition(|x| !x.state.is_over());
        let live: Vec<String> = live.into_iter().map(|x| x.key.clone()).collect();
        let over: Vec<String> = over.into_iter().map(|x| x.key.clone()).collect();
        let (n_live, n_over) = (live.len() as i64, over.len() as i64);
        match op {
            TxOp::Pause if n_live > 0 => {
                self.send(Command::Pause { keys: live });
                self.toast(Icon::Pause, t!("toast-xfer-paused", n = n_live), cx);
            }
            TxOp::Resume if n_live > 0 => {
                self.send(Command::Resume { keys: live });
                self.toast(Icon::Play, t!("toast-xfer-resumed", n = n_live), cx);
            }
            TxOp::Retry if n_over > 0 => {
                self.send(Command::Retry { keys: over });
                self.toast(Icon::Refresh, t!("toast-xfer-retried", n = n_over), cx);
            }
            TxOp::Cancel if n_live > 0 => {
                self.send(Command::Cancel { keys: live });
                self.toast(Icon::X, t!("toast-xfer-cancelled", n = n_live), cx);
            }
            TxOp::Remove if n_over > 0 => {
                self.send(Command::Remove { keys: over });
                self.toast(Icon::Trash, t!("toast-xfer-removed", n = n_over), cx);
            }
            TxOp::Delete if n_live + n_over > 0 => {
                if n_live > 0 {
                    self.send(Command::Cancel { keys: live });
                }
                if n_over > 0 {
                    self.send(Command::Remove { keys: over });
                }
                let text = match (n_live, n_over) {
                    (live, 0) => t!("toast-xfer-cancelled", n = live),
                    (0, over) => t!("toast-xfer-removed", n = over),
                    (live, over) => t!("toast-xfer-both", live = live, over = over),
                };
                self.toast(Icon::Trash, text, cx);
            }
            _ => {}
        }
    }

    /// Like [`Self::run_transfers`], after asking when `op` would stop transfers that are not
    /// over, unless `skip` says not to ask.
    pub(crate) fn ask_transfers(
        &mut self,
        op: TxOp,
        keys: Vec<String>,
        skip: bool,
        cx: &mut Context<Self>,
    ) {
        let live = self
            .transfers
            .iter()
            .filter(|x| keys.contains(&x.key) && !x.state.is_over() && op.applies(x))
            .count();
        if live == 0 || skip || !op.destructive() {
            self.run_transfers(op, &keys, cx);
        } else {
            self.overlay = Overlay::Confirm(Confirm { op, keys, live });
        }
        cx.notify();
    }

    pub(crate) fn clear_list(&mut self, dir: Dir, which: Clear, cx: &mut Context<Self>) {
        let n = self
            .transfers
            .iter()
            .filter(|x| {
                x.dir == dir
                    && match which {
                        Clear::Finished => x.state.is_finished(),
                        Clear::Failed => x.state.is_retryable(),
                    }
            })
            .count() as i64;
        if n > 0 {
            self.send(Command::ClearFinished { dir, which });
            self.toast(Icon::Trash, t!("toast-xfer-removed", n = n), cx);
        }
    }

    /// The menu of a row: what can be done to the selection it is in. A click outside the
    /// selection selects that row first.
    pub(crate) fn transfers_context(
        &mut self,
        nav: usize,
        at: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        {
            let v = &mut self.transfers_view;
            let inside = v
                .nav
                .get(nav)
                .is_some_and(|row| v.sel.mark(row) == Mark::All);
            if !inside {
                v.sel.click(&v.nav, nav);
            }
        }
        let selected = self.selected_transfers();
        let keys_for = |op: TxOp| -> Vec<String> {
            selected
                .iter()
                .filter(|x| op.applies(x))
                .map(|x| x.key.clone())
                .collect()
        };
        let mut entries = Vec::new();
        let pause = keys_for(TxOp::Pause);
        let resume = keys_for(TxOp::Resume);
        let retry = keys_for(TxOp::Retry);
        let cancel = keys_for(TxOp::Cancel);
        let remove = keys_for(TxOp::Remove);
        if !pause.is_empty() {
            entries.push(MenuEntry::new(
                Icon::Pause,
                t!("xfer-pause"),
                Act::Transfers(TxOp::Pause, pause),
            ));
        }
        if !resume.is_empty() {
            entries.push(MenuEntry::new(
                Icon::Play,
                t!("xfer-resume"),
                Act::Transfers(TxOp::Resume, resume),
            ));
        }
        if !retry.is_empty() {
            entries.push(MenuEntry::new(
                Icon::Refresh,
                t!("xfer-retry"),
                Act::Transfers(TxOp::Retry, retry),
            ));
        }
        if !cancel.is_empty() {
            entries.push(
                MenuEntry::new(
                    Icon::X,
                    t!("xfer-cancel"),
                    Act::AskTransfers(TxOp::Cancel, cancel),
                )
                .kbd("Del"),
            );
        }
        if !remove.is_empty() {
            entries.push(
                MenuEntry::new(
                    Icon::Trash,
                    t!("xfer-remove"),
                    Act::Transfers(TxOp::Remove, remove),
                )
                .kbd("Del"),
            );
        }
        let files: Vec<&String> = selected.iter().filter_map(|x| x.file.as_ref()).collect();
        if self.can_open_files() && !files.is_empty() {
            let mut open = Vec::new();
            if let [one] = selected.as_slice()
                && let Some(file) = &one.file
            {
                open.push(MenuEntry::new(
                    Icon::Play,
                    t!("xfer-open-file"),
                    Act::OpenFile(file.clone()),
                ));
            }
            open.push(MenuEntry::new(
                Icon::FolderOpen,
                t!("xfer-open-folder"),
                Act::OpenFolder(files[0].clone()),
            ));
            entries.extend(open);
        }
        if let [one] = selected.as_slice() {
            entries.push(MenuEntry::new(
                Icon::Link,
                t!("menu-copy-link"),
                Act::Copy(fmt::slsk_link(&one.user, &one.path)),
            ));
        }
        let mut users: Vec<&str> = selected.iter().map(|x| x.user.as_str()).collect();
        users.sort_unstable();
        users.dedup();
        if let [user] = users.as_slice() {
            if !entries.is_empty() {
                entries.push(MenuEntry::separator());
            }
            entries.extend(self.user_menu(user));
        }
        if !entries.is_empty() {
            self.open_menu(at, entries, cx);
        }
    }

    /// The bar over a list that has a selection: how many, and what can be done to them.
    fn selection_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let selected = self.selected_transfers();
        let keys_for = |op: TxOp| -> Vec<String> {
            selected
                .iter()
                .filter(|x| op.applies(x))
                .map(|x| x.key.clone())
                .collect()
        };
        let mut bar = div()
            .id("xfer-selection")
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_h(px(40.0))
            .px(px(12.0))
            .py(px(4.0))
            .bg(t.accent_tint)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .medium()
                    .text_color(t.fg)
                    .child(t!("xfer-selected", n = selected.len() as i64)),
            );
        let pause = keys_for(TxOp::Pause);
        if !pause.is_empty() {
            bar = bar.child(
                Button::new("sel-pause", t!("xfer-pause"))
                    .small()
                    .icon(Icon::Pause)
                    .on_click(act_click(cx, Act::Transfers(TxOp::Pause, pause))),
            );
        }
        let resume = keys_for(TxOp::Resume);
        if !resume.is_empty() {
            bar = bar.child(
                Button::new("sel-resume", t!("xfer-resume"))
                    .small()
                    .icon(Icon::Play)
                    .on_click(act_click(cx, Act::Transfers(TxOp::Resume, resume))),
            );
        }
        let retry = keys_for(TxOp::Retry);
        if !retry.is_empty() {
            bar = bar.child(
                Button::new("sel-retry", t!("xfer-retry"))
                    .small()
                    .icon(Icon::Refresh)
                    .on_click(act_click(cx, Act::Transfers(TxOp::Retry, retry))),
            );
        }
        let cancel = keys_for(TxOp::Cancel);
        if !cancel.is_empty() {
            bar = bar.child(
                Button::new("sel-cancel", t!("xfer-cancel"))
                    .small()
                    .icon(Icon::X)
                    .on_click(act_click(cx, Act::AskTransfers(TxOp::Cancel, cancel))),
            );
        }
        let remove = keys_for(TxOp::Remove);
        if !remove.is_empty() {
            bar = bar.child(
                Button::new("sel-remove", t!("xfer-remove"))
                    .small()
                    .icon(Icon::Trash)
                    .on_click(act_click(cx, Act::Transfers(TxOp::Remove, remove))),
            );
        }
        if self.can_open_files()
            && let Some(file) = selected.iter().find_map(|x| x.file.clone())
        {
            bar = bar.child(
                Button::new("sel-open", t!("xfer-open-folder"))
                    .small()
                    .ghost()
                    .icon(Icon::FolderOpen)
                    .on_click(act_click(cx, Act::OpenFolder(file))),
            );
        }
        bar.child(div().flex_1())
            .child(
                Button::new("sel-clear", t!("xfer-clear-selection"))
                    .small()
                    .ghost()
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.transfers_view.sel.clear();
                        cx.notify();
                    })),
            )
            .child(kbd("Esc", &t))
            .into_any_element()
    }

    /// The question before transfers that are not over are stopped.
    pub(crate) fn render_confirm(&self, confirm: &Confirm, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let op = confirm.op;
        let keys = confirm.keys.clone();
        let live = confirm.live as i64;
        div()
            .id("confirm-dialog")
            .flex()
            .flex_col()
            .w(px(440.0))
            .max_w(gpui::relative(0.94))
            .bg(t.surface_2)
            .border_1()
            .border_color(t.border_strong)
            .rounded(px(metric::RADIUS_LG))
            .shadow(t.shadow_dialog.boxes())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(16.0))
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::MD))
                            .text_color(t.fg)
                            .child(t!("confirm-xfer-title", n = live)),
                    )
                    .child(
                        div()
                            .text_size(px(size::SM))
                            .text_color(t.muted)
                            .child(t!("confirm-xfer-body")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(t.border)
                    .child(
                        Button::new("confirm-keep", t!("confirm-xfer-keep"))
                            .ghost()
                            .on_click(cx.listener(|app, _, _, cx| app.close_overlay(cx))),
                    )
                    .child(
                        Button::new("confirm-stop", t!("confirm-xfer-stop"))
                            .danger()
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.overlay = Overlay::None;
                                app.run_transfers(op, &keys, cx);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transfer(dir: Dir, state: XferState) -> Transfer {
        Transfer {
            key: "d1".to_owned(),
            dir,
            user: "u".to_owned(),
            path: "a\\b.flac".to_owned(),
            size: 10,
            bytes: 0,
            speed: 0,
            state,
            file: None,
        }
    }

    #[test]
    fn ops_apply_to_the_states_they_mean() {
        let running = transfer(Dir::Down, XferState::Running);
        let paused = transfer(Dir::Down, XferState::Paused);
        let failed = transfer(
            Dir::Down,
            XferState::Failed {
                reason: "no".to_owned(),
            },
        );
        let done = transfer(Dir::Down, XferState::Done);
        assert!(TxOp::Pause.applies(&running) && !TxOp::Pause.applies(&paused));
        assert!(TxOp::Resume.applies(&paused) && !TxOp::Resume.applies(&running));
        assert!(TxOp::Retry.applies(&failed) && !TxOp::Retry.applies(&done));
        assert!(TxOp::Cancel.applies(&paused) && !TxOp::Cancel.applies(&done));
        assert!(TxOp::Remove.applies(&done) && !TxOp::Remove.applies(&running));
        // An upload has no pause and no retry: the queue is held as a whole.
        let upload = transfer(Dir::Up, XferState::Running);
        assert!(!TxOp::Pause.applies(&upload));
        assert!(!TxOp::Retry.applies(&transfer(Dir::Up, XferState::Cancelled)));
    }

    #[test]
    fn the_chips_group_the_states() {
        let queued = XferState::Queued { place: Some(3) };
        assert!(XferFilter::Active.admits(&XferState::Running));
        assert!(!XferFilter::Active.admits(&queued));
        assert!(XferFilter::Queued.admits(&queued));
        assert!(XferFilter::Queued.admits(&XferState::Paused));
        assert!(XferFilter::Queued.admits(&XferState::Requested));
        assert!(XferFilter::Finished.admits(&XferState::Done));
        assert!(XferFilter::Failed.admits(&XferState::Cancelled));
        assert!(XferFilter::Failed.admits(&XferState::TimedOut));
        assert!(XferFilter::All.admits(&XferState::Done));
    }
}

/// Whether the host of `host:port/base` (or a URL) is exactly `localhost` or a loopback IP.
fn is_loopback_host(label: &str) -> bool {
    let rest = label.split_once("://").map_or(label, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match authority.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((host, _)) => host,
            None => return false,
        },
        None => authority
            .rsplit_once(':')
            .map_or(authority, |(host, _)| host),
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod loopback_tests {
    use super::is_loopback_host;

    #[test]
    fn only_exact_loopback_hosts() {
        for ok in [
            "127.0.0.1:8080",
            "localhost:7000/x",
            "[::1]:80",
            "http://127.0.0.2/",
            "u:p@localhost:1",
        ] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for bad in [
            "localhost.evil.com:80",
            "127.evil.com",
            "127.0.0.1.evil.com:1",
            "[::1",
            "nas.lan:7000",
            "evil.com/127.0.0.1",
            "x@evil.com:1/localhost",
        ] {
            assert!(!is_loopback_host(bad), "{bad}");
        }
    }
}
