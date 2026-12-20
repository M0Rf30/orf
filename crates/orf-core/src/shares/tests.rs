// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use soulseek_rs::ShareIndex;

use super::*;
use crate::store::FileAttributes;

/// Counts how often it is asked, and reports the file size as the bitrate so attributes can be
/// told apart.
#[derive(Default)]
struct CountingProbe(AtomicUsize);

impl AttributeProbe for CountingProbe {
    fn probe(&self, path: &Path) -> FileAttributes {
        self.0.fetch_add(1, Ordering::SeqCst);
        FileAttributes {
            bitrate: fs::metadata(path)
                .ok()
                .and_then(|m| u32::try_from(m.len()).ok()),
            ..FileAttributes::default()
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    probe: Arc<CountingProbe>,
    access: Arc<BuddyAccess>,
    shares: Arc<Shares>,
}

fn fixture(settings: &ShareSettings) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let probe = Arc::new(CountingProbe::default());
    let access = Arc::new(BuddyAccess::new(Some("me")));
    let shares =
        Arc::new(Shares::new(store.clone(), access.clone(), probe.clone(), settings).unwrap());
    Fixture {
        dir,
        store,
        probe,
        access,
        shares,
    }
}

fn put(dir: &Path, rel: &str, bytes: usize) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![0_u8; bytes]).unwrap();
}

fn root(dir: &Path, name: &str, level: PermissionLevel) -> ShareRootConfig {
    ShareRootConfig {
        path: dir.to_owned(),
        name: Some(name.to_owned()),
        level,
    }
}

fn paths(hits: &[SharedFileHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.virtual_path.as_str()).collect()
}

#[test]
fn a_scan_indexes_files_under_the_roots_virtual_name() {
    let fx = fixture(&ShareSettings::default());
    let music = fx.dir.path().join("music");
    put(&music, "Enya/Watermark/01 Orinoco Flow.flac", 300);
    put(&music, "Enya/readme.txt", 5);
    fx.shares
        .set_roots(&[root(&music, "Tunes", PermissionLevel::Public)])
        .unwrap();
    let report = fx.shares.rescan();
    assert_eq!((report.added, report.unchanged), (2, 0));
    assert_eq!((fx.shares.file_count(), fx.shares.folder_count()), (2, 2));

    let hits = fx.shares.search("enya orinoco", "anyone", 10);
    assert_eq!(
        paths(&hits),
        ["Tunes\\Enya\\Watermark\\01 Orinoco Flow.flac"]
    );
    assert_eq!(
        (hits[0].size, hits[0].attributes.clone()),
        (300, vec![(0, 300), (2, 0)])
    );
    let resolved = fx.shares.resolve("anyone", &hits[0].virtual_path).unwrap();
    assert_eq!(
        resolved.real_path,
        music.join("Enya/Watermark/01 Orinoco Flow.flac")
    );
    let folder = fx.shares.folder_contents("anyone", "Tunes\\Enya").unwrap();
    assert_eq!(folder.directories[0].files[0].name, "readme.txt");
}

#[test]
fn a_second_scan_reads_only_what_changed() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("m");
    put(&dir, "a.mp3", 10);
    put(&dir, "b.mp3", 20);
    put(&dir, "sub/c.mp3", 30);
    fx.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();
    assert_eq!(fx.probe.0.load(Ordering::SeqCst), 3);

    let again = fx.shares.rescan();
    assert_eq!(
        (again.added, again.updated, again.removed, again.unchanged),
        (0, 0, 0, 3)
    );
    assert_eq!(
        fx.probe.0.load(Ordering::SeqCst),
        3,
        "unchanged files are not probed again"
    );

    // Same size but a newer mtime counts as changed; so does a new size.
    let touched = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("a.mp3"))
        .unwrap();
    touched
        .set_modified(SystemTime::now() + Duration::from_secs(120))
        .unwrap();
    put(&dir, "b.mp3", 25);
    fs::remove_file(dir.join("sub/c.mp3")).unwrap();
    put(&dir, "d.mp3", 1);
    let report = fx.shares.rescan();
    assert_eq!(
        (
            report.added,
            report.updated,
            report.removed,
            report.unchanged
        ),
        (1, 2, 1, 0)
    );
    assert_eq!(fx.probe.0.load(Ordering::SeqCst), 3 + 3);

    assert!(fx.shares.search("c mp3", "u", 10).is_empty());
    assert_eq!(
        fx.shares.search("b", "u", 10)[0].attributes,
        [(0, 25), (2, 0)]
    );
    assert_eq!(fx.shares.search("d", "u", 10).len(), 1);
    assert_eq!(fx.shares.folder_count(), 1);
}

#[test]
fn the_store_alone_rebuilds_the_index_without_touching_the_disk() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("m");
    put(&dir, "Artist/Album/song.flac", 42);
    fx.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();
    fs::remove_dir_all(&dir).unwrap();

    let reopened = Shares::new(
        fx.store.clone(),
        fx.access.clone(),
        fx.probe.clone(),
        &ShareSettings::default(),
    )
    .unwrap();
    assert_eq!(reopened.file_count(), 1);
    assert_eq!(
        paths(&reopened.search("song", "u", 5)),
        ["M\\Artist\\Album\\song.flac"]
    );
}

#[test]
fn a_root_that_cannot_be_read_keeps_its_files() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("usb");
    put(&dir, "song.mp3", 1);
    fx.shares
        .set_roots(&[root(&dir, "USB", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();
    let gone = fx.dir.path().join("usb-unplugged");
    fs::rename(&dir, &gone).unwrap();
    let report = fx.shares.rescan();
    assert_eq!(report.unreadable_roots, 1);
    assert_eq!(
        fx.shares.file_count(),
        1,
        "an unmounted drive is not an empty one"
    );
    assert!(matches!(
        fx.shares.rescan_root(fx.shares.roots()[0].id),
        Err(ShareError::Root { .. })
    ));
    assert!(matches!(
        fx.shares.rescan_root(9999),
        Err(ShareError::NoSuchRoot)
    ));
}

#[test]
fn filters_hidden_names_and_links_are_left_out() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("m");
    put(&dir, "keep.mp3", 1);
    put(&dir, "desktop.ini", 1);
    put(&dir, "Thumbs.db", 1);
    put(&dir, ".hidden.mp3", 1);
    put(&dir, ".cache/inside.mp3", 1);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&dir, dir.join("loop")).unwrap();
        std::os::unix::fs::symlink(dir.join("keep.mp3"), dir.join("link.mp3")).unwrap();
    }
    fx.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();
    let mut names: Vec<String> = fx
        .shares
        .browse_listing("u")
        .directories
        .into_iter()
        .flat_map(|d| d.files.into_iter().map(|f| f.name))
        .collect();
    names.sort();
    #[cfg(unix)]
    assert_eq!(names, ["keep.mp3", "link.mp3"]);
    #[cfg(not(unix))]
    assert_eq!(names, ["keep.mp3"]);

    let open = fixture(&ShareSettings {
        hidden: true,
        filters: vec![],
        ..ShareSettings::default()
    });
    open.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    open.shares.rescan();
    assert!(open.shares.file_count() >= 6);
}

#[test]
fn a_bad_filter_is_reported() {
    let result = Shares::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(BuddyAccess::new(None)),
        Arc::new(CountingProbe::default()),
        &ShareSettings {
            filters: vec!["(".into()],
            ..ShareSettings::default()
        },
    );
    assert!(matches!(result, Err(ShareError::Filter(_))));
}

#[test]
fn each_user_sees_the_levels_their_status_allows() {
    let fx = fixture(&ShareSettings {
        reveal_trusted: true,
        ..ShareSettings::default()
    });
    let (a, b, c) = (
        fx.dir.path().join("a"),
        fx.dir.path().join("b"),
        fx.dir.path().join("c"),
    );
    put(&a, "song one.mp3", 1);
    put(&b, "song two.mp3", 1);
    put(&c, "song three.mp3", 1);
    fx.shares
        .set_roots(&[
            root(&a, "Open", PermissionLevel::Public),
            root(&b, "Friends", PermissionLevel::Buddy),
            root(&c, "Inner", PermissionLevel::Trusted),
        ])
        .unwrap();
    fx.shares.rescan();
    fx.access.set("pal", PermissionLevel::Buddy);
    fx.access.set("best", PermissionLevel::Trusted);

    let seen = |user: &str| -> Vec<(String, bool)> {
        fx.shares
            .search("song", user, 10)
            .into_iter()
            .map(|h| (h.virtual_path, h.locked))
            .collect()
    };
    assert_eq!(
        seen("stranger"),
        [
            ("Inner\\song three.mp3".into(), true),
            ("Open\\song one.mp3".into(), false)
        ]
    );
    assert_eq!(seen("pal").len(), 3);
    assert!(
        seen("pal")
            .iter()
            .any(|(path, locked)| path.starts_with("Inner") && *locked)
    );
    assert!(seen("best").iter().all(|(_, locked)| !locked));
    // The user's own name is public whatever the buddy list says.
    fx.access.set("me", PermissionLevel::Trusted);
    assert_eq!(seen("me"), seen("stranger"));

    assert!(
        fx.shares
            .resolve("stranger", "Friends\\song two.mp3")
            .is_none()
    );
    assert!(
        fx.shares
            .resolve("stranger", "Inner\\song three.mp3")
            .is_none(),
        "locked is not downloadable"
    );
    assert!(fx.shares.resolve("pal", "Friends\\song two.mp3").is_some());
    assert!(fx.shares.resolve("best", "Inner\\song three.mp3").is_some());
    let browse = fx.shares.browse_listing("stranger");
    assert_eq!(browse.directories.len(), 1);
    assert_eq!(browse.locked_directories.len(), 1);
    assert!(fx.shares.folder_contents("stranger", "Friends").is_none());
}

#[test]
fn roots_get_unique_clean_names_and_removed_roots_take_their_files_along() {
    let fx = fixture(&ShareSettings::default());
    let one = fx.dir.path().join("one/Music");
    let two = fx.dir.path().join("two/Music");
    put(&one, "a.mp3", 1);
    put(&two, "b.mp3", 1);
    fx.shares
        .set_roots(&[
            ShareRootConfig {
                path: one.clone(),
                name: None,
                level: PermissionLevel::Public,
            },
            ShareRootConfig {
                path: two.clone(),
                name: None,
                level: PermissionLevel::Public,
            },
        ])
        .unwrap();
    let names: Vec<_> = fx.shares.roots().into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["Music", "Music1"]);
    fx.shares.rescan();
    assert_eq!(fx.shares.file_count(), 2);
    fx.shares
        .set_roots(&[ShareRootConfig {
            path: two,
            name: Some("a/b\\..".into()),
            level: PermissionLevel::Buddy,
        }])
        .unwrap();
    assert_eq!(fx.shares.roots().len(), 1);
    assert_eq!(fx.shares.roots()[0].name, "a_b_..");
    assert_eq!(fx.shares.roots()[0].level, PermissionLevel::Buddy);
    assert_eq!(
        paths(&fx.shares.search("b", "pal-not-buddy", 5)),
        Vec::<&str>::new()
    );
    assert_eq!(fx.shares.file_count(), 1);
    assert_eq!(clean_root_name(".."), "__");
    assert_eq!(clean_root_name("  "), "Shared");
}

#[test]
fn the_tagcore_probe_reads_a_wav_header() {
    let dir = tempfile::tempdir().unwrap();
    // One second of 16-bit mono silence at 44.1 kHz.
    let samples = 44_100_u32;
    let data_len = samples * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1_u16.to_le_bytes()); // mono
    wav.extend_from_slice(&44_100_u32.to_le_bytes());
    wav.extend_from_slice(&(44_100_u32 * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(wav.len() + data_len as usize, 0);
    let path = dir.path().join("silence.wav");
    fs::write(&path, wav).unwrap();
    fs::write(dir.path().join("notes.txt"), "not audio").unwrap();

    let attributes = TagcoreProbe.probe(&path);
    assert_eq!(attributes.sample_rate, Some(44_100));
    assert_eq!(attributes.bit_depth, Some(16));
    assert_eq!(attributes.duration, Some(1));
    assert_eq!(
        TagcoreProbe.probe(&dir.path().join("notes.txt")),
        FileAttributes::default()
    );
    assert_eq!(
        TagcoreProbe.probe(&dir.path().join("missing.flac")),
        FileAttributes::default()
    );
}

#[test]
fn the_watcher_picks_up_new_and_deleted_files() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("m");
    put(&dir, "old song.mp3", 1);
    fx.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();
    // What the callback sees is the count the server must be told: already the new one.
    let announced = Arc::new(std::sync::Mutex::new(Vec::new()));
    let watcher = {
        let (shares, announced) = (fx.shares.clone(), announced.clone());
        fx.shares
            .watch(Duration::from_millis(100), move || {
                let (_, files) = soulseek_rs::ShareIndex::counts(&*shares);
                announced.lock().unwrap().push(files);
            })
            .unwrap()
    };

    let eventually = |check: &dyn Fn() -> bool| {
        for _ in 0..100 {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    };
    put(&dir, "new/fresh tune.mp3", 2);
    assert!(
        eventually(&|| !fx.shares.search("fresh", "u", 5).is_empty()),
        "a new file shows up"
    );
    assert!(
        eventually(&|| announced.lock().unwrap().contains(&2)),
        "the rescan is announced with the new count, got {:?}",
        announced.lock().unwrap()
    );
    fs::remove_file(dir.join("old song.mp3")).unwrap();
    assert!(
        eventually(&|| fx.shares.search("old", "u", 5).is_empty()),
        "a deleted file goes"
    );
    drop(watcher);
}

#[test]
fn watching_a_missing_root_is_skipped() {
    let fx = fixture(&ShareSettings::default());
    let dir = fx.dir.path().join("m");
    put(&dir, "a.mp3", 1);
    fx.shares
        .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert!(fx.shares.watch(Duration::from_millis(10), || {}).is_ok());
}

#[test]
fn roots_can_swap_names_and_be_replaced_by_a_namesake() {
    let f = fixture(&ShareSettings::default());
    let (a, b) = (f.dir.path().join("a"), f.dir.path().join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    f.shares
        .set_roots(&[
            root(&a, "One", PermissionLevel::Public),
            root(&b, "Two", PermissionLevel::Public),
        ])
        .unwrap();
    f.shares
        .set_roots(&[
            root(&a, "Two", PermissionLevel::Public),
            root(&b, "One", PermissionLevel::Public),
        ])
        .unwrap();
    let names: Vec<_> = f
        .shares
        .roots()
        .into_iter()
        .map(|r| (r.name, r.path))
        .collect();
    assert!(names.contains(&("Two".to_owned(), a.to_string_lossy().into_owned())));
    assert!(names.contains(&("One".to_owned(), b.to_string_lossy().into_owned())));
    f.shares
        .set_roots(&[root(&b, "Two", PermissionLevel::Public)])
        .unwrap();
    assert_eq!(f.shares.roots().len(), 1);
}

fn remote(path: &str) -> crate::relay::RemoteFile {
    crate::relay::RemoteFile {
        virtual_path: path.to_owned(),
        size: 7,
        attributes: FileAttributes::default(),
    }
}

#[test]
fn an_agents_files_are_searched_beside_ours_and_survive_a_reload() {
    let fx = fixture(&ShareSettings::default());
    let music = fx.dir.path().join("music");
    put(&music, "local song.mp3", 5);
    fx.shares
        .set_roots(&[root(&music, "Local", PermissionLevel::Public)])
        .unwrap();
    fx.shares.rescan();

    let update = fx.shares.replace_host(
        "pi",
        &[
            remote("Remote\\far away song.mp3"),
            // An agent may not take a folder name a local root has, nor use a path that is none.
            remote("Local\\imposter song.mp3"),
            remote("no-folder.mp3"),
        ],
    );
    assert_eq!((update.shared, update.skipped), (1, 2));
    assert_eq!(fx.shares.search("song", "anyone", 10).len(), 2);
    let resolved = fx
        .shares
        .resolve("anyone", "remote\\FAR AWAY SONG.mp3")
        .unwrap();
    assert!(resolved.real_path.starts_with(fx.shares.spool_dir()));
    assert_eq!(fx.shares.hosts(), [("pi".to_owned(), 1)]);

    // What the store knows is rebuilt; the agents' files are not in it.
    fx.shares.reload().unwrap();
    assert_eq!(fx.shares.file_count(), 2);
    // A second agent cannot take a path the first has.
    let second = fx
        .shares
        .replace_host("other", &[remote("Remote\\far away song.mp3")]);
    assert_eq!((second.shared, second.skipped), (0, 1));

    let exported: Vec<_> = fx
        .shares
        .export_public()
        .into_iter()
        .map(|file| file.virtual_path)
        .collect();
    assert_eq!(exported, ["Local\\local song.mp3"]);
    assert!(
        fx.shares
            .resolve_public("Remote\\far away song.mp3")
            .is_none()
    );
    assert!(fx.shares.resolve_public("Local\\local song.mp3").is_some());

    fx.shares.remove_host("pi");
    assert_eq!(fx.shares.file_count(), 1);
    assert!(fx.shares.hosts().is_empty());
}

#[cfg(unix)]
#[test]
fn links_leaving_the_roots_are_shared_only_when_followed() {
    let outside = tempfile::tempdir().unwrap();
    put(outside.path(), "secret.mp3", 3);
    let build = |follow_symlinks: bool| {
        let fx = fixture(&ShareSettings {
            follow_symlinks,
            ..ShareSettings::default()
        });
        let dir = fx.dir.path().join("m");
        put(&dir, "real.mp3", 1);
        std::os::unix::fs::symlink(dir.join("real.mp3"), dir.join("inside.mp3")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.mp3"), dir.join("out.mp3")).unwrap();
        fx.shares
            .set_roots(&[root(&dir, "M", PermissionLevel::Public)])
            .unwrap();
        fx.shares.rescan();
        let mut names: Vec<String> = fx
            .shares
            .browse_listing("u")
            .directories
            .into_iter()
            .flat_map(|d| d.files.into_iter().map(|f| f.name))
            .collect();
        names.sort();
        names
    };
    assert_eq!(build(true), ["inside.mp3", "out.mp3", "real.mp3"]);
    assert_eq!(build(false), ["inside.mp3", "real.mp3"]);
}
