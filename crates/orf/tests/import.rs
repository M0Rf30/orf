// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orf import`, run as the binary, on the anonymised fixtures of orf-core.

use std::path::PathBuf;
use std::process::{Command, Output};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../orf-core/tests/fixtures")
}

fn orf(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_orf"))
        .env_clear()
        .env("ORF_DATABASE", dir.path().join("orf.db"))
        .arg("--config")
        .arg(dir.path().join("orf.toml"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn nicotine_settings_and_history_are_imported_once() {
    let dir = tempfile::tempdir().unwrap();
    let nicotine = fixtures().join("nicotine");
    let config = nicotine.join("config");
    let args = [
        "import",
        "nicotine",
        "--config",
        config.to_str().unwrap(),
        "--data",
        nicotine.to_str().unwrap(),
    ];
    let output = orf(&dir, &args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("3 buddies") && stdout.contains("7 transfers"),
        "{stdout}"
    );
    let toml = std::fs::read_to_string(dir.path().join("orf.toml")).unwrap();
    assert!(
        toml.contains("username = \"alice_example\"") && toml.contains("[[shares.roots]]"),
        "{toml}"
    );

    let second = orf(&dir, &args);
    assert!(
        String::from_utf8_lossy(&second.stdout)
            .contains("0 buddies, 0 list entries, 0 wishlist entries, 0 transfers")
    );
    assert!(dir.path().join("orf.toml.bak").exists());
}

#[test]
fn dry_runs_change_nothing_and_slskd_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = fixtures().join("slskd/slskd.yml");
    let output = orf(
        &dir,
        &[
            "import",
            "slskd",
            yaml.to_str().unwrap(),
            "--database",
            "/nonexistent",
            "--dry-run",
        ],
    );
    // The history file was asked for by name, so its absence is an error, even in a dry run.
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = orf(
        &dir,
        &["import", "slskd", yaml.to_str().unwrap(), "--dry-run"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("vps.slsknet.org:2271") && stdout.contains("[uploads.groups.my_buddies]"),
        "{stdout}"
    );
    assert!(!dir.path().join("orf.toml").exists() && !dir.path().join("orf.db").exists());
}

#[test]
fn a_missing_source_exits_with_the_usage_code() {
    let dir = tempfile::tempdir().unwrap();
    let output = orf(
        &dir,
        &[
            "import",
            "nicotine",
            "--config",
            "/nonexistent/config",
            "--data",
            "/nonexistent",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("/nonexistent/config"));
}
