// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Search: tabs, a filter panel, and results grouped by user and folder.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;
use web_time::Instant;

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ListAlignment, ListState, MouseButton,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, list,
};
use orf_api::{SearchResponse, SharedFile};

use super::common::{tab, tab_close};
use crate::app::{Act, MenuEntry, OrfApp, Screen};
use crate::fmt;
use crate::model::Command;
use crate::t;
use crate::theme::{ThemeExt as _, metric, size};
use crate::widgets::{
    Badge, Banner, Button, Check, Cover, EmptyState, Icon, IconButton, InputField, Range,
    Segmented, Skeleton, Spinner, StringTone, Switch, TextExt, TextField, Tone, caps, icon, kbd,
    option_row, string,
};

const SEARCH_WINDOW_SECS: f32 = 25.0;
const GROUP_CAP: usize = 5000;
const PREVIEW_FIRST: usize = 6;
const PREVIEW_REST: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GroupMode {
    Folder,
    Flat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    Best,
    Speed,
    Files,
    Size,
    Name,
}

impl SortMode {
    const ALL: [Self; 5] = [Self::Best, Self::Speed, Self::Files, Self::Size, Self::Name];

    fn label(self) -> String {
        match self {
            Self::Best => t!("search-sort-best"),
            Self::Speed => t!("search-sort-speed"),
            Self::Files => t!("search-sort-files"),
            Self::Size => t!("search-sort-size"),
            Self::Name => t!("search-sort-name"),
        }
    }
}

/// The classes the Format facet counts.
const CLASSES: [(&str, &[&str], bool); 7] = [
    ("FLAC", &["FLAC"], true),
    ("MP3", &["MP3"], false),
    ("OGG / Opus", &["OGG", "OPUS"], false),
    ("MPC · APE · WV", &["MPC", "APE", "WV"], true),
    ("AAC / M4A", &["AAC", "M4A", "MP4"], false),
    ("WAV / AIFF / ALAC", &["WAV", "AIFF", "AIF", "ALAC"], true),
    ("Other", &[], false),
];

fn class_of(ext: &str) -> usize {
    CLASSES
        .iter()
        .position(|(_, exts, _)| exts.contains(&ext))
        .unwrap_or(CLASSES.len() - 1)
}

/// What the filter panel holds. Ranges are fractions of their scale; the ends mean "no limit".
#[derive(Clone)]
pub struct Filters {
    pub free_only: bool,
    pub trusted_first: bool,
    pub classes_off: BTreeSet<usize>,
    pub bitrate: (f32, f32),
    pub size: (f32, f32),
    pub length: (f32, f32),
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            free_only: false,
            trusted_first: false,
            classes_off: BTreeSet::new(),
            bitrate: (0.0, 1.0),
            size: (0.0, 1.0),
            length: (0.0, 1.0),
        }
    }
}

const BITRATE_MAX: f32 = 320.0;
const SIZE_MAX: f32 = 200_000_000.0;
const LENGTH_MAX: f32 = 1200.0;

impl Filters {
    fn bitrate_bounds(&self) -> (u32, Option<u32>) {
        let lo = (self.bitrate.0 * BITRATE_MAX / 32.0).round() as u32 * 32;
        let hi = (self.bitrate.1 < 1.0)
            .then(|| (self.bitrate.1 * BITRATE_MAX / 32.0).round() as u32 * 32);
        (lo, hi)
    }

    fn size_bounds(&self) -> (u64, Option<u64>) {
        let lo = (self.size.0 * SIZE_MAX / 1_000_000.0).round() as u64 * 1_000_000;
        let hi = (self.size.1 < 1.0)
            .then(|| (self.size.1 * SIZE_MAX / 1_000_000.0).round() as u64 * 1_000_000);
        (lo, hi)
    }

    fn length_bounds(&self) -> (u32, Option<u32>) {
        let lo = (self.length.0 * LENGTH_MAX / 10.0).round() as u32 * 10;
        let hi =
            (self.length.1 < 1.0).then(|| (self.length.1 * LENGTH_MAX / 10.0).round() as u32 * 10);
        (lo, hi)
    }

    /// How many filters differ from the defaults.
    fn active(&self, include: &str, exclude: &str) -> usize {
        usize::from(self.free_only)
            + usize::from(!self.classes_off.is_empty())
            + usize::from(self.bitrate != (0.0, 1.0))
            + usize::from(self.size != (0.0, 1.0))
            + usize::from(self.length != (0.0, 1.0))
            + usize::from(!include.trim().is_empty())
            + usize::from(!exclude.trim().is_empty())
    }
}

fn words(text: &str) -> Vec<String> {
    text.split([',', ' '])
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// A folder of one peer's results.
pub struct Group {
    pub resp: usize,
    pub user: String,
    pub folder: String,
    /// Indices into the response's `files`, in name order.
    pub files: Vec<usize>,
    pub title: String,
    pub sub: String,
    pub class: usize,
    pub spec: String,
    pub tone: Tone,
    pub free_slot: bool,
    pub speed: u32,
    pub total_size: u64,
    pub trusted: bool,
    score: f64,
}

#[derive(Clone, Copy)]
pub enum Row {
    Header(usize),
    File(usize, usize),
    More(usize),
    /// A file of the flat list: (group, file).
    Flat(usize, usize),
}

#[derive(Default)]
pub struct View {
    pub groups: Vec<Group>,
    pub rows: Vec<Row>,
    pub folders: usize,
    pub files: usize,
    pub users: usize,
    pub capped: bool,
    pub class_counts: [usize; CLASSES.len()],
}

pub struct SearchTab {
    pub id: Option<u32>,
    pub pending: bool,
    pub query: String,
    pub responses: Vec<SearchResponse>,
    pub running: bool,
    pub interrupted: bool,
    pub started: Instant,
    pub filters: Filters,
    pub group_mode: GroupMode,
    pub sort: SortMode,
    pub include: InputField,
    pub exclude: InputField,
    pub expanded: HashSet<(usize, String)>,
    pub selected: Option<(usize, String)>,
    /// On a phone: the filters sheet is open.
    pub filters_open: bool,
    pub view: View,
    pub list: ListState,
    dirty: bool,
    computed: Instant,
    seen_text: (String, String),
}

impl SearchTab {
    fn new(cx: &mut gpui::App) -> Self {
        Self {
            id: None,
            pending: false,
            query: String::new(),
            responses: Vec::new(),
            running: false,
            interrupted: false,
            started: Instant::now(),
            filters: Filters::default(),
            group_mode: GroupMode::Folder,
            sort: SortMode::Best,
            include: InputField::new(cx),
            exclude: InputField::new(cx),
            expanded: HashSet::new(),
            selected: None,
            filters_open: false,
            view: View::default(),
            list: ListState::new(0, ListAlignment::Top, px(600.0)),
            dirty: false,
            computed: Instant::now(),
            seen_text: (String::new(), String::new()),
        }
    }

    fn file_count(&self) -> usize {
        self.responses.iter().map(|r| r.files.len()).sum()
    }

    fn reset_results(&mut self) {
        self.responses.clear();
        self.view = View::default();
        self.expanded.clear();
        self.selected = None;
        self.interrupted = false;
        self.dirty = true;
    }

    /// Rebuilds the groups and rows from the responses and the filters.
    fn compute(&mut self, trusted: &HashSet<String>, include: &str, exclude: &str) {
        self.dirty = false;
        self.computed = Instant::now();
        let include = words(include);
        let exclude = words(exclude);
        let f = &self.filters;
        let (br_lo, br_hi) = f.bitrate_bounds();
        let (sz_lo, sz_hi) = f.size_bounds();
        let (ln_lo, ln_hi) = f.length_bounds();
        let mut view = View::default();
        let mut by_folder: HashMap<(usize, &str), Vec<usize>> = HashMap::new();
        let mut users: HashSet<&str> = HashSet::new();
        for (ri, resp) in self.responses.iter().enumerate() {
            for (fi, file) in resp.files.iter().enumerate() {
                let ext = fmt::extension(&file.path);
                let class = class_of(&ext);
                if let Some(count) = view.class_counts.get_mut(class) {
                    *count += 1;
                }
                if f.classes_off.contains(&class) {
                    continue;
                }
                if f.free_only && !resp.free_slot {
                    continue;
                }
                let lossless = CLASSES.get(class).is_some_and(|c| c.2);
                if !lossless
                    && let Some(rate) = file.bitrate
                    && (rate < br_lo || br_hi.is_some_and(|hi| rate > hi))
                {
                    continue;
                }
                if lossless && br_hi.is_some() {
                    continue;
                }
                if file.size < sz_lo || sz_hi.is_some_and(|hi| file.size > hi) {
                    continue;
                }
                if let Some(len) = file.duration
                    && (len < ln_lo || ln_hi.is_some_and(|hi| len > hi))
                {
                    continue;
                }
                if !include.is_empty() || !exclude.is_empty() {
                    let path = file.path.to_lowercase();
                    if include.iter().any(|w| !path.contains(w))
                        || exclude.iter().any(|w| path.contains(w))
                    {
                        continue;
                    }
                }
                users.insert(&resp.user);
                view.files += 1;
                by_folder
                    .entry((ri, fmt::folder(&file.path)))
                    .or_default()
                    .push(fi);
            }
        }
        view.users = users.len();
        let mut groups: Vec<Group> = by_folder
            .into_iter()
            .map(|((ri, folder), mut files)| {
                let resp = &self.responses[ri];
                files.sort_by_cached_key(|&fi| resp.files[fi].path.to_lowercase());
                make_group(ri, resp, folder, files, trusted)
            })
            .collect();
        view.folders = groups.len();
        match self.sort {
            SortMode::Best => groups.sort_by(|a, b| {
                let ka = if f.trusted_first && a.trusted {
                    a.score + 1e6
                } else {
                    a.score
                };
                let kb = if f.trusted_first && b.trusted {
                    b.score + 1e6
                } else {
                    b.score
                };
                kb.total_cmp(&ka).then_with(|| a.folder.cmp(&b.folder))
            }),
            SortMode::Speed => {
                groups.sort_by(|a, b| b.speed.cmp(&a.speed).then_with(|| a.folder.cmp(&b.folder)))
            }
            SortMode::Files => groups.sort_by(|a, b| {
                b.files
                    .len()
                    .cmp(&a.files.len())
                    .then_with(|| a.folder.cmp(&b.folder))
            }),
            SortMode::Size => groups.sort_by(|a, b| {
                b.total_size
                    .cmp(&a.total_size)
                    .then_with(|| a.folder.cmp(&b.folder))
            }),
            SortMode::Name => {
                groups.sort_by_cached_key(|g| (g.title.to_lowercase(), g.user.clone()))
            }
        }
        if groups.len() > GROUP_CAP {
            groups.truncate(GROUP_CAP);
            view.capped = true;
        }
        for (gi, group) in groups.iter().enumerate() {
            match self.group_mode {
                GroupMode::Folder => {
                    view.rows.push(Row::Header(gi));
                    let preview = if gi == 0 { PREVIEW_FIRST } else { PREVIEW_REST };
                    let open = self.expanded.contains(&(group.resp, group.folder.clone()));
                    let shown = if open {
                        group.files.len()
                    } else {
                        preview.min(group.files.len())
                    };
                    for fi in 0..shown {
                        view.rows.push(Row::File(gi, fi));
                    }
                    if group.files.len() > preview {
                        view.rows.push(Row::More(gi));
                    }
                }
                GroupMode::Flat => {
                    for fi in 0..group.files.len() {
                        view.rows.push(Row::Flat(gi, fi));
                    }
                }
            }
        }
        view.groups = groups;
        super::common::reset_keep(&self.list, view.rows.len());
        self.view = view;
    }
}

fn make_group(
    ri: usize,
    resp: &SearchResponse,
    folder: &str,
    files: Vec<usize>,
    trusted: &HashSet<String>,
) -> Group {
    let first: Option<&SharedFile> = files.first().and_then(|&fi| resp.files.get(fi));
    let mut counts = [0_usize; CLASSES.len()];
    let mut total_size = 0;
    for &fi in &files {
        if let Some(file) = resp.files.get(fi) {
            total_size += file.size;
            if let Some(c) = counts.get_mut(class_of(&fmt::extension(&file.path))) {
                *c += 1;
            }
        }
    }
    let class = counts
        .iter()
        .enumerate()
        .max_by_key(|(_, n)| **n)
        .map_or(0, |(i, _)| i);
    let lossless = CLASSES.get(class).is_some_and(|c| c.2);
    let spec = match first {
        Some(file) if lossless => {
            let rate = file.sample_rate.map(|hz| {
                let khz = f64::from(hz) / 1000.0;
                if (khz - khz.round()).abs() < 0.001 {
                    format!("{khz:.0} kHz")
                } else {
                    format!("{khz:.1} kHz")
                }
            });
            [file.bit_depth.map(|b| format!("{b}-bit")), rate]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
        }
        Some(file) => file
            .bitrate
            .map(|b| format!("{b} kbps"))
            .unwrap_or_default(),
        None => String::new(),
    };
    let low = !lossless && first.and_then(|f| f.bitrate).is_some_and(|b| b < 192);
    let tone = if lossless {
        Tone::Lossless
    } else if low {
        Tone::Low
    } else {
        Tone::Neutral
    };
    let (title, sub) = describe_folder(folder);
    let mut score = 0.0;
    if resp.free_slot {
        score += 1000.0;
    }
    if lossless {
        score += 400.0;
    }
    score += f64::from(resp.upload_speed.min(50_000_000)) / 1_000_000.0 * 4.0;
    score += files.len().min(30) as f64;
    Group {
        resp: ri,
        user: resp.user.clone(),
        folder: folder.to_owned(),
        files,
        title,
        sub,
        class,
        spec,
        tone,
        free_slot: resp.free_slot,
        speed: resp.upload_speed,
        total_size,
        trusted: trusted.contains(&resp.user),
        score,
    }
}

/// Words that name an audio format: the badge beside the title already says which one it is.
const FORMAT_WORDS: [&str; 12] = [
    "FLAC", "MP3", "OGG", "WAV", "ALAC", "APE", "AAC", "M4A", "OPUS", "WV", "WMA", "AIFF",
];

/// `title` without the words that only repeat the format (`Album - FLAC`, `Album FLAC 24-96`
/// keeps its numbers) and the dashes they leave behind.
fn without_formats(title: &str) -> String {
    let words: Vec<&str> = title
        .split_whitespace()
        .filter(|word| {
            let bare = word.trim_matches(|c: char| !c.is_alphanumeric());
            !FORMAT_WORDS.iter().any(|f| f.eq_ignore_ascii_case(bare))
        })
        .collect();
    let dash = |word: &&str| {
        word.chars()
            .all(|c| matches!(c, '-' | '–' | '—' | '_' | '|'))
    };
    let start = words.iter().position(|w| !dash(w)).unwrap_or(words.len());
    let end = words
        .iter()
        .rposition(|w| !dash(w))
        .map_or(start, |i| i + 1);
    words[start..end].join(" ")
}

/// A folder path as a title and "artist · year": `Music\Tortoise\1994 - Tortoise [FLAC]`.
pub(crate) fn describe_folder(folder: &str) -> (String, String) {
    let name = fmt::folder_name(folder);
    let parent = fmt::folder_name(fmt::folder(folder));
    let year = name
        .split(|c: char| !c.is_ascii_digit())
        .find(|part| part.len() == 4 && (part.starts_with("19") || part.starts_with("20")))
        .map(str::to_owned);
    let mut title = name.to_owned();
    // Drop "[FLAC]", "(1994)" and a leading "1994 - ".
    for (open, close) in [('[', ']'), ('(', ')')] {
        while let (Some(a), Some(b)) = (title.find(open), title.find(close)) {
            if a < b {
                title.replace_range(a..=b, "");
            } else {
                break;
            }
        }
    }
    let title = without_formats(&title);
    let trimmed = title.trim();
    let title = match (&year, trimmed.split_once(" - ")) {
        (Some(y), Some((head, rest))) if head.trim() == y => rest.trim().to_owned(),
        _ => trimmed.to_owned(),
    };
    let title = if title.is_empty() {
        name.to_owned()
    } else {
        title
    };
    let artist = if parent == name {
        String::new()
    } else {
        parent.to_owned()
    };
    let sub = [Some(artist).filter(|a| !a.is_empty()), year]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    (title, sub)
}

pub struct SearchScreen {
    pub tabs: Vec<SearchTab>,
    pub active: usize,
    pub query: InputField,
    pub recent: Vec<String>,
}

impl SearchScreen {
    /// Measures the rows again, after the scale changed.
    pub fn remeasure(&mut self) {
        for tab in &self.tabs {
            super::common::reset_keep(&tab.list, tab.view.rows.len());
        }
    }

    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            tabs: vec![SearchTab::new(cx)],
            active: 0,
            query: InputField::new(cx),
            recent: Vec::new(),
        }
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.iter().filter(|t| !t.query.is_empty()).count()
    }

    pub fn focus_query(&self, window: &mut Window, cx: &mut gpui::App) {
        self.query.focus(window, cx);
    }

    fn tab(&self) -> &SearchTab {
        &self.tabs[self.active.min(self.tabs.len() - 1)]
    }

    fn tab_mut(&mut self) -> &mut SearchTab {
        let ix = self.active.min(self.tabs.len() - 1);
        &mut self.tabs[ix]
    }

    pub fn on_started(&mut self, id: u32, query: &str, cx: &mut gpui::App) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.pending && t.query == query) {
            tab.pending = false;
            tab.id = Some(id);
            tab.started = Instant::now();
            tab.running = true;
            return;
        }
        // A search nobody here typed is a round of the wishlist: its answers go to the tab of
        // that query, or to one of their own that is not switched to.
        let at = match self
            .tabs
            .iter()
            .position(|t| t.query == query && !t.running && !t.pending)
        {
            Some(at) => at,
            None => {
                let mut tab = SearchTab::new(cx);
                tab.query = query.to_owned();
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
        let tab = &mut self.tabs[at];
        tab.responses.clear();
        tab.id = Some(id);
        tab.started = Instant::now();
        tab.running = true;
        tab.interrupted = false;
        tab.dirty = true;
    }

    pub fn on_response(&mut self, id: u32, response: SearchResponse) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == Some(id)) {
            tab.responses.push(response);
            tab.dirty = true;
        }
    }

    pub fn on_finished(&mut self, id: u32, _responses: usize) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == Some(id)) {
            tab.running = false;
            tab.dirty = true;
        }
    }

    /// The session dropped: searches still listening are cut short.
    pub fn on_offline(&mut self) {
        for tab in self.tabs.iter_mut().filter(|t| t.running || t.pending) {
            tab.running = false;
            tab.pending = false;
            tab.interrupted = true;
        }
    }

    /// Whether anything is still arriving (the screen redraws on a timer meanwhile).
    pub fn busy(&self) -> bool {
        self.tabs.iter().any(|t| t.running || t.dirty)
    }

    /// Shows the active tab's query in the box.
    pub fn sync_query(&self, cx: &mut gpui::App) {
        self.query.set_text(&self.tab().query, cx);
    }

    /// Selects tab `at` and shows its query in the box.
    pub fn select(&mut self, at: usize, cx: &mut gpui::App) {
        self.active = at;
        self.sync_query(cx);
    }

    /// Closes tab `at`, keeping the active tab selected; the last tab is emptied instead.
    pub fn close_tab(
        &mut self,
        at: usize,
        backend: &std::sync::Arc<dyn crate::backend::Backend>,
        cx: &mut gpui::App,
    ) {
        if self.tabs.len() == 1 {
            let tab = &mut self.tabs[0];
            if let Some(id) = tab.id.take() {
                backend.send(Command::StopSearch { id });
            }
            tab.query.clear();
            tab.running = false;
            tab.reset_results();
        } else if at < self.tabs.len() {
            let tab = self.tabs.remove(at);
            if let Some(id) = tab.id {
                backend.send(Command::StopSearch { id });
            }
            self.active =
                super::common::active_after_remove(Some(self.active), at, self.tabs.len())
                    .unwrap_or(0);
        }
        self.sync_query(cx);
    }

    pub fn next_tab(&mut self, cx: &mut gpui::App) {
        self.select((self.active + 1) % self.tabs.len(), cx);
    }
}

impl OrfApp {
    /// Starts `query` in the active tab, or in a new one when that tab holds a search already
    /// and `new_tab` is set.
    pub(crate) fn start_search(
        &mut self,
        query: &str,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = query.trim().to_owned();
        if query.is_empty() {
            return;
        }
        if !self.conn.is_online() {
            self.toast(Icon::WifiOff, t!("search-offline-toast"), cx);
            self.go(Screen::Search, cx);
            return;
        }
        self.go(Screen::Search, cx);
        if new_tab && !self.search.tab().query.is_empty() {
            let tab = SearchTab::new(cx);
            self.search.tabs.push(tab);
            self.search.active = self.search.tabs.len() - 1;
        }
        let backend = self.backend.clone();
        let tab = self.search.tab_mut();
        if let Some(id) = tab.id.take() {
            backend.send(Command::StopSearch { id });
        }
        tab.reset_results();
        tab.query = query.clone();
        tab.pending = true;
        tab.running = false;
        tab.started = Instant::now();
        self.search.query.set_text(&query, cx);
        self.search.recent.retain(|q| *q != query);
        self.search.recent.insert(0, query.clone());
        self.search.recent.truncate(8);
        self.prefs.recent_searches = self.search.recent.clone();
        self.prefs.save();
        self.send(Command::Search { query });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn submit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.search.query.text(cx);
        self.start_search(&text, false, window, cx);
    }

    pub(crate) fn render_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        // Recompute when results or filters changed, at most four times a second while open.
        let include = self.search.tab().include.text(cx);
        let exclude = self.search.tab().exclude.text(cx);
        let trusted: HashSet<String> = self
            .buddies
            .iter()
            .filter(|b| b.trusted)
            .map(|b| b.name.clone())
            .collect();
        {
            let tab = self.search.tab_mut();
            let text_changed = tab.seen_text.0 != include || tab.seen_text.1 != exclude;
            let due =
                tab.dirty && (!tab.running || tab.computed.elapsed() > Duration::from_millis(250));
            if text_changed || due {
                tab.seen_text = (include.clone(), exclude.clone());
                tab.compute(&trusted, &include, &exclude);
            }
        }
        let phone = crate::app::is_phone(window);
        let tab = self.search.tab();
        let has_query = !tab.query.is_empty();
        let sheet = phone && tab.filters_open && has_query;
        let online = self.conn.is_online();
        let running = tab.running || tab.pending;

        let mut root = super::super::app::screen_root();
        if sheet {
            return root
                .child(self.search_facets(true, cx).into_any_element())
                .into_any_element();
        }
        root = root
            .child(self.search_tabs(cx))
            .child(self.search_toolbar(window, cx));
        // Banners.
        let tab = self.search.tab();
        if running && has_query {
            let left = (SEARCH_WINDOW_SECS - tab.started.elapsed().as_secs_f32()).max(0.0);
            let fraction = 1.0 - left / SEARCH_WINDOW_SECS;
            let mut banner = Banner::new(Tone::Remote, Icon::Clock).child(
                div()
                    .child(
                        div()
                            .strong()
                            .text_color(t.fg)
                            .child(t!("search-searching"))
                            .into_any_element(),
                    )
                    .child(format!(" {}", t!("search-searching-body"))),
            );
            if !phone {
                banner = banner.action(div().flex_1()).action(
                    div()
                        .num()
                        .text_color(t.meta)
                        .child(t!("search-left", secs = left.ceil() as i64)),
                );
            }
            root = root.child(
                banner
                    .action(
                        div()
                            .flex_none()
                            .w(px(if phone { 48.0 } else { 120.0 }))
                            .child(string(fraction, StringTone::Remote, false, &t)),
                    )
                    .action(
                        Button::new("stop-search", t!("search-stop"))
                            .small()
                            .on_click(cx.listener(|app, _, _, cx| {
                                let backend = app.backend.clone();
                                let tab = app.search.tab_mut();
                                if let Some(id) = tab.id {
                                    backend.send(Command::StopSearch { id });
                                }
                                tab.running = false;
                                tab.pending = false;
                                tab.dirty = true;
                                cx.notify();
                            })),
                    ),
            );
        } else if tab.interrupted && has_query {
            root = root.child(
                Banner::new(Tone::Bad, Icon::Alert)
                    .child(
                        div()
                            .child(
                                div()
                                    .strong()
                                    .text_color(t.fg)
                                    .child(t!("search-interrupted"))
                                    .into_any_element(),
                            )
                            .child(format!(
                                " {}",
                                t!("search-interrupted-body", users = tab.view.users as i64)
                            )),
                    )
                    .action(div().flex_1())
                    .action(
                        Button::new("retry-search", t!("search-retry"))
                            .small()
                            .on_click(cx.listener(|app, _, window, cx| {
                                let q = app.search.tab().query.clone();
                                app.start_search(&q, false, window, cx);
                            })),
                    )
                    .action(
                        Button::new("dismiss-interrupted", t!("dismiss"))
                            .small()
                            .ghost()
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.search.tab_mut().interrupted = false;
                                cx.notify();
                            })),
                    ),
            );
        } else if !online && has_query {
            root = root.child(
                Banner::new(Tone::Bad, Icon::WifiOff)
                    .child(
                        div()
                            .child(
                                div()
                                    .strong()
                                    .text_color(t.fg)
                                    .child(t!("search-offline"))
                                    .into_any_element(),
                            )
                            .child(format!(" {}", t!("search-offline-body"))),
                    )
                    .action(div().flex_1())
                    .action(
                        Button::new("reconnect-now", t!("search-reconnect"))
                            .small()
                            .on_click(cx.listener(|app, _, _, _| app.send(Command::Connect))),
                    ),
            );
        }

        let rows_empty = self.search.tab().view.rows.is_empty();
        let body: AnyElement = if !has_query {
            self.search_empty(cx)
        } else {
            let facets = (!phone).then(|| self.search_facets(false, cx).into_any_element());
            let results = if rows_empty && !running {
                self.search_no_results(cx)
            } else if rows_empty {
                self.search_skeletons(cx)
            } else {
                self.search_table(phone, cx)
            };
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .children(facets)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(results)
                        .child(self.search_footer(cx)),
                )
                .into_any_element()
        };
        root.child(body).into_any_element()
    }

    fn search_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let active = self.search.active.min(self.search.tabs.len() - 1);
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
        for (i, tb) in self.search.tabs.iter().enumerate() {
            let label = if tb.query.is_empty() {
                t!("search-new")
            } else {
                tb.query.clone()
            };
            let count = (!tb.query.is_empty()).then(|| fmt::count(tb.file_count() as u64));
            bar = bar.child(
                tab(("stab", i), i == active, &t)
                    .child(icon(
                        Icon::Search,
                        14.0,
                        if i == active { t.fg } else { t.meta },
                    ))
                    .child(div().max_w(px(150.0)).truncate().child(label))
                    .when_some(count, |el, n| {
                        el.child(
                            div()
                                .text_size(px(size::XS))
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(t.meta)
                                .child(n),
                        )
                    })
                    .child(tab_close(("stab-x", i), &t).on_click(cx.listener(
                        move |app, _, _, cx| {
                            app.search.close_tab(i, &app.backend, cx);
                            cx.stop_propagation();
                            cx.notify();
                        },
                    )))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.search.select(i, cx);
                        cx.notify();
                    })),
            );
        }
        bar.child(
            tab("stab-new", false, &t)
                .child(icon(Icon::Plus, 14.0, t.muted))
                .on_click(cx.listener(|app, _, window, cx| {
                    let tab = SearchTab::new(cx);
                    app.search.tabs.push(tab);
                    app.search.active = app.search.tabs.len() - 1;
                    app.search.query.clear(cx);
                    app.search.query.focus(window, cx);
                    cx.notify();
                })),
        )
    }

    fn search_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let tab = self.search.tab();
        let running = tab.running || tab.pending;
        let has_text = !self.search.query.is_empty(cx);
        let mode = tab.group_mode;
        let phone = crate::app::is_phone(window);
        let filters_active = {
            let (inc, exc) = (
                self.search.tab().include.text(cx),
                self.search.tab().exclude.text(cx),
            );
            self.search.tab().filters.active(&inc, &exc)
        };
        let submit = crate::app::act_on(cx, |app, window, cx| app.submit_search(window, cx));
        let submit_btn = crate::app::act_on(cx, |app, window, cx| app.submit_search(window, cx));
        super::common::toolbar(&t)
            .child(
                div()
                    .flex_1()
                    // Wide enough for the placeholder and the key hint: a narrower window moves
                    // the buttons to the next line instead of squeezing the box.
                    .min_w(px(if phone { 280.0 } else { 340.0 }))
                    .child(
                        TextField::new(&self.search.query)
                            .large()
                            .leading(Icon::Search)
                            .placeholder(t!("search-placeholder"))
                            .key_hint(if has_text { "Esc" } else { "Ctrl F" })
                            .on_submit(submit),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(metric::CONTROL))
                    .px(px(10.0))
                    .border_1()
                    .border_color(t.border)
                    .rounded(px(metric::RADIUS_SM))
                    .bg(t.surface)
                    .text_size(px(size::SM))
                    .text_color(t.fg_2)
                    .child(icon(Icon::Globe, 14.0, t.meta))
                    .child(t!("search-global")),
            )
            .child(
                div().child(
                    Button::new(
                        "search-go",
                        if running {
                            t!("search-searching-short")
                        } else {
                            t!("search-go")
                        },
                    )
                    .primary()
                    .on_click(move |_, window, cx| submit_btn(window, cx)),
                ),
            )
            .when(running, |el| {
                el.child(Spinner::new("search-spin", 14.0, t.accent))
            })
            .when(phone && !self.search.tab().query.is_empty(), |el| {
                el.child(
                    div()
                        .id("filters-open")
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .h(px(metric::CONTROL))
                        .px(px(10.0))
                        .border_1()
                        .border_color(t.border)
                        .rounded(px(metric::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(size::SM))
                        .medium()
                        .text_color(t.fg_2)
                        .child(icon(Icon::Filter, 14.0, t.muted))
                        .child(if filters_active > 0 {
                            t!("search-filters-n", n = filters_active as i64)
                        } else {
                            t!("search-filters")
                        })
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.search.tab_mut().filters_open = true;
                            cx.notify();
                        })),
                )
            })
            .when(!phone, |el| {
                el.child(
                    Segmented::new("group-by", usize::from(mode == GroupMode::Flat))
                        .item(t!("search-group-folder"), None)
                        .item(t!("search-group-flat"), None)
                        .on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
                            app.search.tab_mut().group_mode = if i == 0 {
                                GroupMode::Folder
                            } else {
                                GroupMode::Flat
                            };
                            app.search.tab_mut().dirty = true;
                            cx.notify();
                        })),
                )
            })
            .when(!phone, |el| {
                el.child(
                    div()
                        .id("sort")
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .h(px(metric::CONTROL))
                        .px(px(10.0))
                        .border_1()
                        .border_color(t.border)
                        .rounded(px(metric::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(size::SM))
                        .medium()
                        .text_color(t.muted)
                        .hover(|s| s.bg(t.surface_2).text_color(t.fg))
                        .child(icon(Icon::Sort, 14.0, t.muted))
                        .child(self.search.tab().sort.label())
                        .on_click(cx.listener(|app, ev: &gpui::ClickEvent, _, cx| {
                            let at = ev.position();
                            let current = app.search.tab().sort;
                            let entries = SortMode::ALL
                                .iter()
                                .enumerate()
                                .map(|(i, mode)| {
                                    let mut e = MenuEntry::plain(mode.label(), Act::Choose(0, i));
                                    if *mode == current {
                                        e.icon = Some(Icon::Check);
                                    }
                                    e
                                })
                                .collect();
                            app.open_menu(at, entries, cx);
                        })),
                )
            })
    }

    pub(crate) fn choose(&mut self, which: u8, index: usize, cx: &mut Context<Self>) {
        if which == 1 {
            self.choose_prefs(index, cx);
            return;
        }
        if which == 0
            && let Some(mode) = SortMode::ALL.get(index)
        {
            let tab = self.search.tab_mut();
            tab.sort = *mode;
            tab.dirty = true;
        }
        cx.notify();
    }

    /// The filters. In a `sheet` (phone) they fill the screen and have a Done button.
    fn search_facets(&mut self, sheet: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let tab = self.search.tab();
        let f = tab.filters.clone();
        let counts = tab.view.class_counts;
        let include = tab.include.clone();
        let exclude = tab.exclude.clone();
        let facet = |children: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .px(px(16.0))
                .py(px(10.0))
                .children(children)
        };
        let head = |text: String| caps(text, &t).into_any_element();

        let (br_lo, br_hi) = f.bitrate_bounds();
        let (sz_lo, sz_hi) = f.size_bounds();
        let (ln_lo, ln_hi) = f.length_bounds();
        let readout = |left: String, right: String| {
            div()
                .flex()
                .text_size(px(size::XS))
                .text_color(t.meta)
                .num()
                .child(left)
                .child(div().flex_1())
                .child(right)
                .into_any_element()
        };
        let mut formats: Vec<AnyElement> = vec![head(t!("search-format"))];
        for (ci, (name, _, _)) in CLASSES.iter().enumerate() {
            let n = counts.get(ci).copied().unwrap_or(0);
            if n == 0 {
                continue;
            }
            let on = !f.classes_off.contains(&ci);
            let label = if *name == "Other" {
                t!("search-format-other")
            } else {
                (*name).to_owned()
            };
            formats.push(
                option_row(
                    Check::new(("fmt-check", ci), on),
                    label,
                    Some(fmt::count(n as u64)),
                    cx,
                )
                .id(("fmt", ci))
                .cursor_pointer()
                .on_click(cx.listener(move |app, _, _, cx| {
                    let tab = app.search.tab_mut();
                    if !tab.filters.classes_off.remove(&ci) {
                        tab.filters.classes_off.insert(ci);
                    }
                    tab.dirty = true;
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        let range_change = |which: u8| {
            crate::app::act_on_range(cx, move |app, lo, hi, _, cx| {
                let tab = app.search.tab_mut();
                match which {
                    0 => tab.filters.bitrate = (lo, hi),
                    1 => tab.filters.size = (lo, hi),
                    _ => tab.filters.length = (lo, hi),
                }
                tab.dirty = true;
                cx.notify();
            })
        };
        div()
            .id("facets")
            .flex()
            .flex_col()
            .when(sheet, |el| el.flex_1().min_h_0().w_full())
            .when(!sheet, |el| {
                el.flex_none()
                    .w(px(232.0))
                    .h_full()
                    .border_r_1()
                    .border_color(t.border)
            })
            .overflow_y_scroll()
            .py(px(4.0))
            .child(facet(vec![
                div()
                    .flex()
                    .items_center()
                    .child(caps(t!("search-filters"), &t))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("reset-filters")
                            .cursor_pointer()
                            .text_size(px(size::XS))
                            .text_color(t.accent_fg)
                            .child(t!("search-reset"))
                            .on_click(cx.listener(|app, _, _, cx| app.reset_filters(cx))),
                    )
                    .when(sheet, |el| {
                        el.child(
                            div().ml(px(16.0)).child(
                                Button::new("filters-done", t!("search-filters-done"))
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.search.tab_mut().filters_open = false;
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                    .into_any_element(),
            ]))
            .child(facet(vec![
                option_row(
                    Switch::new("free-slot", f.free_only),
                    t!("search-free-only"),
                    None,
                    cx,
                )
                .id("free-row")
                .cursor_pointer()
                .on_click(cx.listener(|app, _, _, cx| {
                    let tab = app.search.tab_mut();
                    tab.filters.free_only = !tab.filters.free_only;
                    tab.dirty = true;
                    cx.notify();
                }))
                .into_any_element(),
                option_row(
                    Switch::new("trusted-first", f.trusted_first),
                    t!("search-trusted-first"),
                    None,
                    cx,
                )
                .id("trusted-row")
                .cursor_pointer()
                .on_click(cx.listener(|app, _, _, cx| {
                    let tab = app.search.tab_mut();
                    tab.filters.trusted_first = !tab.filters.trusted_first;
                    tab.dirty = true;
                    cx.notify();
                }))
                .into_any_element(),
            ]))
            .child(facet(formats))
            .child(facet(vec![
                head(t!("search-bitrate")),
                Range::new("bitrate", f.bitrate.0, f.bitrate.1)
                    .on_change(range_change(0))
                    .into_any_element(),
                readout(
                    if br_lo == 0 {
                        t!("any")
                    } else {
                        format!("≥ {br_lo}")
                    },
                    br_hi.map_or_else(|| t!("search-lossless"), |hi| format!("≤ {hi}")),
                ),
            ]))
            .child(facet(vec![
                head(t!("search-size")),
                Range::new("fsize", f.size.0, f.size.1)
                    .on_change(range_change(1))
                    .into_any_element(),
                readout(
                    if sz_lo == 0 {
                        t!("any")
                    } else {
                        fmt::bytes(sz_lo)
                    },
                    sz_hi.map_or_else(|| t!("any"), fmt::bytes),
                ),
            ]))
            .child(facet(vec![
                head(t!("search-length")),
                Range::new("flen", f.length.0, f.length.1)
                    .on_change(range_change(2))
                    .into_any_element(),
                readout(
                    if ln_lo == 0 {
                        t!("any")
                    } else {
                        format!("≥ {}", fmt::duration(ln_lo))
                    },
                    ln_hi.map_or_else(|| t!("any"), |hi| format!("≤ {}", fmt::duration(hi))),
                ),
            ]))
            .child(facet(vec![
                head(t!("search-include")),
                TextField::new(&include)
                    .placeholder(t!("search-words"))
                    .into_any_element(),
            ]))
            .child(facet(vec![
                head(t!("search-exclude")),
                TextField::new(&exclude)
                    .placeholder(t!("search-words"))
                    .into_any_element(),
            ]))
    }

    fn reset_filters(&mut self, cx: &mut Context<Self>) {
        let tab = self.search.tab_mut();
        tab.filters = Filters::default();
        tab.include.clear(cx);
        tab.exclude.clear(cx);
        tab.dirty = true;
        cx.notify();
    }

    fn search_table(&mut self, phone: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let cols = [
            crate::widgets::Column::fixed("", 28.0).right(),
            crate::widgets::Column::fill(t!("col-file"), 1.0).sorted(),
            crate::widgets::Column::fixed(t!("col-format"), 54.0),
            crate::widgets::Column::fixed(t!("col-bitrate"), 64.0).right(),
            crate::widgets::Column::fixed(t!("col-length"), 52.0).right(),
            crate::widgets::Column::fixed(t!("col-size"), 72.0).right(),
            crate::widgets::Column::fixed("", 76.0),
        ];
        let state = self.search.tab().list.clone();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when(!phone, |el| el.child(crate::widgets::header_row(&cols, &t)))
            .child(
                list(
                    state,
                    cx.processor(|app, ix, window, cx| {
                        div()
                            .w_full()
                            .child(app.search_row(ix, window, cx))
                            .into_any_element()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn search_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        let tab = self.search.tab();
        let Some(row) = tab.view.rows.get(ix).copied() else {
            return div().into_any_element();
        };
        match row {
            Row::Header(gi) => self.group_header(gi, ix, phone, cx),
            Row::File(gi, fi) | Row::Flat(gi, fi) => {
                self.file_row(gi, fi, ix, matches!(row, Row::Flat(..)), phone, cx)
            }
            Row::More(gi) => {
                let tab = self.search.tab();
                let Some(group) = tab.view.groups.get(gi) else {
                    return div().into_any_element();
                };
                let preview = if gi == 0 { PREVIEW_FIRST } else { PREVIEW_REST };
                let key = (group.resp, group.folder.clone());
                let open = tab.expanded.contains(&key);
                let rest = group.files.len().saturating_sub(preview);
                let resp = &tab.responses[group.resp];
                let size_rest: u64 = group
                    .files
                    .iter()
                    .skip(preview)
                    .filter_map(|&fi| resp.files.get(fi))
                    .map(|f| f.size)
                    .sum();
                div()
                    .id(("more", ix))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(24.0))
                    .pl(px(if phone { 12.0 } else { 48.0 }))
                    .cursor_pointer()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .border_b_1()
                    .border_color(t.border_soft)
                    .hover(|s| s.text_color(t.fg))
                    .child(icon(
                        if open { Icon::ChevUp } else { Icon::ChevDown },
                        14.0,
                        t.muted,
                    ))
                    .child(if open {
                        t!("search-fewer")
                    } else {
                        t!(
                            "search-more-files",
                            n = rest as i64,
                            size = fmt::bytes(size_rest)
                        )
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let tab = app.search.tab_mut();
                        if !tab.expanded.remove(&key) {
                            tab.expanded.insert(key.clone());
                        }
                        tab.dirty = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    fn group_header(
        &mut self,
        gi: usize,
        ix: usize,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let t = &t;
        let tab = self.search.tab();
        let Some(group) = tab.view.groups.get(gi) else {
            return div().into_any_element();
        };
        let resp = &tab.responses[group.resp];
        let user = group.user.clone();
        let n = group.files.len();
        let primary = gi == 0;
        let files: Vec<(String, String, u64)> = group
            .files
            .iter()
            .filter_map(|&fi| resp.files.get(fi))
            .map(|f| (user.clone(), f.path.clone(), f.size))
            .collect();
        let play_files = files.clone();
        let menu_user = user.clone();
        let class_name = CLASSES.get(group.class).map_or("", |c| c.0);
        let class_label = match class_name {
            "FLAC" | "MP3" => class_name.to_owned(),
            other => other.split(' ').next().unwrap_or(other).to_owned(),
        };
        let slot = if group.free_slot {
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_color(t.success)
                .child(icon(Icon::Check, 14.0, t.success))
                .child(t!("search-free-slot"))
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_color(t.warn)
                .child(icon(Icon::Hourglass, 14.0, t.warn))
                .child(t!("search-queued"))
        };
        let card = div()
            .id(("grp", ix))
            .flex()
            .px(px(12.0))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.border)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    let entries = app.user_menu(&menu_user);
                    app.open_menu(ev.position, entries, cx);
                }),
            );
        let info = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id(("grp-title", ix))
                            .serif()
                            .text_size(px(size::MD))
                            .text_color(t.fg)
                            .truncate()
                            .tooltip(crate::widgets::tip(group.title.clone()))
                            .child(group.title.clone()),
                    )
                    .child(Badge::new(class_label).tone(group.tone))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(group.spec.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    // What does not fit goes to a second line rather than being cut off.
                    .flex_wrap()
                    .gap_y(px(2.0))
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(div().flex_none().child(group.sub.clone()))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.0))
                            .child(div().text_color(t.fg).child(user.clone()))
                            .when(group.trusted, |el| {
                                el.child(icon(Icon::StarFill, 12.0, t.accent_fg))
                            }),
                    )
                    // A peer that did not say how fast it uploads is left without a speed.
                    .when(group.speed > 0, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .num()
                                .child(fmt::speed(u64::from(group.speed))),
                        )
                    })
                    .child(div().flex_none().child(slot))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(t.meta)
                            .child(group.folder.replace('\\', "/")),
                    ),
            );
        let buttons = div()
            .flex()
            .flex_none()
            .gap(px(8.0))
            .child(
                Button::new(("play-folder", ix), t!("search-play"))
                    .small()
                    .icon(Icon::Play)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::Play(play_files.clone()), window, cx)
                    })),
            )
            .child({
                let b = Button::new(
                    ("dl-folder", ix),
                    t!("search-download-folder", n = n as i64),
                )
                .small()
                .icon(Icon::Download);
                let b = if primary { b.primary() } else { b };
                b.on_click(cx.listener(move |app, _, window, cx| {
                    app.act(Act::Download(files.clone()), window, cx)
                }))
            });
        if phone {
            card.flex_col()
                .gap(px(10.0))
                .py(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(Cover::new(36.0))
                        .child(info),
                )
                .child(buttons)
                .into_any_element()
        } else {
            card.items_center()
                .gap(px(12.0))
                .h(px(54.0))
                .child(Cover::new(36.0))
                .child(info)
                .child(buttons)
                .into_any_element()
        }
    }

    fn file_row(
        &mut self,
        gi: usize,
        fi: usize,
        ix: usize,
        flat: bool,
        phone: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let t = &t;
        let tab = self.search.tab();
        let Some(group) = tab.view.groups.get(gi) else {
            return div().into_any_element();
        };
        let resp = &tab.responses[group.resp];
        let Some(file) = group.files.get(fi).and_then(|&i| resp.files.get(i)) else {
            return div().into_any_element();
        };
        let name = fmt::file_name(&file.path).to_owned();
        let ext = fmt::extension(&file.path);
        let class = class_of(&ext);
        let lossless = CLASSES.get(class).is_some_and(|c| c.2);
        let selected = tab
            .selected
            .as_ref()
            .is_some_and(|(r, p)| *r == group.resp && *p == file.path);
        let dim = !self.conn.is_online();
        let bitrate = if lossless {
            fmt::spec(file.bit_depth, file.sample_rate).map(|s| (s, true))
        } else {
            file.bitrate.map(|b| (b.to_string(), false))
        };
        let user = group.user.clone();
        let path = file.path.clone();
        let size_bytes = file.size;
        let track = fi + 1;
        let (resp_ix, sel_path) = (group.resp, file.path.clone());
        let menu_path = path.clone();
        let menu_user = user.clone();
        let dl = vec![(user.clone(), path.clone(), size_bytes)];
        let play = dl.clone();
        let dl_double = dl.clone();
        // The phone's card row: the name, then what the columns would say, in one line.
        let meta = phone.then(|| {
            let mut parts = vec![ext.clone()];
            if let Some((b, _)) = &bitrate {
                parts.push(b.clone());
            }
            if let Some(d) = file.duration {
                parts.push(fmt::duration(d));
            }
            parts.push(fmt::bytes(file.size));
            parts.join(" · ")
        });
        let cols_row = div()
            .id(("frow", ix))
            .relative()
            .flex()
            .items_center()
            .when(!phone, |el| el.h(px(metric::ROW)))
            .when(phone, |el| el.min_h(px(44.0)).py(px(6.0)))
            .px(px(12.0))
            .gap(px(8.0))
            .border_b_1()
            .border_color(t.border_soft)
            .text_size(px(size::SM))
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
            .when(dim, |el| el.opacity(0.6))
            .on_click(cx.listener(move |app, ev: &gpui::ClickEvent, window, cx| {
                app.search.tab_mut().selected = Some((resp_ix, sel_path.clone()));
                if ev.click_count() >= 2 {
                    app.act(Act::Download(dl_double.clone()), window, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |app, ev: &gpui::MouseDownEvent, _, cx| {
                    let size = app.file_size(resp_ix, &menu_path);
                    let mut entries = vec![
                        MenuEntry::new(
                            Icon::Download,
                            t!("menu-download-file"),
                            Act::Download(vec![(menu_user.clone(), menu_path.clone(), size)]),
                        )
                        .kbd("Enter"),
                        MenuEntry::new(
                            Icon::Play,
                            t!("menu-play"),
                            Act::Play(vec![(menu_user.clone(), menu_path.clone(), size)]),
                        )
                        .kbd("Space"),
                        MenuEntry::separator(),
                        MenuEntry::new(
                            Icon::Browse,
                            t!("menu-browse"),
                            Act::Browse(menu_user.clone()),
                        ),
                        MenuEntry::new(
                            Icon::User,
                            t!("menu-user-info"),
                            Act::UserInfo(menu_user.clone()),
                        ),
                        MenuEntry::new(
                            Icon::Link,
                            t!("menu-copy-link"),
                            Act::Copy(fmt::slsk_link(&menu_user, &menu_path)),
                        ),
                    ];
                    if !app.lists.ignored.contains(&menu_user) {
                        entries.push(MenuEntry::new(
                            Icon::EyeOff,
                            t!("menu-ignore"),
                            Act::Ignore(menu_user.clone()),
                        ));
                    }
                    app.open_menu(ev.position, entries, cx);
                }),
            )
            .when(!phone, |el| {
                el.child(
                    div()
                        .flex_none()
                        .w(px(28.0))
                        .text_right()
                        .text_size(px(size::XS))
                        .text_color(t.meta)
                        .num()
                        .child(track.to_string()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .when(!phone, |el| el.items_center().gap(px(8.0)))
                    .when(phone, |el| el.flex_col().gap(px(2.0)))
                    .child(
                        div()
                            .id(("file-name", ix))
                            .text_color(t.fg)
                            .truncate()
                            .tooltip(crate::widgets::tip(file.path.replace('\\', "/")))
                            .child(name),
                    )
                    .when_some(meta, |el, meta| {
                        el.child(
                            div()
                                .text_size(px(size::XS))
                                .text_color(t.muted)
                                .num()
                                .truncate()
                                .child(meta),
                        )
                    })
                    .when(flat, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(px(size::XS))
                                .text_color(t.meta)
                                .child(format!("{} · {}", user, fmt::folder_name(&group.folder))),
                        )
                    }),
            )
            .when(!phone, |el| {
                el.child(
                    div()
                        .flex_none()
                        .w(px(54.0))
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(ext),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(64.0))
                        .text_right()
                        .num()
                        .text_color(if bitrate.as_ref().is_some_and(|b| b.1) {
                            t.meta
                        } else {
                            t.fg_2
                        })
                        .child(bitrate.map_or_else(|| "—".to_owned(), |b| b.0)),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(52.0))
                        .text_right()
                        .num()
                        .child(file.duration.map_or_else(|| "—".to_owned(), fmt::duration)),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(72.0))
                        .text_right()
                        .num()
                        .child(fmt::bytes(file.size)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .when(!phone, |el| el.w(px(76.0)))
                    .justify_end()
                    .gap(px(2.0))
                    .when(!phone, |el| {
                        el.child(
                            IconButton::new(("play", ix), Icon::Play)
                                .small()
                                .tooltip(t!("search-play-tip"))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.act(Act::Play(play.clone()), window, cx)
                                })),
                        )
                    })
                    .child(
                        IconButton::new(("dl", ix), Icon::Download)
                            .small()
                            .tooltip(t!("search-download-tip"))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.act(Act::Download(dl.clone()), window, cx)
                            })),
                    ),
            );
        cols_row.into_any_element()
    }

    fn file_size(&self, resp: usize, path: &str) -> u64 {
        self.search
            .tab()
            .responses
            .get(resp)
            .and_then(|r| r.files.iter().find(|f| f.path == path))
            .map_or(0, |f| f.size)
    }

    fn search_footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let tab = self.search.tab();
        let v = &tab.view;
        let state = if tab.running || tab.pending {
            t!("search-state-ongoing")
        } else if tab.interrupted {
            t!("search-state-interrupted")
        } else {
            t!("search-state-finished")
        };
        let text = if !self.conn.is_online() && v.files > 0 {
            t!("search-footer-offline")
        } else {
            let mut s = t!(
                "search-footer",
                folders = fmt::count(v.folders as u64),
                files = fmt::count(v.files as u64),
                users = fmt::count(v.users as u64),
                state = state
            );
            if v.capped {
                s.push_str(&format!(
                    " · {}",
                    t!("search-capped", n = fmt::count(GROUP_CAP as u64))
                ));
            }
            s
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(28.0))
            .px(px(12.0))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.border)
            .text_size(px(size::XS))
            .text_color(t.muted)
            .child(text)
    }

    fn search_skeletons(&self, cx: &Context<Self>) -> AnyElement {
        let t = cx.theme();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .children((0..5).map(|i| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(Skeleton::new(("sk-cover", i as usize), 36.0, 36.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(Skeleton::new(
                                        ("sk-a", i as usize),
                                        160.0 + ((i * 53) % 120) as f32,
                                        14.0,
                                    ))
                                    .child(Skeleton::new(
                                        ("sk-b", i as usize),
                                        260.0 + ((i * 37) % 160) as f32,
                                        10.0,
                                    )),
                            ),
                    )
                    .child(Skeleton::new(("sk-c", i as usize), 360.0, 10.0))
                    .child(Skeleton::new(("sk-d", i as usize), 320.0, 10.0))
            }))
            .into_any_element()
    }

    fn search_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        let recent = self.search.recent.clone();
        let mut hist = div().flex().flex_col().items_center().gap(px(6.0));
        if !recent.is_empty() {
            hist = hist.child(caps(t!("search-recent"), &t));
            for (i, q) in recent.iter().take(5).enumerate() {
                let query = q.clone();
                hist = hist.child(
                    div()
                        .id(("recent", i))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .text_color(t.fg_2)
                        .hover(|s| s.text_color(t.accent_fg))
                        .child(icon(Icon::Clock, 14.0, t.meta))
                        .child(q.clone())
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.start_search(&query, false, window, cx)
                        })),
                );
            }
        }
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(t!("search-empty-title"))
                    .lyre()
                    .body(t!("search-empty-body"))
                    .action(hist)
                    .action(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_color(t.muted)
                            .child(kbd("Ctrl F", &t))
                            .child(t!("search-hint-new"))
                            .child(kbd("Ctrl K", &t))
                            .child(t!("search-hint-focus")),
                    ),
            )
            .into_any_element()
    }

    fn search_no_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let tab = self.search.tab();
        let include = tab.include.text(cx);
        let exclude = tab.exclude.text(cx);
        let active = tab.filters.active(&include, &exclude);
        let users = tab.responses.len();
        let query = tab.query.clone();
        let body = if users == 0 {
            t!("search-none-nobody")
        } else {
            t!(
                "search-none-filtered",
                users = users as i64,
                filters = active as i64
            )
        };
        let mut actions = div().flex().items_center().gap(px(8.0));
        if active > 0 {
            actions = actions.child(
                Button::new("reset-filters-2", t!("search-reset-filters"))
                    .primary()
                    .on_click(cx.listener(|app, _, _, cx| app.reset_filters(cx))),
            );
        }
        let wish = query.clone();
        actions = actions.child(
            Button::new("to-wishlist", t!("search-add-wishlist")).on_click(cx.listener(
                move |app, _, _, cx| {
                    app.send(Command::AddWish {
                        query: wish.clone(),
                    });
                    app.toast(Icon::Star, t!("toast-wish-added"), cx);
                },
            )),
        );
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                EmptyState::new(t!("search-none-title", query = query))
                    .body(body)
                    .action(actions),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_read_as_title_and_artist() {
        let (title, sub) = describe_folder("Music\\Post-Rock\\Tortoise\\1994 - Tortoise [FLAC]");
        assert_eq!(title, "Tortoise");
        assert_eq!(sub, "Tortoise · 1994");
        let (title, sub) = describe_folder("share\\Album (2001)");
        assert_eq!(title, "Album");
        assert_eq!(sub, "share · 2001");
    }

    #[test]
    fn a_format_the_badge_names_is_not_repeated_in_the_title() {
        let (title, _) = describe_folder("Music\\Tortoise\\1994 - Tortoise - FLAC");
        assert_eq!(title, "Tortoise");
        let (title, _) = describe_folder("Music\\Tortoise\\Tortoise (FLAC) 24-96");
        assert_eq!(title, "Tortoise 24-96");
        let (title, _) = describe_folder("Music\\FLAC");
        assert_eq!(title, "FLAC");
    }

    #[test]
    fn formats_fall_into_the_facet_classes() {
        assert_eq!(CLASSES[class_of("FLAC")].0, "FLAC");
        assert_eq!(CLASSES[class_of("WV")].0, "MPC · APE · WV");
        assert_eq!(CLASSES[class_of("JPG")].0, "Other");
    }

    #[test]
    fn range_ends_mean_no_limit() {
        let f = Filters::default();
        assert_eq!(f.bitrate_bounds(), (0, None));
        assert_eq!(f.size_bounds(), (0, None));
        let f = Filters {
            bitrate: (0.8, 1.0),
            ..Filters::default()
        };
        assert_eq!(f.bitrate_bounds(), (256, None));
    }
}
