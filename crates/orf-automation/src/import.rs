// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Import: tagged files move from the staging folder into the library, named by the script.

use std::fs;
use std::path::{Path, PathBuf};

use orf_core::settings::Conflict;
use tagcore::naming::Script;
use tagcore::place::{ConflictPolicy, Placed, Target, common_dir, file_extension, place_all};
use tagcore::{CoverImage, Metadata};

/// Where an import put the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The deepest folder that holds every imported file (the album folder).
    pub dir: PathBuf,
    /// Each file where it landed, in the order given; `None` for a file `Conflict::Skip` left
    /// out.
    pub files: Vec<Option<PathBuf>>,
}

/// Moves each `(file, tags)` to `library_dir/<script rendered with tags>.<file's extension>`
/// (lowercase), creating folders. A rename across file systems falls back to copy and
/// remove. When the destination exists, `conflict` decides: `Rename` adds ` (1)`, ` (2)`, …;
/// `Overwrite` replaces it; `Skip` leaves it and deletes the staged file. A file that renders to
/// a destination an earlier file of the same call took is always renamed, whatever `conflict`
/// says, so the files of one release never replace each other.
///
/// Running it again after an interruption is safe: a file whose source is gone but whose
/// destination exists counts as imported (at the name it was meant for; [`import_resuming`]
/// knows where it really went). A destination, or under `Rename` a numbered variant of it, that
/// is a byte-for-byte copy of the staged file (a copy that was interrupted before the staged
/// file was removed) is not duplicated: the staged file is just removed and the copy counts.
///
/// With `cover`, writes it as `cover.<jpg|png|…>` in [`Imported::dir`] unless one is there.
/// Blocking.
pub fn import(
    files: &[(PathBuf, Metadata)],
    library_dir: &Path,
    script: &Script,
    conflict: Conflict,
    cover: Option<&CoverImage>,
) -> Result<Imported, String> {
    import_resuming(
        files,
        library_dir,
        script,
        conflict,
        cover,
        &mut Placed::default(),
    )
}

/// As [`import`], and `placed` keeps what each file did, so calling it again with the same
/// files and `placed` after a failure reports the path every earlier file really landed at,
/// numbered or not, and does not touch them again.
pub fn import_resuming(
    files: &[(PathBuf, Metadata)],
    library_dir: &Path,
    script: &Script,
    conflict: Conflict,
    cover: Option<&CoverImage>,
    placed: &mut Placed,
) -> Result<Imported, String> {
    // Where every file belongs, skipped ones included, for the album folder.
    let mut homes: Vec<PathBuf> = Vec::with_capacity(files.len());
    let mut items = Vec::with_capacity(files.len());
    for (source, tags) in files {
        let ext = file_extension(source);
        let relative = script.render_file(tags, Some(&ext));
        let target = Target::new(library_dir, &relative, &ext);
        homes.push(target.numbered(0));
        items.push((source.clone(), target));
    }
    let landed = place_all(&items, policy(conflict), placed)?;

    let dir = common_dir(&homes).unwrap_or_else(|| library_dir.to_path_buf());
    if let Some(cover) = cover
        && !homes.is_empty()
    {
        write_cover(&dir, cover)?;
    }
    Ok(Imported { dir, files: landed })
}

/// What a [`Conflict`] setting means to the placement.
fn policy(conflict: Conflict) -> ConflictPolicy {
    match conflict {
        Conflict::Rename => ConflictPolicy::Rename,
        Conflict::Overwrite => ConflictPolicy::Overwrite,
        Conflict::Skip => ConflictPolicy::Skip,
    }
}

/// Writes `cover.<ext>` in `dir` unless a `cover.*` is already there.
fn write_cover(dir: &Path, cover: &CoverImage) -> Result<(), String> {
    let has_cover = fs::read_dir(dir)
        .map(|entries| {
            entries.flatten().any(|entry| {
                Path::new(&entry.file_name())
                    .file_stem()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case("cover"))
            })
        })
        .unwrap_or(false);
    if has_cover {
        return Ok(());
    }
    let path = dir.join(format!("cover.{}", cover_extension(cover)));
    let temporary = dir.join(".cover.orf-part");
    fs::write(&temporary, &cover.data)
        .and_then(|()| fs::rename(&temporary, &path))
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!("cannot write {}: {error}", path.display())
        })
}

/// `image/jpeg` → `jpg`; a type nobody knows is told from the data's first bytes, and a
/// picture that is neither is called `jpg`, the usual cover.
fn cover_extension(cover: &CoverImage) -> &'static str {
    let mime = cover.mime.trim().to_ascii_lowercase();
    match mime.strip_prefix("image/").unwrap_or(&mime) {
        "jpeg" | "jpg" | "pjpeg" => "jpg",
        "png" => "png",
        "gif" => "gif",
        "webp" => "webp",
        "bmp" => "bmp",
        "tiff" => "tif",
        "avif" => "avif",
        _ => {
            let data = &cover.data;
            if data.starts_with(&[0x89, b'P', b'N', b'G']) {
                "png"
            } else if data.starts_with(b"GIF8") {
                "gif"
            } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
                "webp"
            } else {
                "jpg"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tagcore::ImageType;

    use super::*;

    fn script() -> Script {
        Script::parse("%artist%/%album%/$num(%tracknumber%,2) %title%").unwrap()
    }

    fn tags(track: u32, title: &str) -> Metadata {
        let mut tags = Metadata::new();
        tags.set("artist", "Artist");
        tags.set("album", "Album");
        tags.set("tracknumber", track.to_string());
        tags.set("title", title);
        tags
    }

    fn staged(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let staging = root.path().join("staging");
        let library = root.path().join("library");
        fs::create_dir_all(&staging).unwrap();
        (root, staging, library)
    }

    #[test]
    fn moves_into_the_named_folders() {
        let (_root, staging, library) = setup();
        let one = staged(&staging, "a.FLAC", "one");
        let two = staged(&staging, "b.mp3", "two");
        let imported = import(
            &[
                (one.clone(), tags(1, "First")),
                (two.clone(), tags(2, "Second")),
            ],
            &library,
            &script(),
            Conflict::Rename,
            None,
        )
        .unwrap();
        let album = library.join("Artist/Album");
        assert_eq!(imported.dir, album);
        assert_eq!(
            imported.files,
            [
                Some(album.join("01 First.flac")),
                Some(album.join("02 Second.mp3"))
            ]
        );
        assert_eq!(
            fs::read_to_string(album.join("01 First.flac")).unwrap(),
            "one"
        );
        assert!(!one.exists() && !two.exists());
    }

    #[test]
    fn rename_numbers_the_new_file() {
        let (_root, staging, library) = setup();
        let first = staged(&staging, "a.flac", "old");
        import(
            &[(first, tags(1, "T"))],
            &library,
            &script(),
            Conflict::Rename,
            None,
        )
        .unwrap();
        let second = staged(&staging, "b.flac", "new");
        let third = staged(&staging, "c.flac", "newer");
        let imported = import(
            &[(second, tags(1, "T")), (third, tags(1, "T"))],
            &library,
            &script(),
            Conflict::Rename,
            None,
        )
        .unwrap();
        let album = library.join("Artist/Album");
        assert_eq!(
            imported.files,
            [
                Some(album.join("01 T (1).flac")),
                Some(album.join("01 T (2).flac"))
            ]
        );
        assert_eq!(fs::read_to_string(album.join("01 T.flac")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(album.join("01 T (1).flac")).unwrap(),
            "new"
        );
    }

    #[test]
    fn skip_keeps_the_library_file_and_deletes_the_staged_one() {
        let (_root, staging, library) = setup();
        let first = staged(&staging, "a.flac", "old");
        import(
            &[(first, tags(1, "T"))],
            &library,
            &script(),
            Conflict::Skip,
            None,
        )
        .unwrap();
        let second = staged(&staging, "b.flac", "new");
        let other = staged(&staging, "c.flac", "other");
        let imported = import(
            &[(second.clone(), tags(1, "T")), (other, tags(2, "U"))],
            &library,
            &script(),
            Conflict::Skip,
            None,
        )
        .unwrap();
        let album = library.join("Artist/Album");
        assert_eq!(imported.files, [None, Some(album.join("02 U.flac"))]);
        assert_eq!(imported.dir, album);
        assert_eq!(fs::read_to_string(album.join("01 T.flac")).unwrap(), "old");
        assert!(!second.exists());
    }

    #[test]
    fn files_of_one_batch_never_replace_each_other() {
        for conflict in [Conflict::Overwrite, Conflict::Skip, Conflict::Rename] {
            let (_root, staging, library) = setup();
            let one = staged(&staging, "a.flac", "one");
            let two = staged(&staging, "b.flac", "two");
            let imported = import(
                &[(one, tags(1, "T")), (two, tags(1, "T"))],
                &library,
                &script(),
                conflict,
                None,
            )
            .unwrap();
            let dir = library.join("Artist/Album");
            assert_eq!(
                imported.files,
                [Some(dir.join("01 T.flac")), Some(dir.join("01 T (1).flac"))]
            );
            assert_eq!(fs::read_to_string(dir.join("01 T.flac")).unwrap(), "one");
            assert_eq!(
                fs::read_to_string(dir.join("01 T (1).flac")).unwrap(),
                "two"
            );
        }
    }

    #[test]
    fn resuming_reports_where_files_really_landed() {
        let (_root, staging, library) = setup();
        let dir = library.join("Artist/Album");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("01 T.flac"), "old").unwrap();
        let one = staged(&staging, "a.flac", "one");
        let files = [
            (one, tags(1, "T")),
            (staging.join("missing.flac"), tags(2, "U")),
        ];
        let mut placed = Placed::default();
        let error = import_resuming(
            &files,
            &library,
            &script(),
            Conflict::Rename,
            None,
            &mut placed,
        )
        .unwrap_err();
        assert!(error.contains("missing.flac"));
        assert!(dir.join("01 T (1).flac").is_file());

        let two = staged(&staging, "missing.flac", "two");
        assert!(two.is_file());
        let imported = import_resuming(
            &files,
            &library,
            &script(),
            Conflict::Rename,
            None,
            &mut placed,
        )
        .unwrap();
        assert_eq!(
            imported.files,
            [Some(dir.join("01 T (1).flac")), Some(dir.join("02 U.flac"))]
        );
    }

    #[test]
    fn a_missing_file_with_no_destination_is_an_error() {
        let (_root, staging, library) = setup();
        let error = import(
            &[(staging.join("gone.flac"), tags(1, "T"))],
            &library,
            &script(),
            Conflict::Rename,
            None,
        )
        .unwrap_err();
        assert!(error.contains("gone.flac"));
    }

    #[test]
    fn tag_values_cannot_leave_the_library() {
        let (root, staging, library) = setup();
        let file = staged(&staging, "a.flac", "x");
        let mut hostile = tags(1, "../../../evil");
        hostile.set("artist", "../../etc");
        hostile.set("album", "/abs");
        let imported = import(
            &[(file, hostile)],
            &library,
            &script(),
            Conflict::Rename,
            None,
        )
        .unwrap();
        let landed = imported.files[0].clone().unwrap();
        assert!(landed.starts_with(&library));
        assert!(landed.exists());
        assert!(!root.path().join("etc").exists());
        assert!(
            landed
                .strip_prefix(&library)
                .unwrap()
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
    }

    #[test]
    fn extension_variable_is_available_to_the_script() {
        let (_root, staging, library) = setup();
        let file = staged(&staging, "a.OPUS", "x");
        let script = Script::parse("%title% [%_extension%]").unwrap();
        let imported = import(
            &[(file, tags(1, "T"))],
            &library,
            &script,
            Conflict::Rename,
            None,
        )
        .unwrap();
        assert_eq!(imported.files, [Some(library.join("T [opus].opus"))]);
    }

    #[test]
    fn cover_is_written_once_by_mime_type() {
        let (_root, staging, library) = setup();
        let png = CoverImage::new(vec![1_u8, 2, 3], "image/png", ImageType::Front, "");
        let file = staged(&staging, "a.flac", "x");
        let imported = import(
            &[(file, tags(1, "T"))],
            &library,
            &script(),
            Conflict::Rename,
            Some(&png),
        )
        .unwrap();
        let cover = imported.dir.join("cover.png");
        assert_eq!(fs::read(&cover).unwrap(), [1, 2, 3]);
        assert!(!imported.dir.join(".cover.orf-part").exists());

        // A cover already there stays.
        let jpeg = CoverImage::new(vec![9_u8], "image/jpeg", ImageType::Front, "");
        let file = staged(&staging, "b.flac", "y");
        import(
            &[(file, tags(2, "U"))],
            &library,
            &script(),
            Conflict::Rename,
            Some(&jpeg),
        )
        .unwrap();
        assert_eq!(fs::read(&cover).unwrap(), [1, 2, 3]);
        assert!(!imported.dir.join("cover.jpg").exists());
    }

    #[test]
    fn cover_extensions() {
        let cover = |mime: &str, data: &[u8]| {
            cover_extension(&CoverImage::new(data.to_vec(), mime, ImageType::Front, ""))
        };
        assert_eq!(cover("image/jpeg", b""), "jpg");
        assert_eq!(cover("IMAGE/PNG", b""), "png");
        assert_eq!(cover("image/webp", b""), "webp");
        assert_eq!(cover("", &[0x89, b'P', b'N', b'G', 0]), "png");
        assert_eq!(cover("application/octet-stream", b"GIF89a"), "gif");
        assert_eq!(cover("", b"?"), "jpg");
    }

    #[test]
    fn a_file_already_in_place_is_left_alone() {
        let (_root, _staging, library) = setup();
        let dir = library.join("Artist/Album");
        fs::create_dir_all(&dir).unwrap();
        let path = staged(&dir, "01 T.flac", "x");
        for conflict in [Conflict::Rename, Conflict::Overwrite, Conflict::Skip] {
            let imported = import(
                &[(path.clone(), tags(1, "T"))],
                &library,
                &script(),
                conflict,
                None,
            )
            .unwrap();
            assert_eq!(imported.files, [Some(path.clone())]);
            assert_eq!(fs::read_to_string(&path).unwrap(), "x");
        }
    }

    #[test]
    fn nothing_to_import() {
        let (_root, _staging, library) = setup();
        let imported = import(&[], &library, &script(), Conflict::Rename, None).unwrap();
        assert_eq!(imported.dir, library);
        assert!(imported.files.is_empty());
    }

    #[test]
    fn album_folder_is_the_deepest_common_one() {
        let (_root, staging, library) = setup();
        let one = staged(&staging, "a.flac", "1");
        let two = staged(&staging, "b.flac", "2");
        let script = Script::parse("%artist%/%album%/CD%discnumber%/%title%").unwrap();
        let mut first = tags(1, "A");
        first.set("discnumber", "1");
        let mut second = tags(1, "B");
        second.set("discnumber", "2");
        let imported = import(
            &[(one, first), (two, second)],
            &library,
            &script,
            Conflict::Rename,
            None,
        )
        .unwrap();
        assert_eq!(imported.dir, library.join("Artist/Album"));
    }
}
