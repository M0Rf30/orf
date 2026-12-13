// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The descent: what automation wants, and every job's way from a search to the library.
//!
//! The left side lists the jobs, each on its own string; the right side follows the one picked
//! through its seven stages and shows the candidates it found, why the first is first and what
//! became of the others. A second tab holds the wants and adds new ones from MusicBrainz.

use std::collections::HashMap;

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div,
};
use orf_api::v1::{
    AutomationStatus, CandidateInfo, CandidateState, JobDetail, JobInfo, JobStage, MusicBrainzHit,
    WantInfo, WantKind,
};

use super::common::{card, fine, scroll_area, tab, toolbar};
use super::prefs::Section;
use crate::app::{Act, OrfApp, Screen, act_on, act_on_index, is_phone, screen_root};
use crate::fmt;
use crate::model::{Command, Notice, NoticeKind};
use crate::t;
use crate::theme::{Theme, ThemeExt as _, metric, size};
use crate::widgets::{
    Badge, Banner, Button, EmptyState, Icon, IconButton, InputField, Segmented, Skeleton,
    StringTone, Switch, TextExt as _, TextField, Tone, caps, icon, string,
};

/// The stages of a job as the string shows them: search, rank, download, verify, tag, import
/// and the scan of the servers' libraries.
const STEPS: usize = 7;

/// Where a stage of the string stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Pending,
    /// Lit.
    Done,
    /// The bead is here.
    Running,
    Failed,
}

/// Which step a stage is the running one of.
fn step_of(stage: JobStage) -> Option<usize> {
    match stage {
        JobStage::Queued | JobStage::Done | JobStage::Failed | JobStage::Cancelled => None,
        JobStage::Searching => Some(0),
        JobStage::Ranking => Some(1),
        JobStage::Downloading => Some(2),
        JobStage::Verifying => Some(3),
        JobStage::Tagging => Some(4),
        JobStage::Importing => Some(5),
        JobStage::Notifying => Some(6),
    }
}

/// What the string of `job` shows. A job that stopped keeps what it had reached: with no
/// candidate tried it stopped searching, and with one it stopped at its download or after it.
pub fn marks(job: &JobInfo) -> [Mark; STEPS] {
    let mut marks = [Mark::Pending; STEPS];
    let reached = match job.stage {
        JobStage::Done => {
            return [Mark::Done; STEPS];
        }
        JobStage::Failed | JobStage::Cancelled => {
            let stopped = if job.candidate.is_none() {
                0
            } else if job.total > 0 && job.bytes < job.total {
                2
            } else {
                3
            };
            for mark in &mut marks[..stopped] {
                *mark = Mark::Done;
            }
            if job.stage == JobStage::Failed {
                marks[stopped] = Mark::Failed;
            }
            return marks;
        }
        stage => step_of(stage),
    };
    if let Some(step) = reached {
        for mark in &mut marks[..step] {
            *mark = Mark::Done;
        }
        marks[step] = Mark::Running;
    }
    marks
}

/// How far along the string `job` is, from 0 to 1.
pub fn fraction(job: &JobInfo) -> f32 {
    match job.stage {
        JobStage::Done => 1.0,
        JobStage::Queued | JobStage::Cancelled => 0.0,
        JobStage::Failed => {
            marks(job).iter().filter(|m| **m == Mark::Done).count() as f32 / STEPS as f32
        }
        stage => {
            let step = step_of(stage).unwrap_or(0);
            let partial = if stage == JobStage::Downloading && job.total > 0 {
                (job.bytes as f32 / job.total as f32).clamp(0.0, 1.0)
            } else {
                0.5
            };
            (step as f32 + partial) / STEPS as f32
        }
    }
}

fn tone_of(stage: JobStage) -> StringTone {
    match stage {
        JobStage::Done => StringTone::Done,
        JobStage::Failed => StringTone::Err,
        JobStage::Queued | JobStage::Cancelled => StringTone::Idle,
        _ => StringTone::Active,
    }
}

/// The candidate a job tries first: the best-ranked that can be used at all.
pub fn top_usable(candidates: &[CandidateInfo]) -> Option<&CandidateInfo> {
    candidates
        .iter()
        .filter(|c| c.rejected.is_none() && c.state != CandidateState::Failed)
        .min_by_key(|c| c.rank)
}

/// Whether text is a MusicBrainz id or the address of a page of musicbrainz.org, which add a
/// want without a search.
pub fn is_mbid(text: &str) -> bool {
    let text = text.trim();
    if text.contains("musicbrainz.org/") {
        return true;
    }
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Jobs,
    Wants,
}

/// What the want form last asked MusicBrainz.
enum Hits {
    Idle,
    Searching,
    Found(WantKind, Vec<MusicBrainzHit>),
    Failed(String),
}

pub struct AutomationScreen {
    pub wants: Vec<WantInfo>,
    /// Newest first.
    pub jobs: Vec<JobInfo>,
    pub status: Option<AutomationStatus>,
    /// Whether the jobs were read once.
    loaded: bool,
    /// Why they could not be.
    error: Option<String>,
    pane: Pane,
    selected: Option<i64>,
    candidates: HashMap<i64, Vec<CandidateInfo>>,
    /// The job whose candidates were asked for and are not here yet.
    loading: Option<i64>,
    detail_error: Option<String>,
    /// On a phone: whether the job's page is open rather than the list.
    detail_open: bool,
    kind: WantKind,
    add: InputField,
    asked: Option<(WantKind, String)>,
    hits: Hits,
}

impl AutomationScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            wants: Vec::new(),
            jobs: Vec::new(),
            status: None,
            loaded: false,
            error: None,
            pane: Pane::Jobs,
            selected: None,
            candidates: HashMap::new(),
            loading: None,
            detail_error: None,
            detail_open: false,
            kind: WantKind::Release,
            add: InputField::new(cx),
            asked: None,
            hits: Hits::Idle,
        }
    }

    /// Shows the wants, where a want was just added.
    pub fn pane_wants(&mut self) {
        self.pane = Pane::Wants;
    }

    pub fn set_wants(&mut self, wants: Vec<WantInfo>) {
        self.wants = wants;
    }

    pub fn set_want(&mut self, want: WantInfo) {
        match self.wants.iter_mut().find(|known| known.id == want.id) {
            Some(slot) => *slot = want,
            None => self.wants.insert(0, want),
        }
    }

    pub fn remove_want(&mut self, id: i64) {
        self.wants.retain(|want| want.id != id);
    }

    /// A job left the history: its row goes, and its detail closes if it was open.
    pub fn remove_job(&mut self, id: i64) {
        self.jobs.retain(|job| job.id != id);
        if self.selected == Some(id) {
            self.selected = None;
            self.detail_open = false;
        }
    }

    pub fn set_jobs(&mut self, jobs: Vec<JobInfo>) {
        self.jobs = jobs;
        self.loaded = true;
        self.error = None;
        let known = self.jobs.iter().any(|job| Some(job.id) == self.selected);
        if !known {
            self.selected = None;
            self.detail_open = false;
        }
    }

    /// A job moved on. Answers what to tell the user when it just ended.
    pub fn set_job(&mut self, job: JobInfo) -> Option<Notice> {
        let notice = match self.jobs.iter_mut().find(|known| known.id == job.id) {
            Some(slot) => {
                let moved = !slot.stage.is_final() && job.stage.is_final();
                *slot = job.clone();
                moved.then(|| ended(&job)).flatten()
            }
            None => {
                self.jobs.insert(0, job);
                None
            }
        };
        self.loaded = true;
        notice
    }

    pub fn set_detail(&mut self, detail: Result<JobDetail, String>) {
        match detail {
            Ok(detail) => {
                if self.loading == Some(detail.job.id) {
                    self.loading = None;
                }
                self.detail_error = None;
                let mut candidates = detail.candidates;
                candidates.sort_by_key(|c| c.rank);
                self.candidates.insert(detail.job.id, candidates);
                self.set_job(detail.job);
            }
            Err(error) => {
                self.loading = None;
                self.detail_error = Some(error);
            }
        }
    }

    pub fn set_candidates(&mut self, job_id: i64, mut candidates: Vec<CandidateInfo>) {
        candidates.sort_by_key(|c| c.rank);
        self.candidates.insert(job_id, candidates);
    }

    pub fn set_hits(
        &mut self,
        kind: WantKind,
        query: &str,
        result: Result<Vec<MusicBrainzHit>, String>,
    ) {
        if self
            .asked
            .as_ref()
            .is_none_or(|(k, q)| *k != kind || q != query)
        {
            return;
        }
        self.hits = match result {
            Ok(hits) => Hits::Found(kind, hits),
            Err(error) => Hits::Failed(error),
        };
    }

    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }
}

/// What to tell about a job that just ended, which is not what a cancel by the user needs.
fn ended(job: &JobInfo) -> Option<Notice> {
    let name = if job.artist.is_empty() {
        job.title.clone()
    } else {
        format!("{} – {}", job.artist, job.title)
    };
    match job.stage {
        JobStage::Done => Some(Notice {
            kind: NoticeKind::Success,
            title: t!("auto-notice-done"),
            body: name,
        }),
        JobStage::Failed => Some(Notice {
            kind: NoticeKind::Error,
            title: t!("auto-notice-failed", name = name),
            body: job.error.clone().unwrap_or_default(),
        }),
        _ => None,
    }
}

fn stage_word(stage: JobStage) -> String {
    match stage {
        JobStage::Queued => t!("auto-stage-queued"),
        JobStage::Searching => t!("auto-stage-searching"),
        JobStage::Ranking => t!("auto-stage-ranking"),
        JobStage::Downloading => t!("auto-stage-downloading"),
        JobStage::Verifying => t!("auto-stage-verifying"),
        JobStage::Tagging => t!("auto-stage-tagging"),
        JobStage::Importing => t!("auto-stage-importing"),
        JobStage::Notifying => t!("auto-stage-notifying"),
        JobStage::Done => t!("auto-stage-done"),
        JobStage::Failed => t!("auto-stage-failed"),
        JobStage::Cancelled => t!("auto-stage-cancelled"),
    }
}

fn step_word(step: usize) -> String {
    match step {
        0 => t!("auto-step-search"),
        1 => t!("auto-step-rank"),
        2 => t!("auto-step-download"),
        3 => t!("auto-step-verify"),
        4 => t!("auto-step-tag"),
        5 => t!("auto-step-import"),
        _ => t!("auto-step-scan"),
    }
}

fn criterion_word(criterion: &str) -> String {
    match criterion {
        "format" => t!("auto-crit-format"),
        "bitrate" => t!("auto-crit-bitrate"),
        "tracks" => t!("auto-crit-tracks"),
        "durations" => t!("auto-crit-durations"),
        "slot" => t!("auto-crit-slot"),
        "speed" => t!("auto-crit-speed"),
        "history" => t!("auto-crit-history"),
        other => other.to_owned(),
    }
}

/// An icon, a word and a colour for the state of a job.
fn state_look(stage: JobStage, t: &Theme) -> (Icon, gpui::Rgba) {
    match stage {
        JobStage::Done => (Icon::CheckCircle, t.success),
        JobStage::Failed => (Icon::XCircle, t.danger),
        JobStage::Cancelled => (Icon::Stop, t.muted),
        JobStage::Queued => (Icon::Clock, t.muted),
        _ => (Icon::Auto, t.accent),
    }
}

/// `artist · 2019`.
fn byline(artist: &str, date: &str) -> String {
    let year = date.get(..4).unwrap_or(date);
    match (artist.is_empty(), year.is_empty()) {
        (false, false) => format!("{artist} · {year}"),
        (false, true) => artist.to_owned(),
        (true, _) => year.to_owned(),
    }
}

/// `FLAC 16/44.1`, `MP3 320`: what the folder's files are.
fn format_of(candidate: &CandidateInfo) -> String {
    let Some(file) = candidate.files.first() else {
        return String::new();
    };
    let ext = fmt::extension(&file.path);
    match (fmt::spec(file.bit_depth, file.sample_rate), file.bitrate) {
        (Some(spec), _) => format!("{ext} {spec}"),
        (None, Some(rate)) => format!("{ext} {rate}"),
        (None, None) => ext,
    }
}

impl OrfApp {
    /// Whether automation turns wants into jobs: the daemon's word, or the settings' before it
    /// has said.
    fn automation_enabled(&self) -> bool {
        self.automation
            .status
            .as_ref()
            .map_or(self.settings.automation.enabled, |status| status.enabled)
    }

    /// Opens the preferences at the Automation page.
    fn open_automation_prefs(&mut self, cx: &mut Context<Self>) {
        self.prefs_view.open(Section::Automation);
        self.go(Screen::Prefs, cx);
    }

    fn select_job(&mut self, id: i64) {
        self.automation.selected = Some(id);
        self.automation.detail_open = true;
        self.automation.loading = Some(id);
        self.automation.detail_error = None;
        self.send(Command::LoadJob { id });
    }

    pub(crate) fn render_automation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = is_phone(window);
        if !phone
            && self.automation.pane == Pane::Jobs
            && self.automation.selected.is_none()
            && let Some(first) = self.automation.jobs.first().map(|job| job.id)
        {
            self.select_job(first);
        }
        let active = self
            .automation
            .jobs
            .iter()
            .filter(|job| !job.stage.is_final())
            .count();
        let pane = self.automation.pane;
        let bar = toolbar(&t)
            .child(
                div()
                    .serif()
                    .text_size(px(size::LG))
                    .text_color(t.fg)
                    .child(t!("nav-automation")),
            )
            .when(active > 0, |el| {
                el.child(
                    Badge::new(t!("auto-active", n = active as i64))
                        .tone(Tone::Ok)
                        .dot(),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("auto-add-want", t!("auto-add-want"))
                    .primary()
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.automation.pane = Pane::Wants;
                        app.automation.add.focus(window, cx);
                        cx.notify();
                    })),
            );
        let tabs = div()
            .flex()
            .flex_none()
            .items_end()
            .h(px(metric::TABS))
            .px(px(8.0))
            .border_b_1()
            .border_color(t.border)
            .child(
                tab("auto-tab-jobs", pane == Pane::Jobs, &t)
                    .child(t!("auto-tab-jobs"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.automation.pane = Pane::Jobs;
                        cx.notify();
                    })),
            )
            .child(
                tab("auto-tab-wants", pane == Pane::Wants, &t)
                    .child(t!("auto-tab-wants"))
                    .child(
                        div()
                            .num()
                            .text_size(px(size::XS))
                            .text_color(t.meta)
                            .child(self.automation.wants.len().to_string()),
                    )
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.automation.pane = Pane::Wants;
                        cx.notify();
                    })),
            );
        let off = (!self.automation_enabled()).then(|| {
            Banner::new(Tone::Warn, Icon::Alert)
                .child(t!("auto-disabled"))
                .action(
                    Button::new("auto-open-prefs", t!("auto-open-prefs"))
                        .small()
                        .on_click(cx.listener(|app, _, _, cx| app.open_automation_prefs(cx))),
                )
        });
        let failed = self.automation.error.clone().map(|error| {
            Banner::new(Tone::Bad, Icon::XCircle)
                .child(t!("auto-unavailable", error = error))
                .action(
                    Button::new("auto-retry-read", t!("auto-reload"))
                        .small()
                        .on_click(cx.listener(|app, _, _, _| app.send(Command::Resync))),
                )
        });
        let body = match pane {
            Pane::Jobs => self.auto_jobs_pane(phone, &t, cx),
            Pane::Wants => self.auto_wants_pane(&t, cx),
        };
        screen_root()
            .child(bar)
            .child(tabs)
            .children(failed)
            .children(off)
            .child(body)
            .into_any_element()
    }

    fn auto_jobs_pane(&mut self, phone: bool, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if !self.automation.loaded && self.automation.error.is_none() {
            let mut rows = div().flex().flex_col().gap(px(14.0)).p(px(16.0));
            for i in 0..4_usize {
                rows = rows
                    .child(Skeleton::new(("auto-skel", i), 260.0, 14.0))
                    .child(Skeleton::new(("auto-skel-s", i), 180.0, 10.0));
            }
            return rows.into_any_element();
        }
        if self.automation.jobs.is_empty() {
            let empty = EmptyState::new(t!("auto-empty-title"))
                .lyre()
                .body(t!("auto-empty-body"))
                .action(
                    Button::new("auto-empty-add", t!("auto-add-want"))
                        .primary()
                        .icon(Icon::Plus)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.automation.pane = Pane::Wants;
                            cx.notify();
                        })),
                );
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(empty)
                .into_any_element();
        }
        let list = self.auto_job_list(phone, t, cx);
        if phone {
            if self.automation.detail_open && self.automation.selected.is_some() {
                let back = self.chat_back(
                    "auto-back",
                    t!("auto-tab-jobs"),
                    t,
                    |app| app.automation.detail_open = false,
                    cx,
                );
                return div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(back)
                    .child(self.auto_job_detail(t, cx))
                    .into_any_element();
            }
            return list;
        }
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(list)
            .child(self.auto_job_detail(t, cx))
            .into_any_element()
    }

    fn auto_job_list(&mut self, phone: bool, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div().flex().flex_col();
        for job in &self.automation.jobs {
            let id = job.id;
            let on = !phone && self.automation.selected == Some(id);
            let (state_icon, color) = state_look(job.stage, t);
            let status = status_line(job);
            rows = rows.child(
                div()
                    .id(("auto-job", id as usize))
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(t.border_soft)
                    .cursor_pointer()
                    .when(on, |el| {
                        el.bg(t.accent_tint).child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(6.0))
                                .bottom(px(6.0))
                                .w(px(2.0))
                                .rounded(px(1.0))
                                .bg(t.accent),
                        )
                    })
                    .when(!on, |el| el.hover(|s| s.bg(t.surface_2)))
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::MD))
                            .text_color(t.fg)
                            .truncate()
                            .child(job.title.clone()),
                    )
                    .child(fine(byline(&job.artist, &job.date), t).truncate())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(size::XS))
                            .text_color(color)
                            .child(icon(state_icon, 14.0, color))
                            .child(div().medium().child(stage_word(job.stage)))
                            .child(
                                div()
                                    .num()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.muted)
                                    .child(status),
                            ),
                    )
                    .child(string(fraction(job), tone_of(job.stage), false, t))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.select_job(id);
                        cx.notify();
                    })),
            );
        }
        let list = div()
            .flex()
            .flex_col()
            .min_h_0()
            .when(!phone, |el| {
                el.flex_none()
                    .w(px(300.0))
                    .border_r_1()
                    .border_color(t.border)
            })
            .when(phone, |el| el.flex_1())
            .child(scroll_area("auto-jobs", rows));
        list.into_any_element()
    }

    fn auto_job_detail(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(job) = self
            .automation
            .selected
            .and_then(|id| self.automation.jobs.iter().find(|job| job.id == id))
            .cloned()
        else {
            return div().flex_1().into_any_element();
        };
        let candidates = self
            .automation
            .candidates
            .get(&job.id)
            .cloned()
            .unwrap_or_default();
        let id = job.id;
        let over = job.stage.is_final();
        let (state_icon, color) = state_look(job.stage, t);
        let can_open = self.can_open_files();
        let folder = job.library_dir.clone().filter(|_| can_open);

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                Button::new("auto-cancel", t!("auto-cancel"))
                    .icon(Icon::Stop)
                    .danger()
                    .disabled(over)
                    .on_click(cx.listener(move |app, _, _, _| {
                        app.send(Command::CancelJob { id });
                    })),
            )
            .child(
                Button::new("auto-skip", t!("auto-skip"))
                    .icon(Icon::ChevRight)
                    .disabled(job.stage != JobStage::Downloading)
                    .on_click(cx.listener(move |app, _, _, _| {
                        app.send(Command::SkipCandidate { id });
                    })),
            )
            .child(
                Button::new("auto-retry", t!("auto-retry"))
                    .icon(Icon::Refresh)
                    .disabled(!matches!(job.stage, JobStage::Failed | JobStage::Cancelled))
                    .on_click(cx.listener(move |app, _, _, _| {
                        app.send(Command::RetryJob { id });
                    })),
            )
            .child(
                Button::new("auto-job-remove", t!("auto-job-remove"))
                    .icon(Icon::Trash)
                    .disabled(!over)
                    .on_click(cx.listener(move |app, _, _, _| {
                        app.send(Command::RemoveJob { id });
                    })),
            );
        if let Some(dir) = folder {
            actions = actions.child(
                Button::new("auto-open-folder", t!("auto-open-folder"))
                    .icon(Icon::FolderOpen)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.act(Act::OpenFile(dir.clone()), window, cx);
                    })),
            );
        }

        let head = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .serif()
                    .text_size(px(size::XL))
                    .text_color(t.fg)
                    .child(job.title.clone()),
            )
            .child(
                div()
                    .text_size(px(size::BASE))
                    .text_color(t.fg_2)
                    .child(byline(&job.artist, &job.date)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_color(color)
                    .child(icon(state_icon, 16.0, color))
                    .child(div().medium().child(stage_word(job.stage))),
            )
            .children(job.error.as_deref().map(breakable).map(|error| {
                div()
                    .text_size(px(size::SM))
                    .text_color(if job.stage == JobStage::Failed {
                        t.danger
                    } else {
                        t.warn
                    })
                    .child(error)
            }))
            .children(job.library_dir.clone().map(|dir| {
                div()
                    .mono()
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(dir)
            }))
            .child(actions);

        let mut page = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(20.0))
            .p(px(20.0))
            .child(head)
            .child(descent(&job, t));
        if let Some(error) = &self.automation.detail_error {
            page = page.child(
                Banner::new(Tone::Bad, Icon::XCircle)
                    .child(t!("auto-detail-error", error = error.clone())),
            );
        }
        if candidates.is_empty() {
            let word = if self.automation.loading == Some(job.id) {
                t!("auto-candidates-loading")
            } else if job.stage.is_final() || step_of(job.stage).is_some_and(|s| s > 1) {
                t!("auto-candidates-none")
            } else {
                t!("auto-candidates-waiting")
            };
            page = page.child(fine(word, t));
        } else {
            let top = top_usable(&candidates).cloned();
            if let Some(top) = &top {
                page = page.child(why_first(top, t));
            }
            page = page.child(candidate_table(
                &candidates,
                top.as_ref().map(|c| c.rank),
                t,
            ));
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(scroll_area("auto-detail", page))
            .into_any_element()
    }

    fn submit_want(&mut self, cx: &mut Context<Self>) {
        let text = self.automation.add.text(cx).trim().to_owned();
        if text.is_empty() {
            return;
        }
        let kind = self.automation.kind;
        // Only a release or an artist is looked up on MusicBrainz first.
        if !matches!(kind, WantKind::Release | WantKind::Artist) || is_mbid(&text) {
            self.send(Command::AddWant { kind, target: text });
            self.automation.add.clear(cx);
            self.automation.hits = Hits::Idle;
            self.automation.asked = None;
        } else {
            self.automation.hits = Hits::Searching;
            self.automation.asked = Some((kind, text.clone()));
            self.send(Command::SearchMusicBrainz { kind, query: text });
        }
    }

    fn auto_wants_pane(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let kind = self.automation.kind;
        let kinds = [
            WantKind::Release,
            WantKind::Artist,
            WantKind::ListenBrainz,
            WantKind::LastFm,
            WantKind::Query,
        ];
        let submit = act_on(cx, |app, _, cx| {
            app.submit_want(cx);
            cx.notify();
        });
        let (placeholder, action) = match kind {
            WantKind::Release => (t!("auto-release-placeholder"), t!("auto-search-release")),
            WantKind::Artist => (t!("auto-artist-placeholder"), t!("auto-search-artist")),
            WantKind::ListenBrainz => (t!("auto-listenbrainz-placeholder"), t!("auto-follow")),
            WantKind::LastFm => (t!("auto-lastfm-placeholder"), t!("auto-follow")),
            WantKind::Query => (t!("auto-query-placeholder"), t!("auto-add-query")),
        };
        let form = card(t)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div().w(px(540.0)).child(
                            Segmented::new(
                                "auto-kind",
                                kinds.iter().position(|k| *k == kind).unwrap_or(0),
                            )
                            .item(t!("auto-kind-release"), Some(Icon::Music))
                            .item(t!("auto-kind-artist"), Some(Icon::UserCircle))
                            .item(t!("auto-kind-listenbrainz"), Some(Icon::Heart))
                            .item(t!("auto-kind-lastfm"), Some(Icon::Heart))
                            .item(t!("auto-kind-query"), Some(Icon::Search))
                            .on_select(act_on_index(
                                cx,
                                move |app, i, _, cx| {
                                    app.automation.kind = kinds.get(i).copied().unwrap_or(kind);
                                    app.automation.hits = Hits::Idle;
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .child(
                        div().flex_1().min_w(px(240.0)).child(
                            TextField::new(&self.automation.add)
                                .leading(Icon::Search)
                                .placeholder(placeholder)
                                .on_submit(submit),
                        ),
                    )
                    .child(
                        Button::new("auto-submit", action)
                            .primary()
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.submit_want(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(fine(
                match kind {
                    WantKind::Release => t!("auto-release-hint"),
                    WantKind::Artist => t!("auto-artist-hint"),
                    WantKind::ListenBrainz => t!("auto-listenbrainz-hint"),
                    WantKind::LastFm => t!("auto-lastfm-hint"),
                    WantKind::Query => t!("auto-query-hint"),
                },
                t,
            ));

        let hits: Option<AnyElement> = match &self.automation.hits {
            Hits::Idle => None,
            Hits::Searching => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(crate::widgets::Spinner::new("auto-mb-spin", 16.0, t.muted))
                    .child(fine(t!("auto-mb-searching"), t))
                    .into_any_element(),
            ),
            Hits::Failed(error) => Some(
                Banner::new(Tone::Bad, Icon::XCircle)
                    .child(t!("auto-mb-failed", error = error.clone()))
                    .into_any_element(),
            ),
            Hits::Found(_, hits) if hits.is_empty() => {
                Some(fine(t!("auto-mb-none"), t).into_any_element())
            }
            Hits::Found(kind, hits) => {
                let mut list = div().flex().flex_col();
                for (i, hit) in hits.iter().enumerate() {
                    list = list.child(self.hit_row(i, *kind, hit, t, cx));
                }
                Some(card(t).child(list).into_any_element())
            }
        };

        let mut wants = div().flex().flex_col();
        for want in &self.automation.wants {
            wants = wants.child(want_row(want, &self.automation.wants, t, cx));
        }
        let wants_block = if self.automation.wants.is_empty() {
            div()
                .py(px(24.0))
                .child(
                    EmptyState::new(t!("auto-wants-empty-title"))
                        .lyre()
                        .body(t!("auto-wants-empty-body")),
                )
                .into_any_element()
        } else {
            card(t).child(wants).into_any_element()
        };
        let page = div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(form)
            .children(hits)
            .child(div().child(caps(t!("auto-tab-wants"), t)))
            .child(wants_block);
        scroll_area("auto-wants", page)
    }

    fn hit_row(
        &self,
        i: usize,
        kind: WantKind,
        hit: &MusicBrainzHit,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let wanted = self
            .automation
            .wants
            .iter()
            .any(|want| want.kind == kind && want.target == hit.mbid);
        let mbid = hit.mbid.clone();
        let detail = [
            hit.artist.clone(),
            hit.date.clone(),
            hit.country.clone(),
            hit.format.clone(),
            if hit.tracks > 0 {
                t!("auto-tracks", n = i64::from(hit.tracks))
            } else {
                String::new()
            },
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(t.border_soft)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .serif()
                            .text_size(px(size::MD))
                            .text_color(t.fg)
                            .truncate()
                            .child(hit.title.clone()),
                    )
                    .child(fine(detail, t).truncate()),
            )
            .child(
                div()
                    .num()
                    .text_size(px(size::XS))
                    .text_color(t.meta)
                    .child(format!("{}%", hit.score)),
            )
            .child(if wanted {
                Badge::new(t!("auto-wanted"))
                    .tone(Tone::Ok)
                    .dot()
                    .into_any_element()
            } else {
                Button::new(("auto-hit", i), t!("auto-want-it"))
                    .small()
                    .icon(Icon::Plus)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.send(Command::AddWant {
                            kind,
                            target: mbid.clone(),
                        });
                        cx.notify();
                    }))
                    .into_any_element()
            })
    }
}

/// `3 of 12 MB`-style progress of the running download, or the way the stage reads.
fn status_line(job: &JobInfo) -> String {
    match job.stage {
        JobStage::Downloading if job.total > 0 => {
            format!("{} / {}", fmt::bytes(job.bytes), fmt::bytes(job.total))
        }
        JobStage::Failed | JobStage::Cancelled => job.error.clone().unwrap_or_default(),
        JobStage::Done => job.finished_at.map(fmt::date).unwrap_or_default(),
        _ => String::new(),
    }
}

/// The vertical string of the seven stages.
fn descent(job: &JobInfo, t: &Theme) -> Div {
    const ROW: f32 = 30.0;
    let marks = marks(job);
    let mut col = div().flex().flex_col();
    for (i, mark) in marks.iter().enumerate() {
        let lit = |on: bool| if on { t.accent } else { t.string_track };
        let (dot_color, side) = match mark {
            Mark::Done => (t.accent, 8.0),
            Mark::Running => (t.accent, 12.0),
            Mark::Failed => (t.danger, 10.0),
            Mark::Pending => (t.string_track, 8.0),
        };
        let mut gutter = div().relative().flex_none().w(px(20.0)).h(px(ROW));
        if i > 0 {
            gutter = gutter.child(
                div()
                    .absolute()
                    .left(px(9.0))
                    .top_0()
                    .h(px(ROW / 2.0))
                    .w(px(2.0))
                    .bg(lit(marks[i - 1] == Mark::Done)),
            );
        }
        if i + 1 < STEPS {
            gutter = gutter.child(
                div()
                    .absolute()
                    .left(px(9.0))
                    .top(px(ROW / 2.0))
                    .bottom_0()
                    .w(px(2.0))
                    .bg(lit(*mark == Mark::Done)),
            );
        }
        gutter = gutter
            .when(*mark == Mark::Running, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(px(10.0 - 9.0))
                        .top(px(ROW / 2.0 - 9.0))
                        .size(px(18.0))
                        .rounded_full()
                        .bg(t.accent_tint),
                )
            })
            .child(
                div()
                    .absolute()
                    .left(px(10.0 - side / 2.0))
                    .top(px(ROW / 2.0 - side / 2.0))
                    .size(px(side))
                    .rounded_full()
                    .bg(dot_color),
            );
        let word_color = match mark {
            Mark::Pending => t.muted,
            Mark::Failed => t.danger,
            _ => t.fg,
        };
        let running_note = (*mark == Mark::Running && i == 2 && job.total > 0)
            .then(|| format!("{} · {}", status_line(job), pct(job)));
        let mark_icon = match mark {
            Mark::Done => Some(Icon::Check),
            Mark::Failed => Some(Icon::XCircle),
            _ => None,
        };
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .h(px(ROW))
                .child(gutter)
                .child(
                    div()
                        .text_size(px(size::BASE))
                        .when(*mark == Mark::Running, |el| el.medium())
                        .text_color(word_color)
                        .child(step_word(i)),
                )
                .children(mark_icon.map(|ic| {
                    icon(
                        ic,
                        14.0,
                        if *mark == Mark::Failed {
                            t.danger
                        } else {
                            t.success
                        },
                    )
                }))
                .children(running_note.map(|note| {
                    div()
                        .num()
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(note)
                })),
        );
    }
    col
}

/// `text` with a place to break after each slash, `?`, `&` and `=`, so a long address wraps
/// instead of running out of its pane.
fn breakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for c in text.chars() {
        out.push(c);
        if matches!(c, '/' | '?' | '&' | '=' | ',') {
            out.push('\u{200b}');
        }
    }
    out
}

/// `27%` of the running download.
fn pct(job: &JobInfo) -> String {
    let done = job
        .bytes
        .saturating_mul(100)
        .checked_div(job.total)
        .map_or(0, |percent| percent.min(100));
    format!("{done}%")
}

/// The card that says why the first candidate is first: what each criterion saw and gave.
fn why_first(top: &CandidateInfo, t: &Theme) -> Div {
    let mut rows = div().flex().flex_col();
    for point in &top.reasons {
        let color = if point.points < 0 { t.danger } else { t.fg };
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .py(px(4.0))
                .border_b_1()
                .border_color(t.border_soft)
                .child(
                    div()
                        .w(px(96.0))
                        .flex_none()
                        .text_size(px(size::SM))
                        .medium()
                        .text_color(t.fg_2)
                        .child(criterion_word(&point.criterion)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(size::SM))
                        .text_color(t.muted)
                        .child(point.detail.clone()),
                )
                .child(
                    div()
                        .num()
                        .text_size(px(size::SM))
                        .text_color(color)
                        .child(format!("{:+}", point.points)),
                ),
        );
    }
    card(t)
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .child(
            div()
                .serif()
                .text_size(px(size::MD))
                .text_color(t.fg)
                .child(t!("auto-why-first", user = top.user.clone())),
        )
        .child(rows)
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .text_size(px(size::SM))
                .text_color(t.fg)
                .child(div().text_color(t.muted).child(t!("auto-score")))
                .child(div().num().medium().child(top.score.to_string())),
        )
}

/// Every candidate with its rank, the best usable one inset in brass.
fn candidate_table(candidates: &[CandidateInfo], top: Option<u32>, t: &Theme) -> Div {
    let head = div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(t.border)
        .child(div().w(px(32.0)).flex_none())
        .child(div().flex_1().child(caps(t!("auto-col-source"), t)))
        .child(
            div()
                .w(px(100.0))
                .flex_none()
                .child(caps(t!("auto-col-format"), t)),
        )
        .child(
            div()
                .w(px(48.0))
                .flex_none()
                .flex()
                .justify_end()
                .child(caps(t!("auto-col-tracks"), t)),
        )
        .child(
            div()
                .w(px(64.0))
                .flex_none()
                .flex()
                .justify_end()
                .child(caps(t!("auto-col-length"), t)),
        )
        .child(
            div()
                .w(px(48.0))
                .flex_none()
                .flex()
                .justify_end()
                .child(caps(t!("auto-col-score"), t)),
        );
    let mut rows = div().flex().flex_col();
    for candidate in candidates {
        let first = Some(candidate.rank) == top;
        let rejected = candidate.rejected.is_some();
        let failed = candidate.state == CandidateState::Failed;
        let dim = rejected || failed;
        let length: u32 = candidate.files.iter().filter_map(|f| f.duration).sum();
        let name_color = if dim { t.muted } else { t.fg };
        let note = candidate
            .rejected
            .as_ref()
            .map(|reason| {
                (
                    Icon::Ban,
                    t.muted,
                    t!("auto-rejected", reason = reason.clone()),
                )
            })
            .or_else(|| {
                candidate.failure.as_ref().map(|failure| {
                    (
                        Icon::XCircle,
                        t.danger,
                        t!("auto-cand-failed", reason = failure.clone()),
                    )
                })
            });
        let state = match candidate.state {
            CandidateState::Downloading => {
                Some(Badge::new(t!("auto-cand-downloading")).tone(Tone::Ok).dot())
            }
            CandidateState::Chosen => Some(Badge::new(t!("auto-cand-chosen")).tone(Tone::Ok)),
            _ => None,
        };
        rows = rows.child(
            div()
                .relative()
                .flex()
                .items_start()
                .gap(px(12.0))
                .px(px(12.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(t.border_soft)
                .when(first, |el| {
                    el.bg(t.accent_tint).child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(4.0))
                            .bottom(px(4.0))
                            .w(px(2.0))
                            .rounded(px(1.0))
                            .bg(t.accent),
                    )
                })
                .child(
                    div()
                        .w(px(32.0))
                        .flex_none()
                        .serif()
                        .text_size(px(size::LG))
                        .text_color(if first { t.accent_on } else { t.meta })
                        .child(candidate.rank.to_string()),
                )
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
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .medium()
                                        .text_size(px(size::SM))
                                        .text_color(name_color)
                                        .truncate()
                                        .child(candidate.user.clone()),
                                )
                                .children(state),
                        )
                        .child(
                            div()
                                .mono()
                                .text_size(px(size::XS))
                                .text_color(t.muted)
                                .truncate()
                                .child(fmt::folder_name(&candidate.directory).to_owned()),
                        )
                        .children(note.map(|(ic, color, text)| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(size::XS))
                                .text_color(color)
                                .child(icon(ic, 13.0, color))
                                .child(div().child(text))
                        })),
                )
                .child(
                    div()
                        .w(px(100.0))
                        .flex_none()
                        .num()
                        .text_size(px(size::SM))
                        .text_color(name_color)
                        .child(format_of(candidate)),
                )
                .child(
                    div()
                        .w(px(48.0))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .num()
                        .text_size(px(size::SM))
                        .text_color(name_color)
                        .child(candidate.files.len().to_string()),
                )
                .child(
                    div()
                        .w(px(64.0))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .num()
                        .text_size(px(size::SM))
                        .text_color(name_color)
                        .child(if length > 0 {
                            fmt::duration(length)
                        } else {
                            String::new()
                        }),
                )
                .child(
                    div()
                        .w(px(48.0))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .num()
                        .medium()
                        .text_size(px(size::SM))
                        .text_color(name_color)
                        .child(candidate.score.to_string()),
                ),
        );
    }
    card(t)
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(head)
        .child(rows)
}

/// A want: what it is, where it stands, a switch to pause it and a button to drop it.
fn want_row(
    want: &WantInfo,
    all: &[WantInfo],
    t: &Theme,
    cx: &mut Context<OrfApp>,
) -> impl IntoElement {
    let id = want.id;
    let enabled = want.enabled;
    let (kind_icon, kind_word) = match want.kind {
        WantKind::Release => (Icon::Music, t!("auto-kind-release")),
        WantKind::Artist => (Icon::UserCircle, t!("auto-kind-artist")),
        WantKind::ListenBrainz => (Icon::Heart, t!("auto-kind-listenbrainz")),
        WantKind::LastFm => (Icon::Heart, t!("auto-kind-lastfm")),
        WantKind::Query => (Icon::Search, t!("auto-kind-query")),
    };
    let from = want
        .parent_id
        .and_then(|parent| all.iter().find(|w| w.id == parent))
        .map(|artist| t!("auto-from-artist", artist = artist.title.clone()));
    let state = if let Some(at) = want.fulfilled_at {
        (
            Icon::CheckCircle,
            t.success,
            t!("auto-want-fulfilled", date = fmt::date(at)),
        )
    } else if !enabled {
        (Icon::Pause, t.muted, t!("auto-want-paused"))
    } else if let Some(at) = want.checked_at {
        (
            Icon::Clock,
            t.muted,
            t!("auto-want-checked", date = fmt::date(at)),
        )
    } else {
        (Icon::Hourglass, t.muted, t!("auto-want-waiting"))
    };
    let title = if want.title.is_empty() {
        want.target.clone()
    } else {
        want.title.clone()
    };
    let sub = [
        Some(byline(&want.artist, &want.date)).filter(|s| !s.is_empty()),
        from,
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(t.border_soft)
        .child(icon(kind_icon, 18.0, t.muted))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .serif()
                        .text_size(px(size::MD))
                        .text_color(if enabled { t.fg } else { t.muted })
                        .truncate()
                        .child(title),
                )
                .when(!sub.is_empty(), |el| el.child(fine(sub, t).truncate()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(size::XS))
                        .text_color(state.1)
                        .child(icon(state.0, 13.0, state.1))
                        .child(div().child(state.2)),
                ),
        )
        .child(Badge::new(kind_word).tone(Tone::Plain))
        .child(
            Switch::new(("auto-want-on", id as usize), enabled).on_click(cx.listener(
                move |app, _, _, _| {
                    app.send(Command::SetWantEnabled {
                        id,
                        enabled: !enabled,
                    });
                },
            )),
        )
        .child(
            IconButton::new(("auto-want-del", id as usize), Icon::Trash)
                .small()
                .tooltip(t!("auto-want-remove"))
                .on_click(cx.listener(move |app, _, _, _| {
                    app.send(Command::RemoveWant { id });
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(stage: JobStage) -> JobInfo {
        JobInfo {
            id: 1,
            want_id: 1,
            kind: WantKind::Release,
            title: "Dummy".into(),
            artist: "Portishead".into(),
            date: "1994-08-22".into(),
            stage,
            candidate: None,
            bytes: 0,
            total: 0,
            error: None,
            library_dir: None,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
        }
    }

    #[test]
    fn the_running_stage_has_the_bead_and_the_ones_before_it_are_lit() {
        let marks = marks(&job(JobStage::Verifying));
        assert_eq!(
            marks,
            [
                Mark::Done,
                Mark::Done,
                Mark::Done,
                Mark::Running,
                Mark::Pending,
                Mark::Pending,
                Mark::Pending
            ]
        );
    }

    #[test]
    fn a_finished_job_is_lit_through_and_a_queued_one_is_not() {
        assert_eq!(marks(&job(JobStage::Done)), [Mark::Done; STEPS]);
        assert_eq!(marks(&job(JobStage::Queued)), [Mark::Pending; STEPS]);
        assert!((fraction(&job(JobStage::Done)) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_failed_job_marks_where_it_stopped() {
        let mut searched = job(JobStage::Failed);
        assert_eq!(marks(&searched)[0], Mark::Failed);
        searched.candidate = Some(1);
        searched.total = 100;
        searched.bytes = 40;
        let marks = marks(&searched);
        assert_eq!(&marks[..2], &[Mark::Done, Mark::Done]);
        assert_eq!(marks[2], Mark::Failed);
        assert!(marks[3..].iter().all(|m| *m == Mark::Pending));
    }

    #[test]
    fn a_download_moves_the_string_by_its_bytes() {
        let mut downloading = job(JobStage::Downloading);
        downloading.candidate = Some(1);
        downloading.total = 200;
        downloading.bytes = 100;
        assert!((fraction(&downloading) - 2.5 / 7.0).abs() < 1e-6);
    }

    #[test]
    fn musicbrainz_ids_and_addresses_add_without_a_search() {
        assert!(is_mbid("5b11f4ce-a62d-471e-81fc-a69a8278c7da"));
        assert!(is_mbid(
            "https://musicbrainz.org/release/5b11f4ce-a62d-471e-81fc-a69a8278c7da"
        ));
        assert!(!is_mbid("portishead dummy"));
        assert!(!is_mbid("5b11f4ce-a62d-471e-81fc"));
    }

    #[test]
    fn the_top_candidate_is_the_best_ranked_one_that_can_be_used() {
        let candidate = |rank, rejected: Option<&str>, state| CandidateInfo {
            rank,
            user: format!("user{rank}"),
            directory: String::new(),
            files: Vec::new(),
            score: 10,
            reasons: Vec::new(),
            rejected: rejected.map(str::to_owned),
            state,
            failure: None,
        };
        let all = [
            candidate(1, Some("22 ≠ 9 tracks"), CandidateState::Pending),
            candidate(2, None, CandidateState::Failed),
            candidate(3, None, CandidateState::Pending),
            candidate(4, None, CandidateState::Pending),
        ];
        assert_eq!(top_usable(&all).map(|c| c.rank), Some(3));
    }

    #[test]
    fn a_long_address_may_break_after_its_separators() {
        assert_eq!(breakable("a/b?c=d"), "a/\u{200b}b?\u{200b}c=\u{200b}d");
        assert_eq!(breakable("plain"), "plain");
    }

    #[test]
    fn a_byline_leaves_out_what_is_missing() {
        assert_eq!(byline("Portishead", "1994-08-22"), "Portishead · 1994");
        assert_eq!(byline("Portishead", ""), "Portishead");
        assert_eq!(byline("", "1994"), "1994");
    }
}
