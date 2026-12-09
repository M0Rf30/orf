// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The social-list commands, run as the binary against a database of their own.

use std::process::{Command, Output};

fn orf(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    let config = dir.path().join("orf.toml");
    if !config.exists() {
        std::fs::write(&config, "").unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_orf"))
        .env_clear()
        .env("ORF_DATABASE", dir.path().join("orf.db"))
        .arg("--config")
        .arg(dir.path().join("orf.toml"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_lists_are_edited_from_the_command_line_and_kept_between_runs() {
    let dir = tempfile::tempdir().unwrap();
    stdout(&orf(
        &dir,
        &["buddy", "add", "amy", "--note", "friend", "--prioritized"],
    ));
    stdout(&orf(&dir, &["buddy", "add", "bob"]));
    stdout(&orf(&dir, &["buddy", "trust", "bob"]));
    assert_eq!(
        stdout(&orf(&dir, &["buddy", "list"])),
        "amy\tprioritized\tfriend\nbob\ttrusted\t\n"
    );
    stdout(&orf(&dir, &["buddy", "note", "bob", "ripper"]));
    stdout(&orf(&dir, &["buddy", "remove", "amy"]));
    assert_eq!(
        stdout(&orf(&dir, &["buddy", "list"])),
        "bob\ttrusted\tripper\n"
    );

    stdout(&orf(&dir, &["ban", "leech", "--reason", "no shares"]));
    stdout(&orf(&dir, &["ignore", "spam"]));
    stdout(&orf(
        &dir,
        &["ip-block", "add", "10.0.0.0/8", "--reason", "lan"],
    ));
    assert_eq!(stdout(&orf(&dir, &["ban", "--list"])), "leech\tno shares\n");
    assert_eq!(stdout(&orf(&dir, &["ignore", "--list"])), "spam\t\n");
    assert_eq!(
        stdout(&orf(&dir, &["ip-block", "list"])),
        "10.0.0.0/8\tlan\n"
    );

    stdout(&orf(&dir, &["unban", "leech"]));
    stdout(&orf(&dir, &["unignore", "spam"]));
    stdout(&orf(&dir, &["ip-block", "remove", "10.0.0.0/8"]));
    for list in [["ban", "--list"], ["ignore", "--list"]] {
        assert_eq!(stdout(&orf(&dir, &list)), "");
    }
    assert_eq!(stdout(&orf(&dir, &["ip-block", "list"])), "");
}

#[test]
fn a_bad_address_or_an_unknown_entry_exits_with_the_usage_code() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["ip-block", "add", "nonsense"][..],
        &["unban", "nobody"],
        &["buddy", "trust", "nobody"],
    ] {
        assert_eq!(orf(&dir, args).status.code(), Some(2), "{args:?}");
    }
}
