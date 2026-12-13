// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scripts run for real, in Rhai, against a recording host.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orf_api::v1::{ScriptInfo, ScriptState};
use orf_core::settings::ScriptSettings;
use orf_core::{EngineEvent, RoomEvent};
use orf_script::{Event, EventKind, Host, Scripts};
use serde_json::json;
use tokio::sync::broadcast;

#[derive(Debug, Clone, PartialEq)]
enum Action {
    Private(String, String),
    Room(String, String),
    Search(String),
    Download(String, String, u64),
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Action>>);

impl Recorder {
    fn actions(&self) -> Vec<Action> {
        self.0.lock().unwrap().clone()
    }
}

impl Host for Recorder {
    fn username(&self) -> Option<String> {
        Some("me".into())
    }
    fn send_private_message(&self, user: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(Action::Private(user.into(), text.into()));
        Ok(())
    }
    fn say_in_room(&self, room: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(Action::Room(room.into(), text.into()));
        Ok(())
    }
    fn search(&self, query: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(Action::Search(query.into()));
        Ok(())
    }
    fn download(&self, user: &str, path: &str, size: u64) -> Result<(), String> {
        if user == "banned" {
            return Err("that user is banned".into());
        }
        self.0
            .lock()
            .unwrap()
            .push(Action::Download(user.into(), path.into(), size));
        Ok(())
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    host: Arc<Recorder>,
    events: broadcast::Sender<EngineEvent>,
    scripts: Scripts,
}

fn settings(enabled: &[&str]) -> ScriptSettings {
    ScriptSettings {
        enabled: enabled.iter().map(|name| (*name).to_owned()).collect(),
        timeout_ms: 300,
        ..ScriptSettings::default()
    }
}

async fn fixture(files: &[(&str, &str)], settings: ScriptSettings) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        std::fs::write(dir.path().join(name), source).unwrap();
    }
    let host = Arc::new(Recorder::default());
    let (events, receiver) = broadcast::channel(64);
    let scripts = Scripts::new(host.clone(), &settings, dir.path().to_owned());
    scripts.start(receiver).await;
    Fixture {
        dir,
        host,
        events,
        scripts,
    }
}

fn message(user: &str, text: &str) -> EngineEvent {
    EngineEvent::PrivateMessage {
        user: user.into(),
        text: text.into(),
        timestamp: 1,
        new: true,
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out: {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn info(scripts: &Scripts, name: &str) -> ScriptInfo {
    scripts
        .list()
        .into_iter()
        .find(|script| script.name == name)
        .unwrap()
}

const PONG: &str = r#"
    on("private_message", |event| {
        if event.text == "ping" { send_private_message(event.user, "pong " + event.user); }
    });
"#;

#[tokio::test]
async fn a_script_answers_a_private_message() {
    let f = fixture(&[("pong.rhai", PONG)], settings(&["pong.rhai"])).await;
    f.events.send(message("bob", "hello")).unwrap();
    f.events.send(message("bob", "ping")).unwrap();
    until("the reply", || !f.host.actions().is_empty()).await;
    assert_eq!(
        f.host.actions(),
        vec![Action::Private("bob".into(), "pong bob".into())]
    );
    let script = info(&f.scripts, "pong.rhai");
    assert_eq!(script.state, ScriptState::Running);
    assert_eq!(script.events, vec!["private_message"]);
    until("both messages counted", || {
        info(&f.scripts, "pong.rhai").handled == 2
    })
    .await;
}

#[tokio::test]
async fn scripts_start_switched_off_and_can_be_switched_on_and_off() {
    let f = fixture(&[("pong.rhai", PONG)], settings(&[])).await;
    assert_eq!(info(&f.scripts, "pong.rhai").state, ScriptState::Disabled);
    f.events.send(message("bob", "ping")).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.host.actions().is_empty());

    let on = f.scripts.set_enabled("pong.rhai", true).await.unwrap();
    assert_eq!(on.state, ScriptState::Running);
    assert_eq!(f.scripts.enabled(), vec!["pong.rhai"]);
    f.events.send(message("bob", "ping")).unwrap();
    until("the reply", || f.host.actions().len() == 1).await;

    let off = f.scripts.set_enabled("pong.rhai", false).await.unwrap();
    assert_eq!(off.state, ScriptState::Disabled);
    assert!(f.scripts.enabled().is_empty());
    f.events.send(message("bob", "ping")).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.host.actions().len(), 1);

    assert!(f.scripts.set_enabled("nope.rhai", true).await.is_err());
}

#[tokio::test]
async fn editing_a_script_takes_effect_when_it_is_switched_on_again() {
    let f = fixture(&[("a.rhai", PONG)], settings(&["a.rhai"])).await;
    std::fs::write(
        f.dir.path().join("a.rhai"),
        r#"on("private_message", |e| search(e.text));"#,
    )
    .unwrap();
    f.scripts.set_enabled("a.rhai", true).await.unwrap();
    f.events.send(message("bob", "boards of canada")).unwrap();
    until("the search", || !f.host.actions().is_empty()).await;
    assert_eq!(
        f.host.actions(),
        vec![Action::Search("boards of canada".into())]
    );
}

#[tokio::test]
async fn a_handler_that_never_ends_is_interrupted_and_the_script_goes_on() {
    let source = r#"
        on("private_message", |event| {
            if event.text == "spin" { loop {} }
            send_private_message(event.user, "ok");
        });
    "#;
    let f = fixture(&[("spin.rhai", source)], settings(&["spin.rhai"])).await;
    f.events.send(message("bob", "spin")).unwrap();
    f.events.send(message("bob", "next")).unwrap();
    until("the second event", || !f.host.actions().is_empty()).await;
    assert_eq!(
        f.host.actions(),
        vec![Action::Private("bob".into(), "ok".into())]
    );
    let script = info(&f.scripts, "spin.rhai");
    assert_eq!(script.state, ScriptState::Running);
    assert_eq!(script.errors, 1);
    assert!(
        script.error.unwrap().contains("interrupted"),
        "the timeout is reported"
    );
}

#[tokio::test]
async fn a_script_that_never_finishes_loading_fails_and_the_others_run() {
    let f = fixture(
        &[("loop.rhai", "loop {}"), ("pong.rhai", PONG)],
        settings(&["loop.rhai", "pong.rhai"]),
    )
    .await;
    let looping = info(&f.scripts, "loop.rhai");
    assert_eq!(looping.state, ScriptState::Failed);
    assert!(looping.error.unwrap().contains("interrupted"));
    assert_eq!(info(&f.scripts, "pong.rhai").state, ScriptState::Running);
}

#[tokio::test]
async fn a_syntax_error_or_a_throw_at_load_is_reported() {
    let f = fixture(
        &[("bad.rhai", "on("), ("throws.rhai", "throw \"boom\";")],
        settings(&["bad.rhai", "throws.rhai"]),
    )
    .await;
    let bad = info(&f.scripts, "bad.rhai");
    assert_eq!(bad.state, ScriptState::Failed);
    assert!(bad.error.is_some());
    let throws = info(&f.scripts, "throws.rhai");
    assert_eq!(throws.state, ScriptState::Failed);
    let e = throws.error.unwrap();
    assert!(e.contains("boom"), "{e}");
}

#[tokio::test]
async fn a_script_cannot_register_handlers_without_end() {
    let f = fixture(
        &[("many.rhai", "loop { on(\"connected\", |e| {}); }")],
        settings(&["many.rhai"]),
    )
    .await;
    let many = info(&f.scripts, "many.rhai");
    assert_eq!(many.state, ScriptState::Failed);
    let e = many.error.unwrap();
    assert!(e.contains("event handlers"), "{e}");
}

#[tokio::test]
async fn a_script_sees_no_files_network_processes_or_modules() {
    let f = fixture(
        &[
            ("import.rhai", r#"import "fs" as fs;"#),
            ("eval.rhai", r#"eval("1 + 1");"#),
            ("open.rhai", r#"open("/etc/passwd");"#),
        ],
        settings(&["import.rhai", "eval.rhai", "open.rhai"]),
    )
    .await;
    for name in ["import.rhai", "eval.rhai", "open.rhai"] {
        assert_eq!(info(&f.scripts, name).state, ScriptState::Failed, "{name}");
    }
}

#[tokio::test]
async fn a_script_cannot_catch_the_timeout() {
    let source = r#"
        on("connected", |e| {
            try { loop {} } catch { send_private_message("caught", "x"); }
        });
    "#;
    let f = fixture(&[("c.rhai", source)], settings(&["c.rhai"])).await;
    f.events
        .send(EngineEvent::Connected {
            username: "me".into(),
        })
        .unwrap();
    until("the failure", || info(&f.scripts, "c.rhai").errors == 1).await;
    assert!(f.host.actions().is_empty());
}

#[tokio::test]
async fn a_script_is_held_to_its_memory_limit() {
    let source = r#"
        on("connected", |e| { let hog = []; loop { let line = ""; line.pad(1000, 'x'); hog.push(line); } });
    "#;
    let settings = ScriptSettings {
        memory_limit_mb: 4,
        timeout_ms: 5000,
        ..settings(&["hog.rhai"])
    };
    let f = fixture(&[("hog.rhai", source)], settings).await;
    f.events
        .send(EngineEvent::Connected {
            username: "me".into(),
        })
        .unwrap();
    until("the failure", || info(&f.scripts, "hog.rhai").errors == 1).await;
    let error = info(&f.scripts, "hog.rhai").error.unwrap();
    assert!(error.to_lowercase().contains("memory"), "{error}");
}

#[tokio::test]
async fn actions_are_limited_and_a_host_refusal_reaches_the_script() {
    let source = r#"
        on("private_message", |event| {
            try {
                download(event.user, "a\\b.flac", 12);
                say_in_room("room", "x");
            } catch (error) {
                send_private_message("log", error.to_string());
            }
        });
    "#;
    let settings = ScriptSettings {
        actions_per_minute: 3,
        ..settings(&["flood.rhai"])
    };
    let f = fixture(&[("flood.rhai", source)], settings).await;
    for _ in 0..3 {
        f.events.send(message("bob", "go")).unwrap();
    }
    until("three events handled", || {
        info(&f.scripts, "flood.rhai").handled == 3
    })
    .await;
    let actions = f.host.actions();
    // Three tokens: a download and a room message, then a download; the room message and
    // later calls are refused with the limit's message, which the script cannot send either.
    assert_eq!(
        actions
            .iter()
            .filter(|a| matches!(a, Action::Download(..)))
            .count(),
        2
    );
    assert!(actions.contains(&Action::Download("bob".into(), "a\\b.flac".into(), 12)));
    assert!(!actions.iter().any(|a| matches!(a, Action::Private(..))));
    assert!(info(&f.scripts, "flood.rhai").errors >= 1);

    let g = fixture(&[("d.rhai", source)], settings_with(&["d.rhai"])).await;
    g.events.send(message("banned", "go")).unwrap();
    until("the refusal", || {
        g.host
            .actions()
            .contains(&Action::Private("log".into(), "that user is banned".into()))
    })
    .await;
}

fn settings_with(enabled: &[&str]) -> ScriptSettings {
    settings(enabled)
}

#[tokio::test]
async fn timers_run_and_can_be_cleared() {
    let source = r#"
        on("connected", |event| {
            let who = event.username;
            set_timeout(20, || send_private_message(who, "later"));
            let id = set_timeout(20, || send_private_message("x", "cancelled"));
            clear_timer(id);
        });
    "#;
    let f = fixture(&[("t.rhai", source)], settings(&["t.rhai"])).await;
    f.events
        .send(EngineEvent::Connected {
            username: "me".into(),
        })
        .unwrap();
    until("the timer", || !f.host.actions().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        f.host.actions(),
        vec![Action::Private("me".into(), "later".into())]
    );
}

#[tokio::test]
async fn a_throwing_handler_does_not_stop_the_others_and_is_reported() {
    let source = r#"
        on("room_message", |e| { throw "first"; });
        on("room_message", |e| say_in_room(e.room, "second " + e.user));
        on("typo", || {});
    "#;
    // `on("typo")` throws at load: the unknown name is a mistake worth failing for.
    let f = fixture(&[("x.rhai", source)], settings(&["x.rhai"])).await;
    let script = info(&f.scripts, "x.rhai");
    assert_eq!(script.state, ScriptState::Failed);
    assert!(script.error.unwrap().contains("unknown event 'typo'"));

    let fixed = source.replace("on(\"typo\", || {});", "");
    std::fs::write(f.dir.path().join("x.rhai"), fixed).unwrap();
    f.scripts.set_enabled("x.rhai", true).await.unwrap();
    f.events
        .send(EngineEvent::Room(RoomEvent::Message {
            room: "indie".into(),
            username: "bob".into(),
            message: "hi".into(),
        }))
        .unwrap();
    until("the second handler", || !f.host.actions().is_empty()).await;
    assert_eq!(
        f.host.actions(),
        vec![Action::Room("indie".into(), "second bob".into())]
    );
    let script = info(&f.scripts, "x.rhai");
    assert_eq!(script.errors, 1);
    assert!(script.error.unwrap().contains("first"));
}

#[tokio::test]
async fn events_the_process_raises_itself_reach_scripts() {
    let source = r#"
        on("automation_job_completed", |e| log("imported " + e.title));
        print(#{ a: 1 });
    "#;
    let f = fixture(&[("a.rhai", source)], settings(&["a.rhai"])).await;
    f.scripts.dispatch(Event::new(
        EventKind::AutomationJobCompleted,
        json!({"title": "Geogaddi"}),
    ));
    until("the log line", || {
        info(&f.scripts, "a.rhai")
            .log
            .iter()
            .any(|line| line == "[info] imported Geogaddi")
    })
    .await;
    assert!(
        info(&f.scripts, "a.rhai")
            .log
            .contains(&"[info] #{\"a\": 1}".to_owned())
    );
}

#[tokio::test]
async fn only_rhai_files_of_the_folder_are_scripts() {
    let f = fixture(
        &[
            ("a.rhai", ""),
            (".hidden.rhai", ""),
            ("notes.txt", ""),
            ("b.RHAI", ""),
        ],
        settings(&[]),
    )
    .await;
    std::fs::create_dir(f.dir.path().join("sub.rhai")).unwrap();
    let names: Vec<String> = f
        .scripts
        .reload()
        .await
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, vec!["a.rhai"]);
    assert!(Path::new(&f.dir.path().join("sub.rhai")).is_dir());
}
