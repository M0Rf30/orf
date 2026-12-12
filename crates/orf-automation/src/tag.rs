// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Tagging: verified files get the release's tags.

use std::path::{Path, PathBuf};

use tagcore::file::{WriteOptions, save};
use tagcore::matching::assign_files;
use tagcore::{CoverImage, Metadata, Release};

use crate::verify::Checked;

/// The lowest similarity of a file's tags and length to a track's for them to be a pair.
const MATCH_THRESHOLD: f32 = 0.3;

/// Matches `files` (in track order, as [`verify`](crate::verify::verify) returns them) to
/// `release`'s tracks one to one (tagcore's `assign_files` on the files' tags and lengths,
/// falling back to position when the counts are equal), writes each track's tags with
/// `tagcore::file::save` (the existing timestamps are not kept) and embeds `cover` as the
/// front image.
///
/// Without a release (a query want) the files keep their tags and nothing is written.
/// Returns each file with the tags it now has, for the naming script. Blocking.
pub fn tag(
    files: &[Checked],
    release: Option<&Release>,
    cover: Option<&CoverImage>,
) -> Result<Vec<(PathBuf, Metadata)>, String> {
    let Some(release) = release else {
        return Ok(files
            .iter()
            .map(|file| (file.path.clone(), file.metadata.clone()))
            .collect());
    };
    let tracks = assign(files, release)?;
    let options = WriteOptions::default();
    files
        .iter()
        .zip(tracks)
        .map(|(file, track)| {
            let mut metadata = track.clone();
            if let Some(length) = file.metadata.length() {
                metadata.set_length(length);
            }
            // Without a new cover the file keeps the pictures it came with.
            metadata.images = match cover {
                Some(cover) => vec![cover.clone()],
                None => file.metadata.images.clone(),
            };
            save(&file.path, &metadata, &options, false)
                .map_err(|error| format!("{} cannot be tagged: {error}", name(&file.path)))?;
            Ok((file.path.clone(), metadata))
        })
        .collect()
}

/// The tags of the track each file is, in file order: tagcore's best one-to-one assignment,
/// or the files' positions when it leaves a file out and the counts are equal.
fn assign<'a>(files: &[Checked], release: &'a Release) -> Result<Vec<&'a Metadata>, String> {
    let file_tags: Vec<&Metadata> = files.iter().map(|file| &file.metadata).collect();
    let track_tags: Vec<&Metadata> = release.tracks.iter().map(|track| &track.metadata).collect();
    let assignment = assign_files(&file_tags, &track_tags, MATCH_THRESHOLD);
    let matched: Option<Vec<&Metadata>> = assignment
        .iter()
        .map(|index| index.and_then(|index| track_tags.get(index).copied()))
        .collect();
    match matched {
        Some(matched) => Ok(matched),
        None if files.len() == track_tags.len() => Ok(track_tags),
        None => Err(format!(
            "{} files cannot be matched to the release's {} tracks",
            files.len(),
            track_tags.len()
        )),
    }
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use tagcore::ImageType;
    use tagcore::file::load;
    use tagcore::mb::map_release;
    use tagcore::settings::MetadataSettings;

    use super::*;

    const FLAC: &[u8] = include_bytes!("../tests/fixtures/audio/silence.flac");
    const COVER: &[u8] = include_bytes!("../tests/fixtures/audio/cover.jpg");
    const RELEASE: &str = include_str!("../tests/fixtures/musicbrainz/release.json");
    const TITLES: [&str; 3] = ["Airbag", "Paranoid Android", "Subterranean Homesick Alien"];

    fn release() -> Release {
        let json = serde_json::from_str(RELEASE).unwrap();
        map_release(&json, &MetadataSettings::default()).unwrap()
    }

    /// `count` copies of the fixture in `dir`, each with the tags `tags` gives it.
    fn folder(dir: &Path, tags: &[&[(&str, &str)]]) -> Vec<Checked> {
        tags.iter()
            .zip(1..)
            .map(|(tags, n)| {
                let path = dir.join(format!("file {n}.flac"));
                std::fs::write(&path, FLAC).unwrap();
                if !tags.is_empty() {
                    let mut metadata = Metadata::new();
                    for (key, value) in *tags {
                        metadata.set(key, *value);
                    }
                    save(&path, &metadata, &WriteOptions::default(), false).unwrap();
                }
                let loaded = load(&path).unwrap();
                Checked {
                    path,
                    duration: loaded.properties.duration,
                    metadata: loaded.metadata,
                }
            })
            .collect()
    }

    fn title_of(path: &Path) -> String {
        load(path)
            .unwrap()
            .metadata
            .get("title")
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn untagged_files_in_track_order_get_the_releases_tags() {
        let dir = tempfile::tempdir().unwrap();
        let files = folder(dir.path(), &[&[], &[], &[]]);
        let tagged = tag(&files, Some(&release()), None).unwrap();
        assert_eq!(tagged.len(), 3);
        for ((path, metadata), title) in tagged.iter().zip(TITLES) {
            assert_eq!(metadata.get("title"), Some(title));
            let loaded = load(path).unwrap().metadata;
            assert_eq!(loaded.get("title"), Some(title));
            assert_eq!(loaded.get("album"), Some("OK Computer"));
            assert_eq!(loaded.get("albumartist"), Some("Radiohead"));
            assert_eq!(loaded.get("totaltracks"), Some("3"));
            assert!(loaded.get("musicbrainz_recordingid").is_some());
            assert!(loaded.get("musicbrainz_albumid").is_some());
        }
        let numbers: Vec<_> = tagged
            .iter()
            .map(|(_, metadata)| metadata.get("tracknumber").unwrap().to_owned())
            .collect();
        assert_eq!(numbers, ["1", "2", "3"]);
    }

    #[test]
    fn files_are_matched_by_their_own_tags_before_position() {
        let dir = tempfile::tempdir().unwrap();
        // In the order verify returns them, the files are on the wrong tracks.
        let files = folder(
            dir.path(),
            &[
                &[("title", "Paranoid Android"), ("tracknumber", "2")],
                &[("title", "Airbag"), ("tracknumber", "1")],
                &[
                    ("title", "Subterranean Homesick Alien"),
                    ("tracknumber", "3"),
                ],
            ],
        );
        let tagged = tag(&files, Some(&release()), None).unwrap();
        let titles: Vec<_> = tagged.iter().map(|(path, _)| title_of(path)).collect();
        assert_eq!(titles, ["Paranoid Android", "Airbag", TITLES[2]]);
        let numbers: Vec<_> = tagged
            .iter()
            .map(|(path, _)| {
                load(path)
                    .unwrap()
                    .metadata
                    .get("tracknumber")
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(numbers, ["2", "1", "3"]);
    }

    #[test]
    fn the_cover_is_embedded_as_the_front_image() {
        let dir = tempfile::tempdir().unwrap();
        let files = folder(dir.path(), &[&[], &[], &[]]);
        let cover = CoverImage::new(COVER.to_vec(), "image/jpeg", ImageType::Front, "");
        let tagged = tag(&files, Some(&release()), Some(&cover)).unwrap();
        for (path, _) in &tagged {
            let loaded = load(path).unwrap().metadata;
            let image = loaded.images.first().unwrap();
            assert_eq!(loaded.images.len(), 1);
            assert!(image.is_front_image());
            assert_eq!(&*image.data, COVER);
        }
    }

    #[test]
    fn a_file_keeps_its_picture_when_there_is_no_new_cover() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = folder(dir.path(), &[&[], &[], &[]]);
        let cover = CoverImage::new(COVER.to_vec(), "image/jpeg", ImageType::Front, "");
        let mut with_art = Metadata::new();
        with_art.images = vec![cover];
        let first = files.first().unwrap().path.clone();
        save(&first, &with_art, &WriteOptions::default(), false).unwrap();
        files.first_mut().unwrap().metadata = load(&first).unwrap().metadata;
        tag(&files, Some(&release()), None).unwrap();
        assert_eq!(load(&first).unwrap().metadata.images.len(), 1);
    }

    #[test]
    fn without_a_release_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let files = folder(dir.path(), &[&[("title", "Mine")]]);
        let before = std::fs::read(&files.first().unwrap().path).unwrap();
        let tagged = tag(&files, None, None).unwrap();
        assert_eq!(tagged.len(), 1);
        assert_eq!(tagged.first().unwrap().1, files.first().unwrap().metadata);
        assert_eq!(std::fs::read(&files.first().unwrap().path).unwrap(), before);
    }

    #[test]
    fn files_that_cannot_be_matched_one_to_one_fail() {
        let dir = tempfile::tempdir().unwrap();
        let files = folder(
            dir.path(),
            &[&[("title", "Unrelated")], &[("title", "Other")]],
        );
        let error = tag(&files, Some(&release()), None).unwrap_err();
        assert_eq!(error, "2 files cannot be matched to the release's 3 tracks");
        assert_eq!(title_of(&files.first().unwrap().path), "Unrelated");
    }
}
