// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Browse Shares: one tab per user, a folder tree and the files of the folder picked.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    ScrollStrategy, StatefulInteractiveElement, Styled, UniformListScrollHandle, Window, div,
    uniform_list,
};
use orf_api::{SharedFile, SharedListing};

use super::common::{active_after_remove, tab, tab_close};
use crate::app::{Act, MenuEntry, OrfApp};
use crate::backend::Backend;
use crate::fmt;
use crate::model::{Command, Presence};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, metric, size};
use crate::widgets::{
    Avatar, Badge, Banner, Button, Column, EmptyState, Icon, IconButton, InputField, Spinner,
    TextExt, TextField, Tone, body_row, header_row, icon,
};

enum Load {
    Waiting,
    Ready,
    Failed(String),
}

struct Node {
    name: String,
    depth: usize,
    children: BTreeSet<String>,
    /// Indices into `BrowseTab::files` of the files directly in this folder.
    files: Vec<usize>,
    total: usize,
    locked: usize,
}

struct TreeRow {
    path: String,
    depth: usize,
    name: String,
    open: bool,
    leaf: bool,
    total: usize,
    locked: bool,
}

/// Folders of a share list: each with its children, its own files and the totals below it.
fn build_tree(files: &[(SharedFile, bool)]) -> (BTreeMap<String, Node>, BTreeSet<String>) {
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut roots = BTreeSet::new();
    for (ix, (file, locked)) in files.iter().enumerate() {
        let mut path = String::new();
        let mut parent: Option<String> = None;
        for (depth, part) in fmt::folder(&file.path)
            .split('\\')
            .filter(|p| !p.is_empty())
            .enumerate()
        {
            if !path.is_empty() {
                path.push('\\');
            }
            path.push_str(part);
            let node = nodes.entry(path.clone()).or_insert_with(|| Node {
                name: part.to_owned(),
                depth,
                children: BTreeSet::new(),
                files: Vec::new(),
                total: 0,
                locked: 0,
            });
            node.total += 1;
            node.locked += usize::from(*locked);
            match &parent {
                Some(up) => {
                    if let Some(up) = nodes.get_mut(up) {
                        up.children.insert(path.clone());
                    }
                }
                None => {
                    roots.insert(path.clone());
                }
            }
            parent = Some(path.clone());
        }
        if let Some(last) = parent
            && let Some(node) = nodes.get_mut(&last)
        {
            node.files.push(ix);
        }
    }
    for node in nodes.values_mut() {
        node.files
            .sort_by_cached_key(|&ix| files.get(ix).map(|f| f.0.path.to_lowercase()));
    }
    (nodes, roots)
}

pub struct BrowseTab {
    pub user: String,
    load: Load,
    /// Every file; the flag says it is locked.
    files: Vec<(SharedFile, bool)>,
    nodes: BTreeMap<String, Node>,
    roots: BTreeSet<String>,
    expanded: HashSet<String>,
    selected_dir: Option<String>,
    selected_file: Option<usize>,
    rows: Vec<TreeRow>,
    rows_dirty: bool,
    filter: InputField,
    seen_filter: String,
    expand_all: bool,
    /// What a `slsk://` link asked for, until the share list is there to find it in.
    goal: Option<Goal>,
    /// The next frame brings the folder and file picked by a link into view.
    scroll_to_pick: bool,
    tree_scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
}

/// The place in a share list that a `slsk://` link names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Goal {
    /// The Soulseek path, parts joined with `\`.
    path: String,
    /// The link said it is a folder.
    folder: bool,
}

/// `path` as the tree keys write it: its parts joined with `\`, none empty.
fn tree_key(path: &str) -> String {
    path.split('\\')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\\")
}

/// The folder and the file (an index into `files`) that `goal` names: the file when the path is
/// one, unless the link says folder, else the folder. Spelling is matched exactly first, then in
/// any case.
fn locate(
    files: &[(SharedFile, bool)],
    nodes: &BTreeMap<String, Node>,
    goal: &Goal,
) -> Option<(String, Option<usize>)> {
    let lower = goal.path.to_lowercase();
    let same = |key: &str, fold: bool| {
        if fold {
            key.to_lowercase() == lower
        } else {
            key == goal.path
        }
    };
    let file = |fold: bool| {
        files
            .iter()
            .position(|(f, _)| same(&tree_key(&f.path), fold))
    };
    let file = if goal.folder {
        None
    } else {
        file(false).or_else(|| file(true))
    };
    let dir = match file.and_then(|ix| files.get(ix)) {
        Some((f, _)) => tree_key(fmt::folder(&f.path)),
        None => {
            let key = |fold: bool| nodes.keys().find(|key| same(key, fold));
            key(false).or_else(|| key(true))?.clone()
        }
    };
    nodes.contains_key(&dir).then_some((dir, file))
}

impl BrowseTab {
    fn new(user: &str, cx: &mut gpui::App) -> Self {
        Self {
            user: user.to_owned(),
            load: Load::Waiting,
            files: Vec::new(),
            nodes: BTreeMap::new(),
            roots: BTreeSet::new(),
            expanded: HashSet::new(),
            selected_dir: None,
            selected_file: None,
            rows: Vec::new(),
            rows_dirty: true,
            filter: InputField::new(cx),
            seen_filter: String::new(),
            expand_all: false,
            goal: None,
            scroll_to_pick: false,
            tree_scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
        }
    }

    /// Opens the folders down to what `goal` names and picks it: the file when the path is one
    /// (unless the link says folder), else the folder. Whether the list has it.
    fn reveal(&mut self, goal: &Goal) -> bool {
        let Some((dir, file)) = locate(&self.files, &self.nodes, goal) else {
            return false;
        };
        let mut open = String::new();
        for part in dir.split('\\') {
            if !open.is_empty() {
                open.push('\\');
            }
            open.push_str(part);
            self.expanded.insert(open.clone());
        }
        self.selected_dir = Some(dir);
        self.selected_file = file;
        self.rows_dirty = true;
        self.scroll_to_pick = true;
        true
    }

    /// Takes the share list in. `true` when a link asked for a place in it that it does not have.
    fn set_listing(&mut self, listing: SharedListing) -> bool {
        let SharedListing {
            files,
            locked_files,
        } = listing;
        self.files = files
            .into_iter()
            .map(|f| (f, false))
            .chain(locked_files.into_iter().map(|f| (f, true)))
            .collect();
        (self.nodes, self.roots) = build_tree(&self.files);
        self.load = Load::Ready;
        // Open the first folder that holds files.
        let first = self
            .nodes
            .iter()
            .find(|(_, n)| !n.files.is_empty())
            .map(|(p, _)| p.clone());
        self.expanded.clear();
        self.selected_dir = first.clone();
        if let Some(first) = first {
            let mut path = String::new();
            for part in first.split('\\') {
                if !path.is_empty() {
                    path.push('\\');
                }
                path.push_str(part);
                self.expanded.insert(path.clone());
            }
        }
        self.selected_file = None;
        self.rows_dirty = true;
        // A link that asked for a place in the list: not finding it leaves the first folder.
        self.goal.take().is_some_and(|goal| !self.reveal(&goal))
    }

    fn rebuild_rows(&mut self, filter: &str) {
        self.rows_dirty = false;
        self.seen_filter = filter.to_owned();
        let needle = filter.to_lowercase();
        let filtering = !needle.is_empty();
        // A folder shows when its path or a descendant's matches.
        let mut visible: HashSet<&str> = HashSet::new();
        if filtering {
            for path in self.nodes.keys() {
                if path.to_lowercase().contains(&needle) {
                    let mut p = String::new();
                    for part in path.split('\\') {
                        if !p.is_empty() {
                            p.push('\\');
                        }
                        p.push_str(part);
                        if let Some((k, _)) = self.nodes.get_key_value(&p) {
                            visible.insert(k.as_str());
                        }
                    }
                }
            }
        }
        let mut rows = Vec::new();
        let mut stack: Vec<&String> = self.roots.iter().rev().collect();
        while let Some(path) = stack.pop() {
            let Some(node) = self.nodes.get(path) else {
                continue;
            };
            if filtering && !visible.contains(path.as_str()) {
                continue;
            }
            let open = filtering || self.expand_all || self.expanded.contains(path);
            rows.push(TreeRow {
                path: path.clone(),
                depth: node.depth,
                name: node.name.clone(),
                open,
                leaf: node.children.is_empty(),
                total: node.total,
                locked: node.locked > 0 && node.locked == node.total,
            });
            if open {
                stack.extend(node.children.iter().rev());
            }
        }
        self.rows = rows;
    }

    fn dir_files(&self) -> Vec<usize> {
        self.selected_dir
            .as_ref()
            .and_then(|d| self.nodes.get(d))
            .map(|n| n.files.clone())
            .unwrap_or_default()
    }

    /// The downloads of a folder: its files, and with `deep` those of the folders below.
    fn downloads(&self, dir: &str, deep: bool) -> Vec<(String, String, u64)> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_owned()];
        while let Some(path) = stack.pop() {
            let Some(node) = self.nodes.get(&path) else {
                continue;
            };
            for &ix in &node.files {
                if let Some((file, locked)) = self.files.get(ix)
                    && !locked
                {
                    out.push((self.user.clone(), file.path.clone(), file.size));
                }
            }
            if deep {
                stack.extend(node.children.iter().cloned());
            }
        }
        out
    }
}

#[derive(Default)]
pub struct BrowseScreen {
    tabs: Vec<BrowseTab>,
    /// `None` shows the "whose shares" prompt.
    active: Option<usize>,
    prompt: Option<InputField>,
    /// The window is a phone's: the tree sits over the files.
    phone: bool,
    /// The files page has no room for the type, quality and length columns.
    narrow: bool,
}

impl BrowseScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            prompt: Some(InputField::new(cx)),
            phone: false,
            narrow: false,
        }
    }

    /// Opens (or switches to) the tab of `user` and asks for the share list.
    pub fn open(&mut self, user: &str, backend: &Arc<dyn Backend>, cx: &mut gpui::App) {
        if let Some(at) = self.tabs.iter().position(|t| t.user == user) {
            self.active = Some(at);
            return;
        }
        self.tabs.push(BrowseTab::new(user, cx));
        self.active = Some(self.tabs.len() - 1);
        backend.send(Command::Browse {
            user: user.to_owned(),
        });
        backend.send(Command::WatchUser {
            user: user.to_owned(),
        });
    }

    /// Asks for the share list of `user` and shows it in its tab, which is opened if it is not
    /// there; the tab being shown stays the one shown.
    pub fn open_in_background(
        &mut self,
        user: &str,
        backend: &Arc<dyn Backend>,
        cx: &mut gpui::App,
    ) {
        if !self.tabs.iter().any(|t| t.user == user) {
            self.tabs.push(BrowseTab::new(user, cx));
            if self.active.is_none() {
                self.active = Some(self.tabs.len() - 1);
            }
        }
        backend.send(Command::Browse {
            user: user.to_owned(),
        });
    }

    /// Opens the tab of the user a `slsk://` link names, and picks the folder or file it names
    /// once the share list is there (at once when it already is). `true` when the list is there
    /// and does not have that place.
    pub fn open_link(
        &mut self,
        link: &fmt::SlskLink,
        backend: &Arc<dyn Backend>,
        cx: &mut gpui::App,
    ) -> bool {
        let goal = (!link.path.is_empty()).then(|| Goal {
            path: link.path.clone(),
            folder: link.folder,
        });
        let at = self.tabs.iter().position(|t| t.user == link.user);
        let Some(at) = at else {
            let mut tab = BrowseTab::new(&link.user, cx);
            tab.goal = goal;
            self.tabs.push(tab);
            self.active = Some(self.tabs.len() - 1);
            backend.send(Command::Browse {
                user: link.user.clone(),
            });
            backend.send(Command::WatchUser {
                user: link.user.clone(),
            });
            return false;
        };
        self.active = Some(at);
        let Some(tab) = self.tabs.get_mut(at) else {
            return false;
        };
        match tab.load {
            Load::Ready => goal.is_some_and(|goal| !tab.reveal(&goal)),
            Load::Waiting => {
                tab.goal = goal.or(tab.goal.take());
                false
            }
            Load::Failed(_) => {
                tab.load = Load::Waiting;
                tab.goal = goal;
                backend.send(Command::Browse {
                    user: link.user.clone(),
                });
                false
            }
        }
    }

    /// Takes a share list in; `true` when a link asked for a place in it that it does not have.
    pub fn on_result(&mut self, user: &str, result: Result<SharedListing, String>) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.user == user) else {
            return false;
        };
        match result {
            Ok(listing) => tab.set_listing(listing),
            Err(error) => {
                tab.load = Load::Failed(error);
                false
            }
        }
    }

    fn close(&mut self, at: usize) {
        if at < self.tabs.len() {
            self.tabs.remove(at);
            self.active = active_after_remove(self.active, at, self.tabs.len());
        }
    }

    fn current(&self) -> Option<&BrowseTab> {
        self.active.and_then(|a| self.tabs.get(a))
    }

    fn current_mut(&mut self) -> Option<&mut BrowseTab> {
        self.active.and_then(|a| self.tabs.get_mut(a))
    }
}

impl OrfApp {
    pub(crate) fn render_browse(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        self.browse.phone = crate::app::is_phone(window);
        self.browse.narrow = window.viewport_size().width < px(1300.0);
        let mut root = super::super::app::screen_root();
        let mut bar = div()
            .flex()
            .flex_none()
            .items_stretch()
            .h(px(metric::TABS))
            .px(px(8.0))
            .gap(px(2.0))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.border)
            .overflow_hidden();
        for (i, tb) in self.browse.tabs.iter().enumerate() {
            let on = self.browse.active == Some(i);
            bar = bar.child(
                tab(("btab", i), on, &t)
                    .child(icon(Icon::Browse, 14.0, if on { t.fg } else { t.meta }))
                    .child(div().truncate().child(tb.user.clone()))
                    .child(tab_close(("btab-x", i), &t).on_click(cx.listener(
                        move |app, _, _, cx| {
                            app.browse.close(i);
                            cx.stop_propagation();
                            cx.notify();
                        },
                    )))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.browse.active = Some(i);
                        cx.notify();
                    })),
            );
        }
        bar = bar.child(
            tab("btab-new", self.browse.active.is_none(), &t)
                .child(icon(Icon::Plus, 14.0, t.muted))
                .on_click(cx.listener(|app, _, window, cx| {
                    app.browse.active = None;
                    if let Some(p) = &app.browse.prompt {
                        p.focus(window, cx);
                    }
                    cx.notify();
                })),
        );
        root = root.child(bar);
        if self.browse.current().is_none() {
            return root.child(self.browse_prompt(cx)).into_any_element();
        }
        // Rebuild the tree rows when the listing or the filter changed.
        let filter = self
            .browse
            .current()
            .map(|t| t.filter.text(cx))
            .unwrap_or_default();
        if let Some(tb) = self.browse.current_mut()
            && (tb.rows_dirty || tb.seen_filter != filter)
        {
            tb.rebuild_rows(&filter);
        }
        // A link picked a folder, and maybe a file: bring them into view.
        if let Some(tb) = self.browse.current_mut()
            && tb.scroll_to_pick
        {
            tb.scroll_to_pick = false;
            let row = tb
                .rows
                .iter()
                .position(|row| Some(&row.path) == tb.selected_dir.as_ref());
            if let Some(row) = row {
                tb.tree_scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
            let file = tb
                .selected_file
                .and_then(|file| tb.dir_files().iter().position(|&ix| ix == file));
            if let Some(file) = file {
                tb.files_scroll.scroll_to_item(file, ScrollStrategy::Center);
            }
        }
        let Some(tb) = self.browse.current() else {
            return root.into_any_element();
        };
        let user = tb.user.clone();
        root = root.child(self.browse_card(cx));
        match &tb.load {
            Load::Waiting => {
                root = root
                    .child(
                        Banner::new(Tone::Remote, Icon::Cloud)
                            .child(
                                div()
                                    .child(
                                        div()
                                            .strong()
                                            .text_color(t.fg)
                                            .child(t!("browse-receiving"))
                                            .into_any_element(),
                                    )
                                    .child(format!(" {}", t!("browse-receiving-body"))),
                            )
                            .action(div().flex_1())
                            .action(Spinner::new("browse-spin", 14.0, t.remote))
                            .action(Button::new("browse-cancel", t!("cancel")).small().on_click(
                                cx.listener(|app, _, _, cx| {
                                    if let Some(at) = app.browse.active {
                                        app.browse.close(at);
                                    }
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div().flex().flex_1().items_center().justify_center().child(
                            EmptyState::new(t!("browse-waiting", user = user.clone()))
                                .body(t!("browse-waiting-body")),
                        ),
                    );
            }
            Load::Failed(error) => {
                let offline = self
                    .presence
                    .get(&user)
                    .is_some_and(|p| *p == Presence::Offline);
                let retry_user = user.clone();
                root = root.child(
                    div().flex().flex_1().items_center().justify_center().child(
                        EmptyState::new(if offline {
                            t!("browse-offline", user = user.clone())
                        } else {
                            t!("browse-failed", user = user.clone())
                        })
                        .icon(Icon::WifiOff, true)
                        .body(if offline {
                            t!("browse-offline-body")
                        } else {
                            error.clone()
                        })
                        .action(
                            Button::new("browse-retry", t!("xfer-retry"))
                                .primary()
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(tb) = app.browse.current_mut() {
                                        tb.load = Load::Waiting;
                                    }
                                    app.send(Command::Browse {
                                        user: retry_user.clone(),
                                    });
                                    cx.notify();
                                })),
                        ),
                    ),
                );
            }
            Load::Ready => {
                root = root.child(self.browse_body(&t, cx));
            }
        }
        root.into_any_element()
    }

    fn browse_prompt(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(prompt) = self.browse.prompt.clone() else {
            return div().into_any_element();
        };
        let go = crate::app::act_on(cx, |app, window, cx| app.browse_prompt_go(window, cx));
        let go2 = crate::app::act_on(cx, |app, window, cx| app.browse_prompt_go(window, cx));
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(t!("browse-empty-title"))
                    .lyre()
                    .body(t!("browse-empty-body"))
                    .action(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .w(px(380.0))
                            .child(
                                div().flex_1().child(
                                    TextField::new(&prompt)
                                        .leading(Icon::User)
                                        .placeholder(t!("browse-prompt"))
                                        .on_submit(go),
                                ),
                            )
                            .child(
                                Button::new("browse-go", t!("browse-go"))
                                    .primary()
                                    .on_click(move |_, window, cx| go2(window, cx)),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn browse_prompt_go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.browse.prompt.clone() else {
            return;
        };
        let user = prompt.text(cx).trim().to_owned();
        if user.is_empty() {
            return;
        }
        prompt.clear(cx);
        self.open_browse(&user, window, cx);
    }

    /// The user card under the tabs.
    fn browse_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let Some(tb) = self.browse.current() else {
            return div().into_any_element();
        };
        let user = tb.user.clone();
        let presence = self.presence.get(&user).copied().unwrap_or_default();
        let is_buddy = self.buddies.iter().any(|b| b.name == user);
        let stats = self.user.stats.get(&user).copied();
        let mut line: Vec<String> = Vec::new();
        if matches!(tb.load, Load::Ready) {
            let dirs = tb.nodes.len();
            line.push(t!("browse-files", n = fmt::count(tb.files.len() as u64)));
            line.push(t!("browse-folders", n = fmt::count(dirs as u64)));
            let total: u64 = tb.files.iter().map(|(f, _)| f.size).sum();
            line.push(fmt::bytes(total));
        }
        if let Some((speed, _, _)) = stats
            && speed > 0
        {
            line.push(t!("browse-avg-speed", speed = fmt::speed(u64::from(speed))));
        }
        let selected_dir = tb.selected_dir.clone();
        let can_download = selected_dir
            .as_ref()
            .is_some_and(|d| !tb.downloads(d, false).is_empty());
        let (tone, label) = match presence {
            Presence::Online => (Tone::Ok, t!("presence-online")),
            Presence::Away => (Tone::Warn, t!("presence-away")),
            Presence::Offline => (Tone::Bad, t!("presence-offline")),
        };
        let u1 = user.clone();
        let u2 = user.clone();
        let u3 = user.clone();
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(12.0))
            .px(px(16.0))
            .py(px(12.0))
            .child(Avatar::new(user.clone()).size(40.0).serif())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(200.0))
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .serif()
                                    .text_size(px(size::LG))
                                    .text_color(t.fg)
                                    .child(user.clone()),
                            )
                            .child(
                                IconButton::new(
                                    "buddy-star",
                                    if is_buddy { Icon::StarFill } else { Icon::Star },
                                )
                                .small()
                                .on(is_buddy)
                                .tooltip(if is_buddy {
                                    t!("browse-remove-buddy")
                                } else {
                                    t!("menu-add-buddy")
                                })
                                .on_click(cx.listener(
                                    move |app, _, _, cx| {
                                        if app.buddies.iter().any(|b| b.name == u3) {
                                            app.send(Command::RemoveBuddy { user: u3.clone() });
                                        } else {
                                            app.send(Command::AddBuddy { user: u3.clone() });
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(Badge::new(label).tone(tone).dot()),
                    )
                    .child(
                        div()
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .truncate()
                            .child(line.join(" · ")),
                    ),
            )
            .child(
                Button::new("browse-msg", t!("menu-message"))
                    .icon(Icon::Chat)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::Message(u1.clone()), window, cx)
                    })),
            )
            .child(
                Button::new("browse-profile", t!("browse-profile"))
                    .icon(Icon::User)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::UserInfo(u2.clone()), window, cx)
                    })),
            )
            .child(
                Button::new("browse-dl-folder", t!("browse-download-folder"))
                    .primary()
                    .icon(Icon::Download)
                    .disabled(!can_download)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        let files = app
                            .browse
                            .current()
                            .and_then(|tb| tb.selected_dir.as_ref().map(|d| tb.downloads(d, false)))
                            .unwrap_or_default();
                        if !files.is_empty() {
                            app.act(Act::Download(files), window, cx);
                        }
                    })),
            )
            .into_any_element()
    }

    fn browse_body(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(tb) = self.browse.current() else {
            return div().into_any_element();
        };
        let filter = tb.filter.clone();
        let expand_all = tb.expand_all;
        let tree_count = tb.rows.len();
        let tree_scroll = tb.tree_scroll.clone();
        let phone = self.browse.phone;
        let tree = div()
            .flex()
            .flex_col()
            .flex_none()
            .when(phone, |d| d.w_full().h(px(200.0)).border_b_1())
            .when(!phone, |d| d.w(px(300.0)).h_full().border_r_1())
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .p(px(8.0))
                    .child(
                        div().flex_1().child(
                            TextField::new(&filter)
                                .leading(Icon::Search)
                                .placeholder(t!("browse-filter")),
                        ),
                    )
                    .child(
                        IconButton::new("expand-all", Icon::Sort)
                            .tooltip(if expand_all {
                                t!("browse-collapse")
                            } else {
                                t!("browse-expand")
                            })
                            .on_click(cx.listener(|app, _, _, cx| {
                                if let Some(tb) = app.browse.current_mut() {
                                    tb.expand_all = !tb.expand_all;
                                    tb.rows_dirty = true;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                uniform_list(
                    "tree",
                    tree_count,
                    cx.processor(|app, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|ix| {
                                div()
                                    .w_full()
                                    .child(app.tree_row(ix, cx))
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&tree_scroll)
                .flex_1()
                .min_h_0(),
            );
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .when(phone, |d| d.flex_col())
            .border_t_1()
            .border_color(t.border)
            .child(tree)
            .child(self.browse_files(t, cx))
            .into_any_element()
    }

    fn tree_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let Some(tb) = self.browse.current() else {
            return div().into_any_element();
        };
        let Some(row) = tb.rows.get(ix) else {
            return div().into_any_element();
        };
        let selected = tb.selected_dir.as_deref() == Some(row.path.as_str());
        let path = row.path.clone();
        let toggle = row.path.clone();
        let menu = row.path.clone();
        let user = tb.user.clone();
        let locked = row.locked;
        div()
            .id(("tn", ix))
            .relative()
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(26.0))
            .pl(px(8.0 + row.depth as f32 * 16.0))
            .pr(px(10.0))
            .cursor_pointer()
            .text_size(px(size::SM))
            .text_color(if selected { t.fg } else { t.fg_2 })
            .when(selected, |el| {
                el.bg(t.accent_tint).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.0))
                        .bg(t.accent),
                )
            })
            .when(!selected, |el| el.hover(|s| s.bg(t.surface_2)))
            .child(
                div()
                    .id(("tn-chev", ix))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.0))
                    .when(!row.leaf, |el| {
                        el.child(icon(
                            if row.open {
                                Icon::ChevDown
                            } else {
                                Icon::ChevRight
                            },
                            14.0,
                            t.meta,
                        ))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(tb) = app.browse.current_mut() {
                                if !tb.expanded.remove(&toggle) {
                                    tb.expanded.insert(toggle.clone());
                                }
                                tb.rows_dirty = true;
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                    }),
            )
            .child(icon(
                if locked {
                    Icon::FolderLock
                } else {
                    Icon::Browse
                },
                14.0,
                t.meta,
            ))
            .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
            .when(locked, |el| {
                el.child(Badge::new(t!("browse-locked-badge")).tone(Tone::Plain))
            })
            .child(
                div()
                    .flex_none()
                    .num()
                    .text_size(px(size::XS))
                    .text_color(t.meta)
                    .child(fmt::count(row.total as u64)),
            )
            .on_click(cx.listener(move |app, _, _, cx| {
                if let Some(tb) = app.browse.current_mut() {
                    tb.selected_dir = Some(path.clone());
                    tb.selected_file = None;
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    let (shallow, deep) = app
                        .browse
                        .current()
                        .map(|tb| (tb.downloads(&menu, false), tb.downloads(&menu, true)))
                        .unwrap_or_default();
                    let mut entries = Vec::new();
                    if !shallow.is_empty() {
                        entries.push(MenuEntry::new(
                            Icon::Download,
                            t!("browse-download-folder"),
                            Act::Download(shallow),
                        ));
                    }
                    if !deep.is_empty() {
                        entries.push(MenuEntry::new(
                            Icon::Download,
                            t!("browse-download-deep", n = deep.len() as i64),
                            Act::Download(deep),
                        ));
                    }
                    entries.push(MenuEntry::new(
                        Icon::Link,
                        t!("menu-copy-link"),
                        Act::Copy(fmt::slsk_folder_link(&user, &menu)),
                    ));
                    app.open_menu(ev.position, entries, cx);
                }),
            )
            .into_any_element()
    }

    fn browse_files(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(tb) = self.browse.current() else {
            return div().into_any_element();
        };
        let dir = tb.selected_dir.clone();
        let node = dir.as_ref().and_then(|d| tb.nodes.get(d));
        let locked_dir = node.is_some_and(|n| {
            n.locked > 0 && n.locked == n.total && n.files.iter().all(|&i| tb.files[i].1)
        });
        let user = tb.user.clone();
        let Some(node) = node else {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(EmptyState::new(t!("browse-pick")).body(t!("browse-pick-body")))
                .into_any_element();
        };
        if node.files.is_empty() {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(EmptyState::new(t!("browse-folder-empty")).body(t!(
                    "browse-folder-empty-body",
                    user = user,
                    folder = node.name.clone()
                )))
                .into_any_element();
        }
        if locked_dir {
            let u = user.clone();
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    EmptyState::new(t!("browse-locked"))
                        .icon(Icon::Lock, false)
                        .body(t!(
                            "browse-locked-body",
                            user = user.clone(),
                            n = node.files.len() as i64
                        ))
                        .action(
                            Button::new("ask-access", t!("browse-ask-access"))
                                .primary()
                                .icon(Icon::Chat)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.act(Act::Message(u.clone()), window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        let files_scroll = tb.files_scroll.clone();
        let n = node.files.len();
        let size: u64 = node.files.iter().map(|&i| tb.files[i].0.size).sum();
        let path = dir.unwrap_or_default().replace('\\', " / ");
        let cols = if self.browse.narrow {
            vec![
                Column::fixed("", 24.0),
                Column::fill(t!("col-file"), 1.0).sorted(),
                Column::fixed(t!("col-size"), 72.0).right(),
                Column::fixed("", 72.0),
            ]
        } else {
            vec![
                Column::fixed("", 24.0),
                Column::fill(t!("col-file"), 1.0).sorted(),
                Column::fixed(t!("col-type"), 60.0),
                Column::fixed(t!("col-quality"), 70.0).right(),
                Column::fixed(t!("col-length"), 60.0).right(),
                Column::fixed(t!("col-size"), 72.0).right(),
                Column::fixed("", 72.0),
            ]
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(header_row(&cols, t))
            .child(
                uniform_list(
                    "bfiles",
                    n,
                    cx.processor(|app, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|ix| {
                                div()
                                    .w_full()
                                    .child(app.browse_file_row(ix, cx))
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&files_scroll)
                .flex_1()
                .min_h_0(),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(28.0))
                    .px(px(12.0))
                    .border_t_1()
                    .border_color(t.border)
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(div().flex_1().min_w_0().truncate().child(path))
                    .child(t!(
                        "browse-count",
                        n = fmt::count(n as u64),
                        size = fmt::bytes(size)
                    )),
            )
            .into_any_element()
    }

    fn browse_file_row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let Some(tb) = self.browse.current() else {
            return div().into_any_element();
        };
        let files = tb.dir_files();
        let Some(&fi) = files.get(ix) else {
            return div().into_any_element();
        };
        let Some((file, _)) = tb.files.get(fi) else {
            return div().into_any_element();
        };
        let narrow = self.browse.narrow;
        let cols = if narrow {
            vec![
                Column::fixed("", 24.0),
                Column::fill("", 1.0),
                Column::fixed("", 72.0).right(),
                Column::fixed("", 72.0),
            ]
        } else {
            vec![
                Column::fixed("", 24.0),
                Column::fill("", 1.0),
                Column::fixed("", 60.0),
                Column::fixed("", 70.0).right(),
                Column::fixed("", 60.0).right(),
                Column::fixed("", 72.0).right(),
                Column::fixed("", 72.0),
            ]
        };
        let ext = fmt::extension(&file.path);
        let kind = match ext.as_str() {
            "FLAC" | "MP3" | "OGG" | "OPUS" | "M4A" | "AAC" | "WAV" | "WV" | "APE" | "MPC"
            | "AIFF" | "ALAC" => Icon::MusicNote,
            "JPG" | "JPEG" | "PNG" | "GIF" | "WEBP" | "BMP" => Icon::Image,
            _ => Icon::File,
        };
        let quality = fmt::spec(file.bit_depth, file.sample_rate)
            .or_else(|| file.bitrate.map(|b| b.to_string()))
            .unwrap_or_else(|| "—".to_owned());
        let selected = tb.selected_file == Some(fi);
        let user = tb.user.clone();
        let one = vec![(user.clone(), file.path.clone(), file.size)];
        let dbl = one.clone();
        let menu = one.clone();
        let play = one.clone();
        let link = fmt::slsk_link(&user, &file.path);
        let mut cells: Vec<AnyElement> = vec![
            icon(kind, 14.0, t.meta).into_any_element(),
            div()
                .text_color(t.fg)
                .truncate()
                .child(fmt::file_name(&file.path).to_owned())
                .into_any_element(),
            div()
                .text_size(px(size::XS))
                .text_color(t.muted)
                .child(ext)
                .into_any_element(),
            div()
                .num()
                .text_color(t.fg_2)
                .child(quality)
                .into_any_element(),
            div()
                .num()
                .child(file.duration.map_or_else(|| "—".to_owned(), fmt::duration))
                .into_any_element(),
            div().num().child(fmt::bytes(file.size)).into_any_element(),
            div()
                .flex()
                .justify_end()
                .gap(px(2.0))
                .w_full()
                .child(
                    IconButton::new(("bplay", ix), Icon::Play)
                        .small()
                        .tooltip(t!("search-play-tip"))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.act(Act::Play(play.clone()), window, cx)
                        })),
                )
                .child(
                    IconButton::new(("bdl", ix), Icon::Download)
                        .small()
                        .tooltip(t!("search-download-tip"))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.act(Act::Download(one.clone()), window, cx);
                        })),
                )
                .into_any_element(),
        ];
        if narrow {
            cells.drain(2..5);
        }
        body_row(&cols, cells, &t)
            .id(("bfile", ix))
            .when(selected, |el| {
                el.bg(t.accent_tint).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(2.0))
                        .bg(t.accent),
                )
            })
            .when(!selected, |el| el.hover(|s| s.bg(t.surface_2)))
            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, window, cx| {
                if let Some(tb) = app.browse.current_mut() {
                    tb.selected_file = Some(fi);
                }
                if ev.click_count() >= 2 {
                    app.act(Act::Download(dbl.clone()), window, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    let entries = vec![
                        MenuEntry::new(
                            Icon::Download,
                            t!("menu-download-file"),
                            Act::Download(menu.clone()),
                        ),
                        MenuEntry::new(Icon::Play, t!("menu-play"), Act::Play(menu.clone())),
                        MenuEntry::new(Icon::Link, t!("menu-copy-link"), Act::Copy(link.clone())),
                    ];
                    app.open_menu(ev.position, entries, cx);
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, locked: bool) -> (SharedFile, bool) {
        (
            SharedFile {
                path: path.into(),
                size: 10,
                bitrate: None,
                duration: None,
                sample_rate: None,
                bit_depth: None,
            },
            locked,
        )
    }

    #[test]
    fn listing_becomes_a_tree_with_counts() {
        let files = vec![
            file("Music\\Rock\\a.mp3", false),
            file("Music\\Rock\\b.mp3", false),
            file("Music\\Folk\\c.mp3", false),
            file("Private\\d.mp3", true),
        ];
        let (nodes, roots) = build_tree(&files);
        assert_eq!(
            roots.iter().map(String::as_str).collect::<Vec<_>>(),
            ["Music", "Private"]
        );
        assert_eq!(nodes["Music"].total, 3);
        assert_eq!(nodes["Music"].children.len(), 2);
        assert_eq!(nodes["Music\\Rock"].files, [0, 1]);
        assert_eq!(nodes["Private"].locked, 1);
    }

    fn goal(path: &str, folder: bool) -> Goal {
        Goal {
            path: path.into(),
            folder,
        }
    }

    #[test]
    fn a_link_finds_its_file_or_folder() {
        let files = vec![
            file("@@x\\Music\\Rock\\a.mp3", false),
            file("@@x\\Music\\Rock\\Rock", false),
            file("@@x\\Music\\Folk\\Song.flac", false),
        ];
        let (nodes, _) = build_tree(&files);
        let found = |path, folder| locate(&files, &nodes, &goal(path, folder));
        // A file is picked with its folder.
        assert_eq!(
            found("@@x\\Music\\Folk\\Song.flac", false),
            Some(("@@x\\Music\\Folk".into(), Some(2)))
        );
        // Any case finds it; the exact spelling wins.
        assert_eq!(
            found("@@x\\music\\folk\\SONG.FLAC", false),
            Some(("@@x\\Music\\Folk".into(), Some(2)))
        );
        // A folder, with or without the link saying so.
        assert_eq!(
            found("@@x\\Music\\Rock", false),
            Some(("@@x\\Music\\Rock".into(), None))
        );
        assert_eq!(
            found("@@x\\Music\\Rock", true),
            Some(("@@x\\Music\\Rock".into(), None))
        );
        // What the link says is a folder is not looked up as a file.
        assert_eq!(found("@@x\\Music\\Rock\\Rock", true), None);
        assert_eq!(found("@@x\\Music\\Jazz", false), None);
        assert_eq!(found("@@x\\Music\\Rock\\a.mp3\\more", false), None);
    }
}
