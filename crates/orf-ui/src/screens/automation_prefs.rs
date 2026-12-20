// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Automation" page of the preferences: the `[automation]` section of the settings.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, Context, Div, IntoElement, ParentElement, Styled, div};
use orf_api::naming::NAMING_PRESETS;

use super::prefs::{field, note, section_title, split};
use crate::app::{OrfApp, act_on_index};
use crate::model::{AutomationPrefs, MpdPrefs, OnConflict, SubsonicPrefs};
use crate::t;
use crate::theme::Theme;
use crate::widgets::{
    Badge, Button, Icon, IconButton, InputField, SecretField, Segmented, Switch, TextField, Tone,
};

/// What the page edits besides its switches: a field for each text and number, and one row for
/// each server to tell about an import.
pub struct AutomationForm {
    library_dir: InputField,
    staging_dir: InputField,
    naming: InputField,
    queries: InputField,
    excluded: InputField,
    formats: InputField,
    min_bitrate: InputField,
    tolerance: InputField,
    max_candidates: InputField,
    stall_minutes: InputField,
    retry_hours: InputField,
    search_interval: InputField,
    search_timeout: InputField,
    acoustid: SecretField,
    discogs: SecretField,
    cover_min: InputField,
    cover_max: InputField,
    max_genres: InputField,
    musicbrainz_url: InputField,
    artist_hours: InputField,
    release_types: InputField,
    loved_hours: InputField,
    loved_limit: InputField,
    listenbrainz_url: InputField,
    lastfm_url: InputField,
    lastfm_key: SecretField,
    mpd: Vec<MpdRow>,
    subsonic: Vec<SubsonicRow>,
}

struct MpdRow {
    address: InputField,
    password: SecretField,
    music_dir: InputField,
}

struct SubsonicRow {
    url: InputField,
    username: InputField,
    password: SecretField,
}

impl MpdRow {
    fn new(target: &MpdPrefs, cx: &mut gpui::App) -> Self {
        let row = Self {
            address: InputField::new(cx),
            password: SecretField::new(cx),
            music_dir: InputField::new(cx),
        };
        row.address.set_text(&target.address, cx);
        row.password
            .set_text(target.password.as_deref().unwrap_or_default(), cx);
        row.music_dir
            .set_text(target.music_dir.as_deref().unwrap_or_default(), cx);
        row
    }

    fn collect(&self, cx: &gpui::App) -> MpdPrefs {
        MpdPrefs {
            address: self.address.text(cx).trim().to_owned(),
            password: some(&self.password.text()),
            music_dir: some(self.music_dir.text(cx).trim()),
        }
    }
}

impl SubsonicRow {
    fn new(target: &SubsonicPrefs, cx: &mut gpui::App) -> Self {
        let row = Self {
            url: InputField::new(cx),
            username: InputField::new(cx),
            password: SecretField::new(cx),
        };
        row.url.set_text(&target.url, cx);
        row.username.set_text(&target.username, cx);
        row.password.set_text(&target.password, cx);
        row
    }

    fn collect(&self, cx: &gpui::App) -> SubsonicPrefs {
        SubsonicPrefs {
            url: self.url.text(cx).trim().to_owned(),
            username: self.username.text(cx).trim().to_owned(),
            password: self.password.text(),
        }
    }
}

/// `None` for an empty text.
fn some(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

impl AutomationForm {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            library_dir: InputField::new(cx),
            staging_dir: InputField::new(cx),
            naming: InputField::new(cx),
            queries: InputField::new(cx),
            excluded: InputField::new(cx),
            formats: InputField::new(cx),
            min_bitrate: InputField::new(cx),
            tolerance: InputField::new(cx),
            max_candidates: InputField::new(cx),
            stall_minutes: InputField::new(cx),
            retry_hours: InputField::new(cx),
            search_interval: InputField::new(cx),
            search_timeout: InputField::new(cx),
            acoustid: SecretField::new(cx),
            discogs: SecretField::new(cx),
            cover_min: InputField::new(cx),
            cover_max: InputField::new(cx),
            max_genres: InputField::new(cx),
            musicbrainz_url: InputField::new(cx),
            artist_hours: InputField::new(cx),
            release_types: InputField::new(cx),
            loved_hours: InputField::new(cx),
            loved_limit: InputField::new(cx),
            listenbrainz_url: InputField::new(cx),
            lastfm_url: InputField::new(cx),
            lastfm_key: SecretField::new(cx),
            mpd: Vec::new(),
            subsonic: Vec::new(),
        }
    }

    /// Fills the form from the saved settings.
    pub fn load(&mut self, a: &AutomationPrefs, cx: &mut gpui::App) {
        self.library_dir
            .set_text(a.library_dir.as_deref().unwrap_or_default(), cx);
        self.staging_dir
            .set_text(a.staging_dir.as_deref().unwrap_or_default(), cx);
        self.naming.set_text(&a.naming, cx);
        self.queries.set_text(&a.queries.join(", "), cx);
        self.excluded.set_text(&a.excluded_phrases.join(", "), cx);
        self.formats.set_text(&a.formats.join(", "), cx);
        self.min_bitrate.set_text(&a.min_bitrate.to_string(), cx);
        self.tolerance
            .set_text(&a.duration_tolerance_secs.to_string(), cx);
        self.max_candidates
            .set_text(&a.max_candidates.to_string(), cx);
        self.stall_minutes
            .set_text(&a.stall_minutes.to_string(), cx);
        self.retry_hours.set_text(&a.retry_hours.to_string(), cx);
        self.search_interval
            .set_text(&a.search_interval_secs.to_string(), cx);
        self.search_timeout
            .set_text(&a.search_timeout_secs.to_string(), cx);
        self.acoustid.set_text(&a.acoustid_key, cx);
        self.discogs.set_text(&a.discogs_token, cx);
        self.cover_min.set_text(&a.cover_min_px.to_string(), cx);
        self.cover_max.set_text(&a.cover_max_px.to_string(), cx);
        self.max_genres.set_text(&a.max_genres.to_string(), cx);
        self.musicbrainz_url.set_text(&a.musicbrainz_url, cx);
        self.artist_hours
            .set_text(&a.artist_check_hours.to_string(), cx);
        self.release_types
            .set_text(&a.artist_release_types.join(", "), cx);
        self.loved_hours
            .set_text(&a.loved_check_hours.to_string(), cx);
        self.loved_limit.set_text(&a.loved_limit.to_string(), cx);
        self.listenbrainz_url.set_text(&a.listenbrainz_url, cx);
        self.lastfm_url.set_text(&a.lastfm_url, cx);
        self.lastfm_key.set_text(&a.lastfm_api_key, cx);
        self.mpd = a.mpd.iter().map(|t| MpdRow::new(t, cx)).collect();
        self.subsonic = a
            .opensubsonic
            .iter()
            .map(|t| SubsonicRow::new(t, cx))
            .collect();
    }

    /// The settings the form describes; `base` holds what it has no field for (the switches and
    /// the conflict rule).
    pub fn collect(&self, base: &AutomationPrefs, cx: &gpui::App) -> AutomationPrefs {
        let mut a = base.clone();
        let number = |f: &InputField, keep: u64| f.text(cx).trim().parse::<u64>().unwrap_or(keep);
        let small = |f: &InputField, keep: u32| f.text(cx).trim().parse::<u32>().unwrap_or(keep);
        a.library_dir = some(self.library_dir.text(cx).trim());
        a.staging_dir = some(self.staging_dir.text(cx).trim());
        if let Some(naming) = some(self.naming.text(cx).trim()) {
            a.naming = naming;
        }
        a.queries = split(&self.queries.text(cx));
        a.excluded_phrases = split(&self.excluded.text(cx));
        a.formats = split(&self.formats.text(cx))
            .into_iter()
            .map(|format| format.to_lowercase())
            .collect();
        a.min_bitrate = small(&self.min_bitrate, a.min_bitrate);
        a.duration_tolerance_secs = small(&self.tolerance, a.duration_tolerance_secs);
        a.max_candidates = small(&self.max_candidates, a.max_candidates);
        a.stall_minutes = number(&self.stall_minutes, a.stall_minutes);
        a.retry_hours = number(&self.retry_hours, a.retry_hours);
        a.search_interval_secs = number(&self.search_interval, a.search_interval_secs);
        a.search_timeout_secs = number(&self.search_timeout, a.search_timeout_secs);
        a.acoustid_key = self.acoustid.text().trim().to_owned();
        a.discogs_token = self.discogs.text().trim().to_owned();
        a.cover_min_px = small(&self.cover_min, a.cover_min_px);
        a.cover_max_px = small(&self.cover_max, a.cover_max_px);
        a.max_genres = small(&self.max_genres, a.max_genres);
        a.musicbrainz_url = self.musicbrainz_url.text(cx).trim().to_owned();
        a.artist_check_hours = number(&self.artist_hours, a.artist_check_hours);
        a.artist_release_types = split(&self.release_types.text(cx))
            .into_iter()
            .map(|kind| kind.to_lowercase())
            .collect();
        a.loved_check_hours = number(&self.loved_hours, a.loved_check_hours);
        a.loved_limit = small(&self.loved_limit, a.loved_limit);
        a.listenbrainz_url = self.listenbrainz_url.text(cx).trim().to_owned();
        a.lastfm_url = self.lastfm_url.text(cx).trim().to_owned();
        a.lastfm_api_key = self.lastfm_key.text().trim().to_owned();
        a.mpd = self.mpd.iter().map(|row| row.collect(cx)).collect();
        a.opensubsonic = self.subsonic.iter().map(|row| row.collect(cx)).collect();
        a
    }
}

impl OrfApp {
    fn automation_switch(
        &self,
        id: &'static str,
        on: bool,
        pick: fn(&mut AutomationPrefs) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id, on).on_click(cx.listener(move |app, _, _, cx| {
            let flag = pick(&mut app.prefs_view.draft.automation);
            *flag = !*flag;
            cx.notify();
        }))
    }

    pub(crate) fn pref_automation(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let draft = self.prefs_view.draft.automation.clone();
        let form = &self.prefs_view.automation;
        let path = |f: &InputField| {
            TextField::new(f)
                .width(380.0)
                .mono()
                .leading(Icon::FolderOpen)
        };
        let number = |f: &InputField, unit: String| {
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(TextField::new(f).width(90.0).mono())
                .when(!unit.is_empty(), |el| {
                    el.child(div().text_color(t.muted).child(unit))
                })
        };
        let conflict = Segmented::new(
            "automation-conflict",
            OnConflict::ALL
                .iter()
                .position(|c| *c == draft.on_conflict)
                .unwrap_or(0),
        )
        .item(t!("auto-conflict-rename"), None)
        .item(t!("auto-conflict-overwrite"), None)
        .item(t!("auto-conflict-skip"), None)
        .on_select(act_on_index(cx, |app, i, _, cx| {
            if let Some(choice) = OnConflict::ALL.get(i) {
                app.prefs_view.draft.automation.on_conflict = *choice;
            }
            cx.notify();
        }));

        let presets =
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(NAMING_PRESETS.iter().enumerate().map(|(index, preset)| {
                    Button::new(("auto-naming-preset", index), preset.name)
                        .small()
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.prefs_view.automation.naming.set_text(preset.script, cx);
                            cx.notify();
                        }))
                }));

        let enabled = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(self.automation_switch("auto-enabled", draft.enabled, |a| &mut a.enabled, cx))
            .child(
                Badge::new(if draft.enabled {
                    t!("auto-on")
                } else {
                    t!("auto-off")
                })
                .tone(if draft.enabled { Tone::Ok } else { Tone::Plain })
                .dot(),
            );

        let general = div()
            .flex()
            .flex_col()
            .child(section_title(t!("auto-general"), t))
            .child(note(t!("auto-general-note"), t))
            .child(field(
                t!("auto-enabled"),
                t!("auto-enabled-hint"),
                enabled,
                t,
            ))
            .child(field(
                t!("auto-library-dir"),
                t!("auto-library-dir-hint"),
                path(&form.library_dir),
                t,
            ))
            .child(field(
                t!("auto-staging-dir"),
                t!("auto-staging-dir-hint"),
                path(&form.staging_dir),
                t,
            ))
            .child(field(
                t!("auto-naming"),
                t!("auto-naming-hint"),
                TextField::new(&form.naming).width(380.0).mono(),
                t,
            ))
            .child(field(
                t!("auto-naming-presets"),
                t!("auto-naming-presets-hint"),
                presets,
                t,
            ))
            .child(field(
                t!("auto-conflict"),
                t!("auto-conflict-hint"),
                div().w(px(300.0)).child(conflict),
                t,
            ));

        let search = div()
            .flex()
            .flex_col()
            .child(section_title(t!("auto-search"), t))
            .child(field(
                t!("auto-queries"),
                t!("auto-queries-hint"),
                TextField::new(&form.queries).width(380.0).mono(),
                t,
            ))
            .child(field(
                t!("auto-excluded"),
                t!("auto-excluded-hint"),
                TextField::new(&form.excluded).width(380.0),
                t,
            ))
            .child(field(
                t!("auto-formats"),
                t!("auto-formats-hint"),
                TextField::new(&form.formats).width(380.0).mono(),
                t,
            ))
            .child(field(
                t!("auto-min-bitrate"),
                t!("auto-min-bitrate-hint"),
                number(&form.min_bitrate, "kbit/s".to_owned()),
                t,
            ))
            .child(field(
                t!("auto-tolerance"),
                t!("auto-tolerance-hint"),
                number(&form.tolerance, t!("auto-unit-seconds")),
                t,
            ))
            .child(field(
                t!("auto-max-candidates"),
                t!("auto-max-candidates-hint"),
                number(&form.max_candidates, String::new()),
                t,
            ))
            .child(field(
                t!("auto-stall"),
                t!("auto-stall-hint"),
                number(&form.stall_minutes, t!("auto-unit-minutes")),
                t,
            ))
            .child(field(
                t!("auto-retry-after"),
                t!("auto-retry-after-hint"),
                number(&form.retry_hours, t!("auto-unit-hours")),
                t,
            ))
            .child(field(
                t!("auto-search-interval"),
                t!("auto-search-interval-hint"),
                number(&form.search_interval, t!("auto-unit-seconds")),
                t,
            ))
            .child(field(
                t!("auto-search-timeout"),
                t!("auto-search-timeout-hint"),
                number(&form.search_timeout, t!("auto-unit-seconds")),
                t,
            ));

        let checks = div()
            .flex()
            .flex_col()
            .child(section_title(t!("auto-checks"), t))
            .child(field(
                t!("auto-verify"),
                t!("auto-verify-hint"),
                self.automation_switch(
                    "auto-verify",
                    draft.verify_decode,
                    |a| &mut a.verify_decode,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("auto-spectrum"),
                t!("auto-spectrum-hint"),
                self.automation_switch(
                    "auto-spectrum",
                    draft.verify_spectrum,
                    |a| &mut a.verify_spectrum,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("auto-replaygain"),
                t!("auto-replaygain-hint"),
                self.automation_switch(
                    "auto-replaygain",
                    draft.replaygain,
                    |a| &mut a.replaygain,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("auto-replaygain-overwrite"),
                t!("auto-replaygain-overwrite-hint"),
                self.automation_switch(
                    "auto-replaygain-overwrite",
                    draft.replaygain_overwrite,
                    |a| &mut a.replaygain_overwrite,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("auto-acoustid"),
                t!("auto-acoustid-hint"),
                TextField::new(form.acoustid.input())
                    .width(380.0)
                    .mono()
                    .leading(Icon::Key),
                t,
            ))
            .child(field(
                t!("auto-cover"),
                t!("auto-cover-hint"),
                self.automation_switch("auto-cover", draft.cover_art, |a| &mut a.cover_art, cx),
                t,
            ))
            .child(field(
                t!("auto-cover-min"),
                t!("auto-cover-min-hint"),
                number(&form.cover_min, t!("auto-unit-pixels")),
                t,
            ))
            .child(field(
                t!("auto-cover-max"),
                t!("auto-cover-max-hint"),
                number(&form.cover_max, t!("auto-unit-pixels")),
                t,
            ))
            .child(field(
                t!("auto-discogs"),
                t!("auto-discogs-hint"),
                TextField::new(form.discogs.input())
                    .width(380.0)
                    .mono()
                    .leading(Icon::Key),
                t,
            ))
            .child(field(
                t!("auto-genres"),
                t!("auto-genres-hint"),
                self.automation_switch("auto-genres", draft.genres, |a| &mut a.genres, cx),
                t,
            ))
            .child(field(
                t!("auto-max-genres"),
                t!("auto-max-genres-hint"),
                number(&form.max_genres, t!("auto-unit-genres")),
                t,
            ))
            .child(field(
                t!("auto-identify"),
                t!("auto-identify-hint"),
                self.automation_switch(
                    "auto-identify",
                    draft.identify_queries,
                    |a| &mut a.identify_queries,
                    cx,
                ),
                t,
            ))
            .child(field(
                t!("auto-mb-url"),
                t!("auto-mb-url-hint"),
                TextField::new(&form.musicbrainz_url).width(380.0).mono(),
                t,
            ));

        let artists = div()
            .flex()
            .flex_col()
            .child(section_title(t!("auto-artists"), t))
            .child(field(
                t!("auto-artist-hours"),
                t!("auto-artist-hours-hint"),
                number(&form.artist_hours, t!("auto-unit-hours")),
                t,
            ))
            .child(field(
                t!("auto-release-types"),
                t!("auto-release-types-hint"),
                TextField::new(&form.release_types).width(380.0).mono(),
                t,
            ));

        let loved = div()
            .flex()
            .flex_col()
            .child(section_title(t!("auto-loved"), t))
            .child(note(t!("auto-loved-note"), t))
            .child(field(
                t!("auto-loved-hours"),
                t!("auto-loved-hours-hint"),
                number(&form.loved_hours, t!("auto-unit-hours")),
                t,
            ))
            .child(field(
                t!("auto-loved-limit"),
                t!("auto-loved-limit-hint"),
                number(&form.loved_limit, String::new()),
                t,
            ))
            .child(field(
                t!("auto-listenbrainz-url"),
                t!("auto-service-url-hint"),
                TextField::new(&form.listenbrainz_url).width(380.0).mono(),
                t,
            ))
            .child(field(
                t!("auto-lastfm-url"),
                t!("auto-service-url-hint"),
                TextField::new(&form.lastfm_url).width(380.0).mono(),
                t,
            ))
            .child(field(
                t!("auto-lastfm-key"),
                t!("auto-lastfm-key-hint"),
                TextField::new(form.lastfm_key.input())
                    .width(380.0)
                    .mono()
                    .leading(Icon::Key),
                t,
            ));

        let mut mpd = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title(t!("auto-mpd"), t))
            .child(note(t!("auto-mpd-note"), t));
        for (i, row) in form.mpd.iter().enumerate() {
            mpd = mpd.child(target_row(
                ("auto-mpd-del", i),
                [
                    (
                        t!("auto-mpd-address"),
                        TextField::new(&row.address).width(220.0).mono(),
                    ),
                    (
                        t!("auto-password"),
                        TextField::new(row.password.input()).width(160.0).mono(),
                    ),
                    (
                        t!("auto-mpd-music-dir"),
                        TextField::new(&row.music_dir).width(260.0).mono(),
                    ),
                ],
                t,
                cx.listener(move |app, _, _, cx| {
                    if i < app.prefs_view.automation.mpd.len() {
                        app.prefs_view.automation.mpd.remove(i);
                    }
                    cx.notify();
                }),
            ));
        }
        mpd = mpd.child(
            div().child(
                Button::new("auto-mpd-add", t!("auto-mpd-add"))
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, _, cx| {
                        let row = MpdRow::new(&MpdPrefs::default(), cx);
                        app.prefs_view.automation.mpd.push(row);
                        cx.notify();
                    })),
            ),
        );

        let mut subsonic = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(section_title(t!("auto-subsonic"), t))
            .child(note(t!("auto-subsonic-note"), t));
        for (i, row) in form.subsonic.iter().enumerate() {
            subsonic = subsonic.child(target_row(
                ("auto-subsonic-del", i),
                [
                    (
                        t!("auto-subsonic-url"),
                        TextField::new(&row.url).width(260.0).mono(),
                    ),
                    (
                        t!("auto-subsonic-user"),
                        TextField::new(&row.username).width(150.0),
                    ),
                    (
                        t!("auto-password"),
                        TextField::new(row.password.input()).width(160.0).mono(),
                    ),
                ],
                t,
                cx.listener(move |app, _, _, cx| {
                    if i < app.prefs_view.automation.subsonic.len() {
                        app.prefs_view.automation.subsonic.remove(i);
                    }
                    cx.notify();
                }),
            ));
        }
        subsonic = subsonic.child(
            div().child(
                Button::new("auto-subsonic-add", t!("auto-subsonic-add"))
                    .icon(Icon::Plus)
                    .on_click(cx.listener(|app, _, _, cx| {
                        let row = SubsonicRow::new(&SubsonicPrefs::default(), cx);
                        app.prefs_view.automation.subsonic.push(row);
                        cx.notify();
                    })),
            ),
        );

        self.page(t!("pref-automation"), t)
            .child(general)
            .child(search)
            .child(checks)
            .child(artists)
            .child(loved)
            .child(mpd)
            .child(subsonic)
            .into_any_element()
    }
}

/// One server of a list: its labelled fields side by side and a button to drop it.
fn target_row(
    id: (&'static str, usize),
    fields: [(String, TextField); 3],
    t: &Theme,
    remove: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Div {
    let mut row = div()
        .flex()
        .flex_wrap()
        .items_end()
        .gap(px(10.0))
        .p(px(10.0))
        .bg(t.surface)
        .border_1()
        .border_color(t.border)
        .rounded(px(crate::theme::metric::RADIUS_MD));
    for (label, input) in fields {
        row = row.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(super::common::label(label, t))
                .child(input),
        );
    }
    row.child(
        IconButton::new(id, Icon::Trash)
            .small()
            .tooltip(t!("xfer-remove"))
            .on_click(remove),
    )
}

#[cfg(test)]
mod tests {
    use super::some;

    #[test]
    fn an_empty_text_is_no_value() {
        assert_eq!(some("  "), None);
        assert_eq!(some(" /music "), Some("/music".to_owned()));
    }
}
