// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Verification of a downloaded folder before anything is tagged or imported.

use std::path::{Path, PathBuf};
use std::time::Duration;

use orf_core::settings::AutomationSettings;
use playcore::{DecoderOptions, SymphoniaDecoder};
use tagcore::Metadata;
use tagcore::acoustid::LookupResult;
use tagcore::metadata::split_position;

use crate::Expected;

/// The PCM rate a DSD file is decimated to for the decode check, as tagcore does.
const DSD_PCM_RATE: u32 = 44_100;
/// Samples read per call while decoding.
const DECODE_BUFFER: usize = 16 * 1024;
/// The lowest AcoustID score that counts as a match.
const MIN_ACOUSTID_SCORE: f32 = 0.5;

/// A downloaded file that passed.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub path: PathBuf,
    /// The tags the file came with (`~length` set).
    pub metadata: Metadata,
    pub duration: Option<Duration>,
}

/// Checks the downloaded `files` (audio only, in remote path order) against `expected`:
/// - every file loads with `tagcore::file::load`;
/// - the count matches `expected.tracks` (an open want takes any count above zero);
/// - each duration is within `settings.duration_tolerance_secs` of its track, files sorted
///   by disc and track number from their tags, else by path;
/// - with `settings.verify_decode`, each file decodes to the end with playcore's
///   `SymphoniaDecoder` without an error and without `truncated()`;
/// - with an `acoustid_key` and recording ids in `expected`, each file's fingerprint is
///   looked up and a majority of the files must match their track's recording; a lookup
///   that fails on the network is logged and skipped, not held against the folder.
///
/// Returns the files in track order, or why the folder fails, worded for the user
/// (`"03 Song.flac is truncated at 1:12"`). Blocking.
pub fn verify(
    files: &[PathBuf],
    expected: &Expected,
    settings: &AutomationSettings,
) -> Result<Vec<Checked>, String> {
    if files.is_empty() {
        return Err("the folder has no audio files".to_owned());
    }
    if !expected.is_open() && files.len() != expected.tracks.len() {
        return Err(format!(
            "the folder has {} audio files, the release has {} tracks",
            files.len(),
            expected.tracks.len()
        ));
    }

    let mut checked = files
        .iter()
        .map(|path| load(path))
        .collect::<Result<Vec<_>, _>>()?;
    sort_in_track_order(&mut checked);

    let tolerance = Duration::from_secs(u64::from(settings.duration_tolerance_secs));
    for (file, track) in checked.iter().zip(&expected.tracks) {
        if let (Some(actual), Some(wanted)) = (file.duration, track.length)
            && actual.abs_diff(wanted) > tolerance
        {
            return Err(format!(
                "{} is {} long, its track is {}",
                name(&file.path),
                clock(actual),
                clock(wanted)
            ));
        }
    }

    if settings.verify_decode {
        let mut buffer = vec![0f32; DECODE_BUFFER];
        for file in &checked {
            decode_to_end(&file.path, &mut buffer)?;
        }
    }

    if !settings.acoustid_key.is_empty() {
        check_fingerprints(&checked, expected, &settings.acoustid_key)?;
    }
    Ok(checked)
}

fn load(path: &Path) -> Result<Checked, String> {
    let loaded = tagcore::file::load(path)
        .map_err(|error| format!("{} cannot be read: {error}", name(path)))?;
    Ok(Checked {
        path: path.to_path_buf(),
        duration: loaded.properties.duration,
        metadata: loaded.metadata,
    })
}

/// The file's name, for messages.
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// `m:ss`.
fn clock(duration: Duration) -> String {
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Disc and track number from a file's tags.
fn position(metadata: &Metadata) -> Option<(u32, u32)> {
    let number = |key: &str| metadata.get(key).and_then(|value| split_position(value).0);
    Some((number("discnumber").unwrap_or(1), number("tracknumber")?))
}

/// By disc and track number when every file has one, else by path.
fn sort_in_track_order(files: &mut [Checked]) {
    if files.iter().all(|file| position(&file.metadata).is_some()) {
        files.sort_by(|a, b| {
            position(&a.metadata)
                .cmp(&position(&b.metadata))
                .then_with(|| a.path.cmp(&b.path))
        });
    } else {
        files.sort_by(|a, b| a.path.cmp(&b.path));
    }
}

/// Decodes `path` to the end, reusing `buffer`.
fn decode_to_end(path: &Path, buffer: &mut [f32]) -> Result<(), String> {
    let mut decoder = SymphoniaDecoder::open(path, DecoderOptions::default())
        .map_err(|error| format!("{} cannot be decoded: {error}", name(path)))?;
    if decoder.is_dsd() {
        decoder
            .enable_pcm_conversion(DSD_PCM_RATE)
            .map_err(|error| format!("{} cannot be decoded: {error}", name(path)))?;
    }
    let mut seconds = 0f64;
    loop {
        let read = decoder.read(buffer).map_err(|error| {
            format!(
                "{} fails to decode at {}: {error}",
                name(path),
                clock(Duration::try_from_secs_f64(seconds).unwrap_or_default())
            )
        })?;
        if read == 0 {
            break;
        }
        let per_second = f64::from(decoder.sample_rate()) * f64::from(decoder.channels().max(1));
        if per_second > 0.0 {
            seconds += read as f64 / per_second;
        }
    }
    if decoder.truncated() {
        return Err(format!(
            "{} is truncated at {}",
            name(path),
            clock(Duration::try_from_secs_f64(seconds).unwrap_or_default())
        ));
    }
    Ok(())
}

/// Whether AcoustID's answer holds `recording`.
fn names_recording(results: &[LookupResult], recording: &str) -> bool {
    results.iter().any(|result| {
        result.score >= MIN_ACOUSTID_SCORE
            && result
                .recordings
                .iter()
                .any(|found| found.id.eq_ignore_ascii_case(recording))
    })
}

/// More than half of `looked_up` files matched.
fn is_majority(matched: usize, looked_up: usize) -> bool {
    matched * 2 > looked_up
}

/// Looks each file's fingerprint up and holds the folder against `expected`'s recordings.
fn check_fingerprints(files: &[Checked], expected: &Expected, key: &str) -> Result<(), String> {
    let mut looked_up = 0usize;
    let mut matched = 0usize;
    for (file, track) in files.iter().zip(&expected.tracks) {
        let Some(recording) = track.recording_id.as_deref() else {
            continue;
        };
        let results = tagcore::fingerprint::compute(&file.path)
            .and_then(|fingerprint| tagcore::acoustid::lookup(key, &fingerprint));
        match results {
            Ok(results) => {
                looked_up += 1;
                if names_recording(&results, recording) {
                    matched += 1;
                }
            }
            Err(error) => {
                tracing::warn!(file = %file.path.display(), "AcoustID lookup skipped: {error}");
            }
        }
    }
    if looked_up == 0 || is_majority(matched, looked_up) {
        Ok(())
    } else {
        Err(format!(
            "AcoustID recognises only {matched} of {looked_up} files as the release's recordings"
        ))
    }
}

#[cfg(test)]
mod tests {
    use tagcore::acoustid::Recording;
    use tagcore::file::WriteOptions;

    use super::*;
    use crate::ExpectedTrack;

    const FLAC: &[u8] = include_bytes!("../tests/fixtures/audio/silence.flac");
    const MP3: &[u8] = include_bytes!("../tests/fixtures/audio/silence.mp3");

    fn put(dir: &Path, file: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(file);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn tag_track(path: &Path, disc: Option<&str>, track: &str) {
        let mut metadata = Metadata::new();
        metadata.set("tracknumber", track);
        if let Some(disc) = disc {
            metadata.set("discnumber", disc);
        }
        tagcore::file::save(path, &metadata, &WriteOptions::default(), false).unwrap();
    }

    fn length_of(path: &Path) -> Duration {
        tagcore::file::load(path)
            .unwrap()
            .properties
            .duration
            .unwrap()
    }

    fn track(number: u32, length: Option<Duration>) -> ExpectedTrack {
        ExpectedTrack {
            title: format!("Song {number}"),
            number,
            disc: 1,
            length,
            recording_id: None,
        }
    }

    fn expected(lengths: &[Option<Duration>]) -> Expected {
        Expected {
            album: "Album".to_owned(),
            artist: "Artist".to_owned(),
            tracks: lengths
                .iter()
                .zip(1..)
                .map(|(length, number)| track(number, *length))
                .collect(),
            ..Expected::default()
        }
    }

    fn quick() -> AutomationSettings {
        AutomationSettings {
            verify_decode: false,
            acoustid_key: String::new(),
            ..AutomationSettings::default()
        }
    }

    #[test]
    fn a_whole_folder_passes_and_keeps_the_tags_and_durations() {
        let dir = tempfile::tempdir().unwrap();
        let flac = put(dir.path(), "01 Song.flac", FLAC);
        let length = length_of(&flac);
        let settings = AutomationSettings {
            verify_decode: true,
            ..quick()
        };
        let checked = verify(
            std::slice::from_ref(&flac),
            &expected(&[Some(length)]),
            &settings,
        )
        .unwrap();
        assert_eq!(checked.len(), 1);
        let file = checked.first().unwrap();
        assert_eq!(file.path, flac);
        assert_eq!(file.duration, Some(length));
        assert_eq!(file.metadata.length(), Some(length));
    }

    #[test]
    fn mp3_decodes_too() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = put(dir.path(), "01 Song.mp3", MP3);
        let settings = AutomationSettings {
            verify_decode: true,
            ..quick()
        };
        verify(&[mp3], &Expected::default(), &settings).unwrap();
    }

    #[test]
    fn an_open_want_takes_any_count_above_zero() {
        let dir = tempfile::tempdir().unwrap();
        let one = put(dir.path(), "a.flac", FLAC);
        let two = put(dir.path(), "b.mp3", MP3);
        let open = Expected::default();
        assert_eq!(
            verify(&[one.clone(), two], &open, &quick()).unwrap().len(),
            2
        );
        assert_eq!(verify(&[one], &open, &quick()).unwrap().len(), 1);
        assert!(verify(&[], &open, &quick()).is_err());
    }

    #[test]
    fn the_track_count_must_match_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let flac = put(dir.path(), "01 Song.flac", FLAC);
        let error = verify(&[flac], &expected(&[None, None, None]), &quick()).unwrap_err();
        assert_eq!(
            error,
            "the folder has 1 audio files, the release has 3 tracks"
        );
    }

    #[test]
    fn a_duration_outside_the_tolerance_fails_and_inside_passes() {
        let dir = tempfile::tempdir().unwrap();
        let flac = put(dir.path(), "01 Song.flac", FLAC);
        let length = length_of(&flac);
        let tolerance = Duration::from_secs(u64::from(quick().duration_tolerance_secs));

        let inside = expected(&[Some(length + tolerance)]);
        assert!(verify(std::slice::from_ref(&flac), &inside, &quick()).is_ok());

        let outside = expected(&[Some(length + tolerance + Duration::from_secs(1))]);
        let error = verify(&[flac], &outside, &quick()).unwrap_err();
        assert!(error.starts_with("01 Song.flac is "), "{error}");
        assert!(error.contains(" long, its track is "), "{error}");

        // A file with no known duration, or a track with no length, is not held to one.
        let dir = tempfile::tempdir().unwrap();
        let other = put(dir.path(), "01 Song.flac", FLAC);
        assert!(verify(&[other], &expected(&[None]), &quick()).is_ok());
    }

    #[test]
    fn files_are_returned_in_disc_and_track_order() {
        let dir = tempfile::tempdir().unwrap();
        let a = put(dir.path(), "a.flac", FLAC);
        let b = put(dir.path(), "b.flac", FLAC);
        let c = put(dir.path(), "c.flac", FLAC);
        tag_track(&a, Some("2"), "1");
        tag_track(&b, Some("1"), "2");
        tag_track(&c, None, "1");
        let checked = verify(
            &[a.clone(), b.clone(), c.clone()],
            &Expected::default(),
            &quick(),
        )
        .unwrap();
        let order: Vec<_> = checked.iter().map(|file| file.path.clone()).collect();
        assert_eq!(order, [c, b, a]);
    }

    #[test]
    fn files_without_track_numbers_are_returned_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let a = put(dir.path(), "01 a.flac", FLAC);
        let b = put(dir.path(), "02 b.flac", FLAC);
        let c = put(dir.path(), "03 c.mp3", MP3);
        tag_track(&b, None, "1");
        let checked = verify(
            &[c.clone(), b.clone(), a.clone()],
            &Expected::default(),
            &quick(),
        )
        .unwrap();
        let order: Vec<_> = checked.iter().map(|file| file.path.clone()).collect();
        assert_eq!(order, [a, b, c]);
    }

    #[test]
    fn a_truncated_file_fails_the_decode_check_only() {
        let dir = tempfile::tempdir().unwrap();
        let cut = put(
            dir.path(),
            "03 Song.flac",
            // The fixture's tags take most of it; this cuts its audio in half.
            FLAC.get(..FLAC.len() - 240).unwrap(),
        );
        let settings = AutomationSettings {
            verify_decode: true,
            ..quick()
        };
        let error =
            verify(std::slice::from_ref(&cut), &Expected::default(), &settings).unwrap_err();
        assert!(
            error.starts_with("03 Song.flac is truncated at "),
            "{error}"
        );
        assert!(verify(&[cut], &Expected::default(), &quick()).is_ok());
    }

    #[test]
    fn a_file_that_is_not_audio_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let junk = put(dir.path(), "01 Song.flac", b"this is not audio at all");
        let error = verify(&[junk], &Expected::default(), &quick()).unwrap_err();
        assert!(error.starts_with("01 Song.flac cannot be read"), "{error}");
    }

    fn lookup(score: f32, recordings: &[&str]) -> LookupResult {
        LookupResult {
            acoustid: "acoustid".to_owned(),
            score,
            recordings: recordings
                .iter()
                .map(|id| Recording {
                    id: (*id).to_owned(),
                    metadata: Metadata::new(),
                    sources: 1,
                    releases: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn acoustid_must_name_the_tracks_recording_with_confidence() {
        let results = [lookup(0.2, &["weak"]), lookup(0.9, &["x", "Wanted"])];
        assert!(names_recording(&results, "wanted"));
        assert!(!names_recording(&results, "weak"));
        assert!(!names_recording(&results, "other"));
        assert!(!names_recording(&[], "wanted"));
    }

    #[test]
    fn a_majority_is_more_than_half() {
        assert!(is_majority(1, 1));
        assert!(is_majority(2, 3));
        assert!(!is_majority(1, 2));
        assert!(!is_majority(0, 1));
    }

    #[test]
    fn times_read_as_minutes_and_seconds() {
        assert_eq!(clock(Duration::from_secs(72)), "1:12");
        assert_eq!(clock(Duration::from_secs(3605)), "60:05");
    }
}
