// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Preferences: a section list and the page of the section picked.

use crate::theme::px;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div,
};

use super::automation_prefs::AutomationForm;
use super::helpers_prefs::HelpersForm;
use super::integrations_prefs::IntegrationsForm;
use super::nowplaying_prefs::NowPlayingForm;
use crate::app::{Act, MenuEntry, OrfApp};
#[cfg(not(target_arch = "wasm32"))]
use crate::backend::Served;
use crate::i18n;
use crate::model::{Command, ImportSource, Settings, ShareRoot};
use crate::system_look;
use crate::t;
use crate::theme::{Theme, ThemeExt as _, metric, size};
use crate::widgets::{
    Badge, Button, Chip, Icon, IconButton, InputField, SecretField, Segmented, Switch, TextExt,
    TextField, Tone, caps, icon,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Network,
    Shares,
    Downloads,
    Uploads,
    Searches,
    Profile,
    Chats,
    NowPlaying,
    Ignore,
    Ui,
    Logging,
    Helpers,
    Daemon,
    Integrations,
    Automation,
    Scripts,
}

/// The pages in the order of the list at the left.
const SECTIONS: [Section; 16] = [
    Section::Network,
    Section::Shares,
    Section::Downloads,
    Section::Uploads,
    Section::Searches,
    Section::Profile,
    Section::Chats,
    Section::NowPlaying,
    Section::Ignore,
    Section::Ui,
    Section::Logging,
    Section::Helpers,
    Section::Daemon,
    Section::Integrations,
    Section::Automation,
    Section::Scripts,
];

impl Section {
    fn label(self) -> String {
        match self {
            Self::Network => t!("pref-network"),
            Self::Shares => t!("pref-shares"),
            Self::Downloads => t!("pref-downloads"),
            Self::Uploads => t!("pref-uploads"),
            Self::Searches => t!("pref-searches"),
            Self::Profile => t!("pref-profile"),
            Self::Chats => t!("pref-chats"),
            Self::NowPlaying => t!("pref-nowplaying"),
            Self::Ignore => t!("pref-ignore"),
            Self::Ui => t!("pref-ui"),
            Self::Logging => t!("pref-logging"),
            Self::Helpers => t!("pref-helpers"),
            Self::Daemon => t!("pref-daemon"),
            Self::Integrations => t!("pref-integrations"),
            Self::Automation => t!("pref-automation"),
            Self::Scripts => t!("pref-scripts"),
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Network => Icon::Globe,
            Self::Shares => Icon::Browse,
            Self::Downloads => Icon::Download,
            Self::Uploads => Icon::Upload,
            Self::Searches => Icon::Search,
            Self::Profile => Icon::User,
            Self::Chats => Icon::Hash,
            Self::NowPlaying => Icon::Music,
            Self::Ignore => Icon::Ban,
            Self::Ui => Icon::Image,
            Self::Logging => Icon::Log,
            Self::Helpers => Icon::Tag,
            Self::Daemon => Icon::Cloud,
            Self::Integrations => Icon::Plug,
            Self::Automation => Icon::Auto,
            Self::Scripts => Icon::FileText,
        }
    }

    /// The groups of the section list, in order.
    fn groups() -> [(String, &'static [Section]); 3] {
        use Section::{
            Automation, Chats, Daemon, Downloads, Helpers, Ignore, Integrations, Logging, Network,
            NowPlaying, Profile, Scripts, Searches, Shares, Ui, Uploads,
        };
        [
            (
                t!("pref-group-soulseek"),
                &[
                    Network, Shares, Downloads, Uploads, Searches, Profile, Chats, NowPlaying,
                    Ignore,
                ],
            ),
            (t!("pref-group-interface"), &[Ui, Logging, Helpers]),
            (
                "orf".to_owned(),
                &[Daemon, Integrations, Automation, Scripts],
            ),
        ]
    }
}

pub struct PrefsScreen {
    pub section: Section,
    /// On a phone: whether the page of `section` is open, rather than the list of pages.
    detail: bool,
    pub(crate) draft: Settings,
    username: InputField,
    password: SecretField,
    server: InputField,
    port: InputField,
    download_dir: InputField,
    incomplete_dir: InputField,
    filters: InputField,
    download_limit: InputField,
    download_alt: InputField,
    slots: InputField,
    upload_limit: InputField,
    upload_alt: InputField,
    response_limit: InputField,
    file_limit: InputField,
    description: InputField,
    auto_join: InputField,
    share_path: InputField,
    ban_add: InputField,
    ignore_add: InputField,
    /// The orfd the desktop attaches to on its next start.
    remote_url: InputField,
    remote_key: SecretField,
    /// The port and the account the desktop serves the web UI and the API with.
    web_port: InputField,
    web_user: InputField,
    web_password: SecretField,
    pub(super) automation: AutomationForm,
    pub(crate) helpers: HelpersForm,
    pub(crate) now_playing: NowPlayingForm,
    pub(crate) integrations: IntegrationsForm,
    pub(crate) scripts: super::scripts_prefs::ScriptsView,
    /// What the last save answered.
    saved: Option<Result<(), String>>,
}

const LEVELS: [&str; 3] = ["public", "buddy", "trusted"];

impl PrefsScreen {
    pub fn new(cx: &mut gpui::App) -> Self {
        // `ORF_UI_POSE=page:N` opens the Nth page of the list, for screenshots.
        let posed = std::env::var("ORF_UI_POSE")
            .ok()
            .and_then(|pose| pose.strip_prefix("page:")?.parse::<usize>().ok())
            .and_then(|n| SECTIONS.get(n).copied());
        Self {
            section: posed.unwrap_or(Section::Network),
            detail: posed.is_some(),
            draft: Settings::default(),
            username: InputField::new(cx),
            password: SecretField::new(cx),
            server: InputField::new(cx),
            port: InputField::new(cx),
            download_dir: InputField::new(cx),
            incomplete_dir: InputField::new(cx),
            filters: InputField::new(cx),
            download_limit: InputField::new(cx),
            download_alt: InputField::new(cx),
            slots: InputField::new(cx),
            upload_limit: InputField::new(cx),
            upload_alt: InputField::new(cx),
            response_limit: InputField::new(cx),
            file_limit: InputField::new(cx),
            description: InputField::new(cx),
            auto_join: InputField::new(cx),
            share_path: InputField::new(cx),
            ban_add: InputField::new(cx),
            ignore_add: InputField::new(cx),
            remote_url: InputField::new(cx),
            remote_key: SecretField::new(cx),
            web_port: InputField::new(cx),
            web_user: InputField::new(cx),
            web_password: SecretField::new(cx),
            automation: AutomationForm::new(cx),
            helpers: HelpersForm::new(cx),
            now_playing: NowPlayingForm::new(cx),
            integrations: IntegrationsForm::default(),
            scripts: super::scripts_prefs::ScriptsView::default(),
            saved: None,
        }
    }

    /// Fills the daemon form from what the window remembers.
    pub fn load_remote(&mut self, remote: &crate::uiprefs::RemotePrefs, cx: &mut gpui::App) {
        self.remote_url.set_text(&remote.url, cx);
        self.remote_key.set_text(&remote.api_key, cx);
    }

    /// Fills the form from the saved settings.
    pub fn load(&mut self, s: &Settings, cx: &mut gpui::App) {
        self.draft = s.clone();
        self.username.set_text(&s.username, cx);
        self.password.set_text("", cx);
        self.server.set_text(&s.server, cx);
        self.port.set_text(&s.listen_port.to_string(), cx);
        self.download_dir.set_text(&s.download_dir, cx);
        self.incomplete_dir.set_text(&s.incomplete_dir, cx);
        self.filters.set_text(&s.download_filters.join(", "), cx);
        self.download_limit
            .set_text(&s.download_limit.to_string(), cx);
        self.download_alt
            .set_text(&s.download_limit_alt.to_string(), cx);
        self.slots.set_text(&s.upload_slots.to_string(), cx);
        self.upload_limit.set_text(&s.upload_limit.to_string(), cx);
        self.upload_alt
            .set_text(&s.upload_limit_alt.to_string(), cx);
        self.response_limit
            .set_text(&s.response_limit.to_string(), cx);
        self.file_limit.set_text(&s.file_limit.to_string(), cx);
        self.description.set_text(&s.description, cx);
        self.auto_join.set_text(&s.auto_join.join(", "), cx);
        self.web_port.set_text(
            &s.web.port.map(|port| port.to_string()).unwrap_or_default(),
            cx,
        );
        self.web_user.set_text(&s.web.username, cx);
        self.web_password.set_text("", cx);
        self.automation.load(&s.automation, cx);
        self.helpers.load(&s.helpers, cx);
        self.now_playing.load(&s.now_playing, cx);
        self.integrations.load(&s.integrations, cx);
    }

    /// Opens the page of `section`, which on a phone is a step past the list of pages.
    pub fn open(&mut self, section: Section) {
        self.section = section;
        self.detail = true;
    }

    pub fn on_saved(&mut self, result: &Result<(), String>) {
        self.saved = Some(result.clone());
    }

    /// The settings the form describes.
    fn collect(&self, cx: &gpui::App) -> Settings {
        let mut s = self.draft.clone();
        let number = |f: &InputField, keep: u64| f.text(cx).trim().parse::<u64>().unwrap_or(keep);
        let small = |f: &InputField, keep: u32| f.text(cx).trim().parse::<u32>().unwrap_or(keep);
        s.username = self.username.text(cx).trim().to_owned();
        s.password = self.password.text();
        s.server = self.server.text(cx).trim().to_owned();
        s.listen_port = self.port.text(cx).trim().parse().unwrap_or(s.listen_port);
        s.download_dir = self.download_dir.text(cx).trim().to_owned();
        s.incomplete_dir = self.incomplete_dir.text(cx).trim().to_owned();
        s.download_filters = split(&self.filters.text(cx));
        s.download_limit = number(&self.download_limit, s.download_limit);
        s.download_limit_alt = number(&self.download_alt, s.download_limit_alt);
        s.upload_slots = small(&self.slots, s.upload_slots);
        s.upload_limit = number(&self.upload_limit, s.upload_limit);
        s.upload_limit_alt = number(&self.upload_alt, s.upload_limit_alt);
        s.response_limit = small(&self.response_limit, s.response_limit);
        s.file_limit = small(&self.file_limit, s.file_limit);
        s.description = self.description.text(cx).trim().to_owned();
        s.auto_join = split(&self.auto_join.text(cx));
        // Empty is the default port; what is no port leaves the one that is saved.
        let typed = self.web_port.text(cx);
        let typed = typed.trim();
        s.web.port = if typed.is_empty() {
            None
        } else {
            typed
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .or(s.web.port)
        };
        s.web.username = self.web_user.text(cx).trim().to_owned();
        s.web.password = self.web_password.text();
        s.automation = self.automation.collect(&self.draft.automation, cx);
        s.helpers = self.helpers.collect(&self.draft.helpers, cx);
        s.now_playing = self.now_playing.collect(&self.draft.now_playing, cx);
        s.integrations = self.integrations.collect(cx);
        s
    }
}

pub(super) fn split(text: &str) -> Vec<String> {
    text.split(',')
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect()
}

/// How many settings differ.
fn changes(a: &Settings, b: &Settings) -> usize {
    [
        a.server != b.server,
        a.username != b.username,
        !b.password.is_empty(),
        a.listen_port != b.listen_port,
        a.upnp != b.upnp,
        a.nat_pmp != b.nat_pmp,
        a.download_dir != b.download_dir,
        a.incomplete_dir != b.incomplete_dir,
        a.download_limit != b.download_limit,
        a.download_limit_alt != b.download_limit_alt,
        a.download_filters != b.download_filters,
        a.upload_slots != b.upload_slots,
        a.upload_limit != b.upload_limit,
        a.upload_limit_alt != b.upload_limit_alt,
        a.buddies_no_limits != b.buddies_no_limits,
        a.prioritize_buddies != b.prioritize_buddies,
        a.shares != b.shares,
        a.response_limit != b.response_limit,
        a.file_limit != b.file_limit,
        a.description != b.description,
        a.auto_join != b.auto_join,
        a.web.port != b.web.port,
        a.web.username != b.web.username,
        !b.web.password.is_empty(),
        a.automation != b.automation,
        a.helpers != b.helpers,
        a.now_playing != b.now_playing,
        a.integrations != b.integrations,
    ]
    .into_iter()
    .filter(|d| *d)
    .count()
}

/// A labelled row: the label and its hint on the left, the control on the right.
pub(super) fn field(
    label: impl Into<String>,
    hint: impl Into<String>,
    control: impl IntoElement,
    t: &Theme,
) -> Div {
    let hint: String = hint.into();
    div()
        .flex()
        .items_start()
        .flex_wrap()
        .min_w_0()
        .gap(px(16.0))
        .py(px(10.0))
        .border_b_1()
        .border_color(t.border_soft)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(px(260.0))
                .child(div().medium().text_color(t.fg).child(label.into()))
                .when(!hint.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(2.0))
                            .text_size(px(size::XS))
                            .text_color(t.muted)
                            .child(hint),
                    )
                }),
        )
        .child(
            // Under the label when the page is too narrow to hold both.
            div()
                .flex()
                .flex_1()
                .min_w(px(240.0))
                .items_center()
                .flex_wrap()
                .gap(px(8.0))
                .child(control),
        )
}

pub(super) fn section_title(text: impl Into<String>, t: &Theme) -> Div {
    div()
        .serif()
        .text_size(px(size::MD))
        .text_color(t.fg)
        .mb(px(4.0))
        .child(text.into())
}

pub(super) fn note(text: impl Into<String>, t: &Theme) -> Div {
    div()
        .text_size(px(size::SM))
        .text_color(t.muted)
        .max_w(px(640.0))
        .child(text.into())
}

impl OrfApp {
    fn pref_switch(
        &self,
        id: &'static str,
        on: bool,
        pick: fn(&mut Settings) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id, on).on_click(cx.listener(move |app, _, _, cx| {
            let flag = pick(&mut app.prefs_view.draft);
            *flag = !*flag;
            cx.notify();
        }))
    }

    pub(crate) fn render_prefs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.theme().clone();
        let phone = crate::app::is_phone(window);
        let current = self.prefs_view.collect(cx);
        let n = changes(&self.settings, &current);
        let mut nav = div()
            .id("prefs-nav")
            .flex()
            .flex_col()
            .gap(px(1.0))
            .px(px(8.0))
            .py(px(12.0))
            .overflow_y_scroll()
            .bg(t.surface)
            .when(!phone, |el| {
                el.flex_none()
                    .w(px(220.0))
                    .h_full()
                    .border_r_1()
                    .border_color(t.border)
            })
            .when(phone, |el| el.flex_1().min_h_0());
        for (title, sections) in Section::groups() {
            nav = nav.child(
                div()
                    .px(px(10.0))
                    .pt(px(10.0))
                    .pb(px(4.0))
                    .child(caps(title, &t)),
            );
            for section in sections {
                let section = *section;
                let on = self.prefs_view.section == section;
                nav = nav.child(
                    div()
                        .id(("pref-nav", section as usize))
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(px(metric::RADIUS_SM))
                        .cursor_pointer()
                        .medium()
                        .text_color(if on { t.fg } else { t.muted })
                        .when(on, |el| {
                            el.bg(t.surface_3).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(6.0))
                                    .bottom(px(6.0))
                                    .w(px(2.0))
                                    .bg(t.accent),
                            )
                        })
                        .when(!on, |el| el.hover(|s| s.bg(t.surface_2).text_color(t.fg)))
                        .child(icon(section.icon(), 16.0, if on { t.fg } else { t.muted }))
                        .child(section.label())
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.prefs_view.section = section;
                            app.prefs_view.detail = true;
                            match section {
                                Section::Scripts => app.send(Command::RefreshScripts),
                                Section::Integrations => app.send(Command::RefreshDeliveries),
                                _ => {}
                            }
                            cx.notify();
                        })),
                );
            }
        }
        let section = self.prefs_view.section;
        let page = match section {
            Section::Network => self.pref_network(&t, cx),
            Section::Shares => self.pref_shares(&t, cx),
            Section::Downloads => self.pref_downloads(&current, &t, cx),
            Section::Uploads => self.pref_uploads(&current, &t, cx),
            Section::Searches => self.pref_searches(&t),
            Section::Profile => self.pref_profile(&t),
            Section::Chats => self.pref_chats(&t),
            Section::Ignore => self.pref_ignore(&t, cx),
            Section::Ui => self.pref_ui(&t, cx),
            Section::Logging => self.pref_logging(&t, cx),
            Section::Daemon => self.pref_daemon(&t, cx),
            Section::Automation => self.pref_automation(&t, cx),
            Section::Scripts => self.pref_scripts(&t, cx),
            Section::NowPlaying => self.pref_now_playing(&t, cx),
            Section::Helpers => self.pref_helpers(&t, cx),
            Section::Integrations => self.pref_integrations(&t, cx),
        };
        let status = match (&self.prefs_view.saved, n) {
            (_, n) if n > 0 => div()
                .text_color(t.warn)
                .child(t!("pref-unsaved", n = n as i64)),
            (Some(Err(error)), _) => div().text_color(t.danger).child(error.clone()),
            _ => div().text_color(t.muted).child(t!("pref-saved")),
        };
        let bar = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .px(px(16.0))
            .py(px(8.0))
            .min_h(px(metric::TOOLBAR))
            .border_t_1()
            .border_color(t.border)
            .child(status)
            .child(div().flex_1())
            .child(
                Button::new("pref-import", t!("pref-import"))
                    .ghost()
                    .on_click(cx.listener(|app, ev: &gpui::ClickEvent, _, cx| {
                        let entries = vec![
                            MenuEntry::new(Icon::Download, "Nicotine+", Act::Choose(1, 0)),
                            MenuEntry::new(Icon::Download, "slskd", Act::Choose(1, 1)),
                        ];
                        app.open_menu(ev.position(), entries, cx);
                    })),
            )
            .child({
                let apply = Button::new("pref-apply", t!("pref-apply")).disabled(n == 0);
                let apply = if n > 0 { apply.primary() } else { apply };
                apply.on_click(cx.listener(|app, _, _, cx| app.apply_prefs(cx)))
            });
        if phone && !self.prefs_view.detail {
            return super::super::app::screen_root()
                .child(nav)
                .into_any_element();
        }
        let back = phone.then(|| {
            self.chat_back(
                "prefs-back",
                t!("nav-prefs"),
                &t,
                |app| app.prefs_view.detail = false,
                cx,
            )
        });
        super::super::app::screen_root()
            .children(back)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(!phone, |el| el.child(nav))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("prefs-page")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px(px(24.0))
                                    .py(px(20.0))
                                    .gap(px(20.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .max_w(px(900.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(20.0))
                                            .child(page),
                                    ),
                            )
                            .child(bar),
                    ),
            )
            .into_any_element()
    }

    fn apply_prefs(&mut self, cx: &mut Context<Self>) {
        let settings = self.prefs_view.collect(cx);
        self.prefs_view.saved = None;
        let connect = self.conn.is_online() && settings.username != self.settings.username;
        self.send(Command::SaveSettings {
            settings: Box::new(settings),
            connect,
        });
        cx.notify();
    }

    /// An entry of the import menu or of another dropdown.
    pub(crate) fn choose_prefs(&mut self, index: usize, cx: &mut Context<Self>) {
        let source = if index == 0 {
            ImportSource::Nicotine
        } else {
            ImportSource::Slskd
        };
        self.send(Command::Import(source));
        cx.notify();
    }

    pub(super) fn page(&self, title: String, t: &Theme) -> Div {
        div().flex().flex_col().gap(px(20.0)).child(
            div()
                .serif()
                .text_size(px(size::LG))
                .text_color(t.fg)
                .child(title),
        )
    }

    fn pref_network(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let v = &self.prefs_view;
        let (upnp, nat_pmp) = (v.draft.upnp, v.draft.nat_pmp);
        let port = match &self.port {
            Some(p) if p.ok => div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(Badge::new(t!("pref-port-ok")).tone(Tone::Ok))
                .child(
                    div()
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(p.via.clone()),
                ),
            Some(p) => div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(Badge::new(t!("pref-port-closed")).tone(Tone::Warn))
                .child(
                    div()
                        .text_size(px(size::XS))
                        .text_color(t.muted)
                        .child(p.advice.clone()),
                ),
            None => div().text_color(t.muted).child(t!("status-port-unknown")),
        };
        self.page(t!("pref-network"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-account"), t))
                    .child(field(
                        t!("pref-username"),
                        t!("pref-username-hint"),
                        TextField::new(&v.username).width(220.0),
                        t,
                    ))
                    .child(field(
                        t!("pref-password"),
                        t!("pref-password-hint"),
                        TextField::new(v.password.input())
                            .width(220.0)
                            .placeholder(t!("pref-password-keep")),
                        t,
                    ))
                    .child(field(
                        t!("pref-server"),
                        "",
                        TextField::new(&v.server).width(260.0).mono(),
                        t,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-listening"), t))
                    .child(field(
                        t!("pref-port"),
                        t!("pref-port-hint"),
                        TextField::new(&v.port).width(90.0).mono(),
                        t,
                    ))
                    .child(field(
                        t!("pref-port-status"),
                        t!("pref-port-status-hint"),
                        div().flex().items_center().gap(px(8.0)).child(port).child(
                            Button::new("check-port-pref", t!("pref-check-again"))
                                .small()
                                .on_click(cx.listener(|app, _, _, _| app.send(Command::CheckPort))),
                        ),
                        t,
                    ))
                    .child(field(
                        t!("pref-upnp"),
                        t!("pref-upnp-hint"),
                        self.pref_switch("upnp", upnp, |s| &mut s.upnp, cx),
                        t,
                    ))
                    .child(field(
                        t!("pref-natpmp"),
                        t!("pref-natpmp-hint"),
                        self.pref_switch("natpmp", nat_pmp, |s| &mut s.nat_pmp, cx),
                        t,
                    )),
            )
            .into_any_element()
    }

    fn pref_shares(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let level_label = |level: &str| match level {
            "buddy" => t!("pref-level-buddy"),
            "trusted" => t!("pref-level-trusted"),
            _ => t!("pref-level-public"),
        };
        let mut rows = div().flex().flex_col();
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .px(px(10.0))
                .h(px(30.0))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.border_soft)
                .child(div().w(px(150.0)).child(caps(t!("pref-share-name"), t)))
                .child(div().flex_1().child(caps(t!("pref-share-folder"), t)))
                .child(div().w(px(180.0)).child(caps(t!("pref-share-access"), t)))
                .child(div().w(px(28.0))),
        );
        for (i, root) in self.prefs_view.draft.shares.iter().enumerate() {
            let level = LEVELS.iter().position(|l| *l == root.level).unwrap_or(0);
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .h(px(40.0))
                    .border_b_1()
                    .border_color(t.border_soft)
                    .child(
                        div()
                            .w(px(150.0))
                            .truncate()
                            .text_color(t.fg)
                            .child(root.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .mono()
                            .text_size(px(size::XS))
                            .text_color(t.fg_2)
                            .child(root.path.clone()),
                    )
                    .child(
                        div().w(px(180.0)).child(
                            Segmented::new(("share-level", i), level)
                                .item(level_label("public"), None)
                                .item(level_label("buddy"), Some(Icon::Lock))
                                .item(level_label("trusted"), Some(Icon::Lock))
                                .on_select(crate::app::act_on_index(cx, move |app, l, _, cx| {
                                    if let Some(r) = app.prefs_view.draft.shares.get_mut(i) {
                                        r.level = LEVELS[l.min(2)].to_owned();
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        IconButton::new(("share-del", i), Icon::Trash)
                            .small()
                            .tooltip(t!("xfer-remove"))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if i < app.prefs_view.draft.shares.len() {
                                    app.prefs_view.draft.shares.remove(i);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        if self.prefs_view.draft.shares.is_empty() {
            rows = rows.child(
                div()
                    .px(px(10.0))
                    .py(px(12.0))
                    .text_color(t.muted)
                    .child(t!("pref-share-none")),
            );
        }
        let add = crate::app::act_on(cx, |app, _, cx| app.add_share(cx));
        let stats = &self.stats;
        self.page(t!("pref-shares"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(section_title(t!("pref-shared-folders"), t))
                    .child(rows),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().flex_1().max_w(px(420.0)).child(
                            TextField::new(&self.prefs_view.share_path)
                                .leading(Icon::FolderOpen)
                                .placeholder(t!("pref-share-path"))
                                .mono()
                                .on_submit(add),
                        ),
                    )
                    .child(
                        Button::new("share-add", t!("pref-share-add"))
                            .icon(Icon::Plus)
                            .on_click(cx.listener(|app, _, _, cx| app.add_share(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        Button::new("share-rescan", t!("pref-share-rescan"))
                            .icon(Icon::Refresh)
                            .on_click(cx.listener(|app, _, _, _| app.send(Command::Rescan))),
                    )
                    .child(div().text_color(t.muted).child(t!(
                        "pref-share-counts",
                        files = crate::fmt::count(stats.shared_files),
                        folders = crate::fmt::count(stats.shared_folders)
                    ))),
            )
            .child(note(t!("pref-share-note"), t))
            .into_any_element()
    }
}

impl OrfApp {
    fn add_share(&mut self, cx: &mut Context<Self>) {
        let path = self.prefs_view.share_path.text(cx).trim().to_owned();
        if path.is_empty() {
            return;
        }
        let name = std::path::Path::new(&path)
            .file_name()
            .map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        self.prefs_view.share_path.clear(cx);
        self.prefs_view.draft.shares.push(ShareRoot {
            path,
            name,
            level: LEVELS[0].to_owned(),
        });
        cx.notify();
    }

    fn limit_field(&self, f: &InputField, unit: bool, t: &Theme) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(TextField::new(f).width(90.0).mono())
            .when(unit, |el| {
                el.child(div().text_color(t.muted).child("KiB/s"))
            })
    }

    fn pref_downloads(
        &mut self,
        _current: &Settings,
        t: &Theme,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let v = &self.prefs_view;
        self.page(t!("pref-downloads"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-folders"), t))
                    .child(field(
                        t!("pref-download-dir"),
                        t!("pref-download-dir-hint"),
                        TextField::new(&v.download_dir)
                            .width(380.0)
                            .mono()
                            .leading(Icon::FolderOpen),
                        t,
                    ))
                    .child(field(
                        t!("pref-incomplete-dir"),
                        t!("pref-incomplete-dir-hint"),
                        TextField::new(&v.incomplete_dir)
                            .width(380.0)
                            .mono()
                            .leading(Icon::FolderOpen),
                        t,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-speed"), t))
                    .child(field(
                        t!("pref-limit"),
                        t!("pref-limit-hint"),
                        self.limit_field(&v.download_limit, true, t),
                        t,
                    ))
                    .child(field(
                        t!("pref-limit-alt"),
                        t!("pref-limit-alt-hint"),
                        self.limit_field(&v.download_alt, true, t),
                        t,
                    ))
                    .child(field(
                        t!("pref-filters"),
                        t!("pref-filters-hint"),
                        TextField::new(&v.filters)
                            .width(380.0)
                            .mono()
                            .placeholder("\\.exe$, \\.scr$"),
                        t,
                    )),
            )
            .into_any_element()
    }

    fn pref_uploads(
        &mut self,
        current: &Settings,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let v = &self.prefs_view;
        let (no_limits, prioritize) = (current.buddies_no_limits, current.prioritize_buddies);
        self.page(t!("pref-uploads"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-slots-title"), t))
                    .child(field(
                        t!("pref-slots"),
                        t!("pref-slots-hint"),
                        TextField::new(&v.slots).width(90.0).mono(),
                        t,
                    ))
                    .child(field(
                        t!("pref-limit"),
                        t!("pref-limit-hint"),
                        self.limit_field(&v.upload_limit, true, t),
                        t,
                    ))
                    .child(field(
                        t!("pref-limit-alt"),
                        t!("pref-limit-alt-hint"),
                        self.limit_field(&v.upload_alt, true, t),
                        t,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-buddies-title"), t))
                    .child(field(
                        t!("pref-buddies-no-limits"),
                        t!("pref-buddies-no-limits-hint"),
                        self.pref_switch(
                            "buddies-no-limits",
                            no_limits,
                            |s| &mut s.buddies_no_limits,
                            cx,
                        ),
                        t,
                    ))
                    .child(field(
                        t!("pref-prioritize"),
                        t!("pref-prioritize-hint"),
                        self.pref_switch(
                            "prioritize",
                            prioritize,
                            |s| &mut s.prioritize_buddies,
                            cx,
                        ),
                        t,
                    )),
            )
            .into_any_element()
    }

    fn pref_searches(&mut self, t: &Theme) -> AnyElement {
        let v = &self.prefs_view;
        self.page(t!("pref-searches"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-answering"), t))
                    .child(field(
                        t!("pref-response-limit"),
                        t!("pref-response-limit-hint"),
                        TextField::new(&v.response_limit).width(90.0).mono(),
                        t,
                    ))
                    .child(field(
                        t!("pref-file-limit"),
                        t!("pref-file-limit-hint"),
                        TextField::new(&v.file_limit).width(90.0).mono(),
                        t,
                    )),
            )
            .into_any_element()
    }

    fn pref_profile(&mut self, t: &Theme) -> AnyElement {
        let v = &self.prefs_view;
        self.page(t!("pref-profile"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-about-you"), t))
                    .child(field(
                        t!("pref-description"),
                        t!("pref-description-hint"),
                        TextField::new(&v.description).width(480.0),
                        t,
                    )),
            )
            .child(note(t!("pref-interests-note"), t))
            .into_any_element()
    }

    fn pref_chats(&mut self, t: &Theme) -> AnyElement {
        let v = &self.prefs_view;
        self.page(t!("pref-chats"), t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(section_title(t!("pref-rooms"), t))
                    .child(field(
                        t!("pref-auto-join"),
                        t!("pref-auto-join-hint"),
                        TextField::new(&v.auto_join)
                            .width(380.0)
                            .placeholder("nicotine, soulseek"),
                        t,
                    )),
            )
            .into_any_element()
    }

    fn user_list(
        &self,
        title: String,
        users: &[String],
        ban: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let field_ref = if ban {
            &self.prefs_view.ban_add
        } else {
            &self.prefs_view.ignore_add
        };
        let id = if ban { "ban" } else { "ignore" };
        let add = crate::app::act_on(cx, move |app, _, cx| {
            let f = if ban {
                &app.prefs_view.ban_add
            } else {
                &app.prefs_view.ignore_add
            };
            let user = f.text(cx).trim().to_owned();
            if user.is_empty() {
                return;
            }
            f.clear(cx);
            app.send(if ban {
                Command::Ban { user }
            } else {
                Command::Ignore { user }
            });
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(section_title(title, t))
            .child(
                div().w(px(300.0)).child(
                    TextField::new(field_ref)
                        .leading(Icon::Plus)
                        .placeholder(t!("pref-user-add"))
                        .on_submit(add),
                ),
            )
            .child(if users.is_empty() {
                div()
                    .text_color(t.muted)
                    .child(t!("pref-user-none"))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(users.iter().enumerate().map(|(i, user)| {
                        let u = user.clone();
                        Chip::new((id, i), user.clone())
                            .removable()
                            .on_click(cx.listener(move |app, _, _, _| {
                                app.send(if ban {
                                    Command::Unban { user: u.clone() }
                                } else {
                                    Command::Unignore { user: u.clone() }
                                });
                            }))
                    }))
                    .into_any_element()
            })
    }

    fn pref_ignore(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let banned = self.lists.banned.clone();
        let ignored = self.lists.ignored.clone();
        self.page(t!("pref-ignore"), t)
            .child(note(t!("pref-ban-note"), t))
            .child(self.user_list(t!("pref-banned"), &banned, true, t, cx))
            .child(note(t!("pref-ignore-note"), t))
            .child(self.user_list(t!("pref-ignored"), &ignored, false, t, cx))
            .into_any_element()
    }

    fn pref_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let theme_ix = match self.prefs.theme.as_str() {
            "night" => 1,
            "paper" => 2,
            _ => 0,
        };
        let langs: Vec<(String, String)> =
            std::iter::once(("auto".to_owned(), t!("pref-language-auto")))
                .chain(
                    i18n::LANGUAGES
                        .iter()
                        .map(|(c, n)| ((*c).to_owned(), (*n).to_owned())),
                )
                .collect();
        let lang_ix = langs
            .iter()
            .position(|(c, _)| *c == self.prefs.language)
            .unwrap_or(0);
        let mut seg = Segmented::new("pref-language", lang_ix);
        for (_, name) in &langs {
            seg = seg.item(name.clone(), None);
        }
        let seg = seg.on_select(crate::app::act_on_index(cx, move |app, i, _, cx| {
            if let Some((code, _)) = langs.get(i) {
                app.prefs.language.clone_from(code);
                app.prefs.save();
                i18n::set_language(code);
                cx.notify();
            }
        }));
        let theme = Segmented::new("pref-theme", theme_ix)
            .item(t!("pref-theme-system"), None)
            .item(t!("pref-theme-night"), Some(Icon::Moon))
            .item(t!("pref-theme-paper"), Some(Icon::Sun))
            .on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
                let name = ["system", "night", "paper"]
                    .get(i)
                    .copied()
                    .unwrap_or("system");
                app.prefs.theme = name.to_owned();
                app.prefs.save();
                system_look::set_appearance(name, app.prefs.system_colours, cx);
            }));
        let colours = Switch::new("pref-system-colours", self.prefs.system_colours).on_click(
            cx.listener(|app, _, _, cx| {
                app.prefs.system_colours = !app.prefs.system_colours;
                app.prefs.save();
                system_look::set_appearance(&app.prefs.theme, app.prefs.system_colours, cx);
            }),
        );
        let scale_ix = self
            .scale
            .and_then(|s| crate::theme::SCALE_STEPS.iter().position(|step| *step == s))
            .map_or(0, |i| i + 1);
        let mut scale = Segmented::new("pref-scale", scale_ix).item(t!("pref-scale-system"), None);
        for step in crate::theme::SCALE_STEPS {
            scale = scale.item(format!("{step}%"), None);
        }
        let scale = scale.on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
            let next = i.checked_sub(1).map(|i| crate::theme::SCALE_STEPS[i]);
            app.set_scale(next, cx);
        }));
        let page = self
            .page(t!("pref-ui"), t)
            .child(note(t!("pref-ui-immediate"), t))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(field(t!("pref-theme"), t!("pref-theme-hint"), theme, t))
                    .child(field(
                        t!("pref-system-colours"),
                        t!("pref-system-colours-hint"),
                        colours,
                        t,
                    ))
                    .child(field(t!("pref-scale"), t!("pref-scale-hint"), scale, t))
                    .child(field(t!("pref-language"), t!("pref-language-hint"), seg, t)),
            );
        #[cfg(target_os = "linux")]
        let page = page
            .child(self.pref_tray(t, cx))
            .child(self.pref_notifications(t, cx));
        page.into_any_element()
    }

    /// A switch of the window's own preferences: flips the flag `pick` names, saves, and runs
    /// `after`.
    #[cfg(target_os = "linux")]
    fn ui_switch(
        &self,
        id: &'static str,
        on: bool,
        pick: fn(&mut crate::uiprefs::UiPrefs) -> &mut bool,
        after: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id, on).on_click(cx.listener(move |app, _, window, cx| {
            let flag = pick(&mut app.prefs);
            *flag = !*flag;
            app.prefs.save();
            after(app, window, cx);
            cx.notify();
        }))
    }

    /// The tray icon and what closing the window does.
    #[cfg(target_os = "linux")]
    fn pref_tray(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let p = self.prefs.clone();
        let tray = self.ui_switch(
            "pref-tray",
            p.tray,
            |p| &mut p.tray,
            Self::tray_pref_changed,
            cx,
        );
        let close = self.ui_switch(
            "pref-close-to-tray",
            p.close_to_tray,
            |p| &mut p.close_to_tray,
            |_, _, _| {},
            cx,
        );
        let start = self.ui_switch(
            "pref-start-in-tray",
            p.start_in_tray,
            |p| &mut p.start_in_tray,
            |_, _, _| {},
            cx,
        );
        div()
            .flex()
            .flex_col()
            .mt(px(16.0))
            .child(section_title(t!("pref-tray"), t))
            .child(field(
                t!("pref-tray-icon"),
                t!("pref-tray-icon-hint"),
                tray,
                t,
            ))
            .child(field(
                t!("pref-close-to-tray"),
                t!("pref-close-to-tray-hint"),
                close,
                t,
            ))
            .child(field(
                t!("pref-start-in-tray"),
                t!("pref-start-in-tray-hint"),
                start,
                t,
            ))
    }

    /// Which events pop a desktop notification.
    #[cfg(target_os = "linux")]
    fn pref_notifications(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let n = self.prefs.notifications.clone();
        let none: fn(&mut Self, &mut Window, &mut Context<Self>) = |_, _, _| {};
        let mut block = div()
            .flex()
            .flex_col()
            .mt(px(16.0))
            .child(section_title(t!("pref-notifications"), t))
            .child(field(
                t!("pref-notify-enabled"),
                t!("pref-notify-enabled-hint"),
                self.ui_switch(
                    "pref-notify-enabled",
                    n.enabled,
                    |p| &mut p.notifications.enabled,
                    none,
                    cx,
                ),
                t,
            ));
        if n.enabled {
            block = block
                .child(field(
                    t!("pref-notify-download-file"),
                    "",
                    self.ui_switch(
                        "pref-notify-download-file",
                        n.download_file,
                        |p| &mut p.notifications.download_file,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-download-folder"),
                    "",
                    self.ui_switch(
                        "pref-notify-download-folder",
                        n.download_folder,
                        |p| &mut p.notifications.download_folder,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-upload-file"),
                    "",
                    self.ui_switch(
                        "pref-notify-upload-file",
                        n.upload_file,
                        |p| &mut p.notifications.upload_file,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-private"),
                    "",
                    self.ui_switch(
                        "pref-notify-private",
                        n.private_message,
                        |p| &mut p.notifications.private_message,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-room-mention"),
                    "",
                    self.ui_switch(
                        "pref-notify-room-mention",
                        n.room_mention,
                        |p| &mut p.notifications.room_mention,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-buddy-online"),
                    t!("pref-notify-buddy-online-hint"),
                    self.ui_switch(
                        "pref-notify-buddy-online",
                        n.buddy_online,
                        |p| &mut p.notifications.buddy_online,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-automation"),
                    "",
                    self.ui_switch(
                        "pref-notify-automation",
                        n.automation,
                        |p| &mut p.notifications.automation,
                        none,
                        cx,
                    ),
                    t,
                ))
                .child(field(
                    t!("pref-notify-share-scan"),
                    "",
                    self.ui_switch(
                        "pref-notify-share-scan",
                        n.share_scan,
                        |p| &mut p.notifications.share_scan,
                        none,
                        cx,
                    ),
                    t,
                ));
        }
        block
    }

    fn pref_logging(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let level = usize::from(self.prefs.log_level == "debug");
        let seg = Segmented::new("pref-log-level", level)
            .item(t!("log-info"), None)
            .item(t!("log-debug"), None)
            .on_select(crate::app::act_on_index(cx, |app, i, _, cx| {
                app.prefs.log_level = if i == 0 { "info" } else { "debug" }.to_owned();
                app.log_view.set_debug(i != 0);
                app.prefs.save();
                cx.notify();
            }));
        self.page(t!("pref-logging"), t)
            .child(note(t!("pref-ui-immediate"), t))
            .child(div().flex().flex_col().child(field(
                t!("pref-log-level"),
                t!("pref-log-level-hint"),
                seg,
                t,
            )))
            .into_any_element()
    }

    /// The daemon the window talks to: signing out of it, or attaching the desktop to one.
    fn pref_daemon(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let page = self.page(t!("pref-daemon"), t);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(served) = self.backend.served().cloned() {
            return self.pref_served(page, &served, t, cx);
        }
        let Some(host) = self.backend.endpoint() else {
            return self.pref_attach(page, t, cx);
        };
        let sign_out = Button::new("pref-sign-out", t!("pref-sign-out"))
            .icon(Icon::CloudOff)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(crate::app::SignedOut)));
        let page = page
            .child(note(t!("pref-daemon-remote", host = host), t))
            .child(div().flex().flex_col().child(field(
                t!("pref-sign-out"),
                t!("pref-sign-out-hint"),
                sign_out,
                t,
            )));
        #[cfg(not(target_arch = "wasm32"))]
        let page = page.when(self.prefs.serve, |page| {
            page.child(note(t!("pref-serve-remote-wins"), t))
        });
        #[cfg(not(target_arch = "wasm32"))]
        let page = page.child(div().flex().flex_col().child(field(
            t!("pref-use-local"),
            t!("pref-use-local-hint"),
            Button::new("pref-use-local", t!("pref-use-local")).on_click(cx.listener(
                |app, _, _, cx| {
                    app.prefs.remote.enabled = false;
                    app.prefs.save();
                    app.toast(Icon::Check, t!("pref-restart-to-apply"), cx);
                },
            )),
            t,
        )));
        page.into_any_element()
    }

    /// The window over the server of this computer: where it answers and how to stop serving.
    #[cfg(not(target_arch = "wasm32"))]
    fn pref_served(
        &mut self,
        page: Div,
        served: &Served,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut addresses = vec![format!(
            "http://localhost:{}{}",
            served.port, served.url_base
        )];
        if served.open_to_network {
            addresses.push(format!(
                "http://{}:{}{}",
                gethostname::gethostname().to_string_lossy(),
                served.port,
                served.url_base
            ));
        }
        let stop = Button::new("pref-stop-serving", t!("pref-stop-serving")).on_click(cx.listener(
            |app, _, _, cx| {
                app.prefs.serve = false;
                app.prefs.save();
                app.toast(Icon::Check, t!("pref-restart-to-apply"), cx);
            },
        ));
        let mut rows = div()
            .flex()
            .flex_col()
            .child(field(
                t!("pref-served-address"),
                t!("pref-served-address-hint"),
                div().flex().flex_col().gap(px(2.0)).children(
                    addresses
                        .into_iter()
                        .map(|address| div().text_color(t.fg).child(address)),
                ),
                t,
            ))
            .child(field(
                t!("pref-served-user"),
                "",
                div().text_color(t.fg).child(served.username.clone()),
                t,
            ));
        if let Some(generated) = &served.generated_password {
            rows = rows.child(field(
                t!("pref-served-generated"),
                t!("pref-served-generated-hint"),
                div().text_color(t.fg).child(generated.clone()),
                t,
            ));
        }
        page.child(note(t!("pref-served"), t))
            .child(rows)
            .child(div().flex().flex_col().child(field(
                t!("pref-stop-serving"),
                t!("pref-stop-serving-hint"),
                stop,
                t,
            )))
            .into_any_element()
    }

    /// The switch and the web account of the server this desktop can run from its own engine.
    #[cfg(not(target_arch = "wasm32"))]
    fn serve_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let switch =
            Switch::new("pref-serve", self.prefs.serve).on_click(cx.listener(|app, _, _, cx| {
                app.prefs.serve = !app.prefs.serve;
                app.prefs.save();
                app.toast(Icon::Check, t!("pref-restart-to-apply"), cx);
                cx.notify();
            }));
        let keep = if self.prefs_view.draft.web.has_password {
            t!("pref-serve-password-keep")
        } else {
            String::new()
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(section_title(t!("pref-serve-title"), t))
            .child(note(t!("pref-serve-about"), t));
        if let Some(error) = &self.serve_error {
            section = section.child(
                div()
                    .text_size(px(size::SM))
                    .text_color(t.danger)
                    .child(t!("serve-failed", error = error.clone())),
            );
        }
        if self.prefs.serve && self.prefs.remote.enabled {
            section = section.child(note(t!("pref-serve-remote-wins"), t));
        }
        let v = &self.prefs_view;
        section
            .child(field(t!("pref-serve"), t!("pref-serve-hint"), switch, t))
            .child(field(
                t!("pref-serve-port"),
                t!("pref-serve-port-hint"),
                TextField::new(&v.web_port)
                    .width(90.0)
                    .mono()
                    .placeholder("5030"),
                t,
            ))
            .child(field(
                t!("pref-serve-user"),
                t!("pref-serve-user-hint"),
                TextField::new(&v.web_user).width(220.0).placeholder("orf"),
                t,
            ))
            .child(field(
                t!("pref-serve-password"),
                t!("pref-serve-password-hint"),
                TextField::new(v.web_password.input())
                    .width(220.0)
                    .placeholder(keep),
                t,
            ))
    }

    /// The desktop's choice of an `orfd` to attach to, for the next start.
    #[cfg(not(target_arch = "wasm32"))]
    fn pref_attach(&mut self, page: Div, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let attach = Button::new("pref-attach", t!("pref-attach"))
            .primary()
            .on_click(cx.listener(|app, _, _, cx| {
                let url = app.prefs_view.remote_url.text(cx).trim().to_owned();
                if url.is_empty() {
                    app.toast(Icon::Alert, t!("gate-need-address"), cx);
                    return;
                }
                let typed_key = app.prefs_view.remote_key.text();
                let remote = &mut app.prefs.remote;
                remote.enabled = true;
                remote.url = url;
                remote.api_key = typed_key;
                remote.token.clear();
                app.prefs.save();
                app.toast(Icon::Check, t!("pref-restart-to-apply"), cx);
            }));
        let serve = self.serve_section(t, cx);
        page.child(note(t!("pref-daemon-local"), t))
            .child(serve)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(field(
                        t!("gate-address"),
                        t!("pref-attach-address-hint"),
                        TextField::new(&self.prefs_view.remote_url).width(320.0),
                        t,
                    ))
                    .child(field(
                        t!("gate-api-key"),
                        t!("gate-api-key-hint"),
                        TextField::new(self.prefs_view.remote_key.input()).width(320.0),
                        t,
                    ))
                    .child(field(
                        t!("pref-attach"),
                        t!("pref-restart-to-apply"),
                        attach,
                        t,
                    )),
            )
            .into_any_element()
    }

    #[cfg(target_arch = "wasm32")]
    fn pref_attach(&mut self, page: Div, t: &Theme, _cx: &mut Context<Self>) -> AnyElement {
        page.child(note(t!("pref-daemon-local"), t))
            .into_any_element()
    }
}
