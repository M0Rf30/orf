// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Verification of a downloaded folder before anything is tagged or imported.

use std::path::{Path, PathBuf};
use std::time::Duration;

use orf_core::settings::AutomationSettings;
use playcore::{DecoderOptions, SymphoniaDecoder};
use tagcore::Metadata;
use tagcore::acoustid::LookupResult;
use tagcore::quality::Analyzer;
use tagcore::replaygain::Meter;
use tagcore::verify::{
    clock, duration_within, is_majority, sort_in_track_order, track_count_matches,
};

use crate::Expected;
use crate::replaygain::Loudness;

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
    /// The loudness measured by the decode pass (`settings.replaygain`).
    pub loudness: Option<Loudness>,
}

/// Checks the downloaded `files` (audio only, from one folder or from one folder per disc)
/// against `expected`:
/// - every file loads with `tagcore::file::load`;
/// - the count matches `expected.tracks` (an open want takes any count above zero);
/// - each duration is within `settings.duration_tolerance_secs` of its track, files sorted
///   by disc and track number from their tags (a file without a disc tag is on the disc its
///   folder is named for), else by the disc of their folder (`CD1`, `Disc 2`), then by path;
/// - with `settings.verify_decode`, each file decodes to the end with playcore's
///   `SymphoniaDecoder` without an error and without `truncated()`;
/// - with `settings.verify_spectrum`, a majority of the lossless files (FLAC, WAV, ALAC, ...)
///   must not have the sharp ceiling of lossy audio in their spectrum ([`tagcore::quality`]), which
///   the same decode pass measures; with `verify_decode` off, a lossless file that cannot be
///   decoded is left out of the measure instead of failing the folder;
/// - with an `acoustid_key` and recording ids in `expected`, each file's fingerprint is
///   looked up and a majority of the files must match their track's recording; a lookup
///   that fails on the network is logged and skipped, not held against the folder.
///
/// - with `settings.replaygain`, the same decode pass measures each file's loudness
///   ([`Checked::loudness`]); a file that cannot be measured is left without one;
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
    if !track_count_matches(files.len(), expected.tracks.len()) {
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
    order(&mut checked);

    let tolerance = Duration::from_secs(u64::from(settings.duration_tolerance_secs));
    for (file, track) in checked.iter().zip(&expected.tracks) {
        if let (Some(actual), Some(wanted)) = (file.duration, track.length)
            && !duration_within(actual, wanted, tolerance)
        {
            return Err(format!(
                "{} is {} long, its track is {}",
                name(&file.path),
                clock(actual),
                clock(wanted)
            ));
        }
    }

    if settings.verify_decode || settings.verify_spectrum || settings.replaygain {
        let mut buffer = vec![0f32; DECODE_BUFFER];
        // The lossless files measured, and the ones among them with a ceiling.
        let mut measured = 0;
        let mut ceilings: Vec<(&Path, u32)> = Vec::new();
        let mut loudness: Vec<Option<Loudness>> = Vec::new();
        for file in &checked {
            let analyse = settings.verify_spectrum && is_lossless(&file.path);
            if !analyse && !settings.verify_decode && !settings.replaygain {
                loudness.push(None);
                continue;
            }
            let (ceiling, measured_loudness) =
                match decode_to_end(&file.path, &mut buffer, analyse, settings.replaygain) {
                    Ok(result) => result,
                    // The decode check is off: a file that cannot be measured is not measured.
                    Err(error) if !settings.verify_decode => {
                        tracing::warn!(file = %file.path.display(), "decode skipped: {error}");
                        loudness.push(None);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            loudness.push(measured_loudness);
            if analyse {
                measured += 1;
            }
            if let Some(hz) = ceiling {
                ceilings.push((&file.path, hz));
            }
        }
        if let Some((path, hz)) = ceilings.first()
            && is_majority(ceilings.len(), measured)
        {
            let which = if measured == 1 {
                format!("{} is", name(path))
            } else {
                format!(
                    "{} of {measured} lossless files, {} among them, are",
                    ceilings.len(),
                    name(path)
                )
            };
            return Err(format!(
                "{which} lossy audio in a lossless container: the spectrum stops at {} kHz",
                f64::from(*hz) / 1000.0
            ));
        }
        if settings.replaygain {
            for (file, loudness) in checked.iter_mut().zip(loudness) {
                file.loudness = loudness;
            }
        }
    }

    if !settings.acoustid_key.is_empty() {
        check_fingerprints(&checked, expected, &settings.acoustid_key)?;
    }
    Ok(checked)
}

/// Loads `files` and puts them in track order, without any check against a release: for
/// resuming an import whose first files already moved.
pub(crate) fn load_in_order(files: &[PathBuf]) -> Result<Vec<Checked>, String> {
    let mut checked = files
        .iter()
        .map(|path| load(path))
        .collect::<Result<Vec<_>, _>>()?;
    order(&mut checked);
    Ok(checked)
}

fn load(path: &Path) -> Result<Checked, String> {
    let loaded = tagcore::file::load(path)
        .map_err(|error| format!("{} cannot be read: {error}", name(path)))?;
    Ok(Checked {
        path: path.to_path_buf(),
        duration: loaded.properties.duration,
        metadata: loaded.metadata,
        loudness: None,
    })
}

/// The file's name, for messages.
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Puts the files in track order ([`sort_in_track_order`]).
fn order(files: &mut [Checked]) {
    sort_in_track_order(files, |file| (&file.path, &file.metadata));
}

/// Whether the audio of `path` is stored losslessly, so that a ceiling in its spectrum means a
/// lossy source: by extension, and by codec for MP4, where ALAC and AAC share the extension.
fn is_lossless(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "flac" | "wav" | "wave" | "aiff" | "aif" | "aifc" | "ape" | "wv" | "alac" => true,
        "m4a" | "mp4" => tagcore::file::load(path)
            .is_ok_and(|loaded| loaded.properties.codec.eq_ignore_ascii_case("alac")),
        _ => false,
    }
}

/// Decodes `path` to the end, reusing `buffer`; with `analyse`, also returns the frequency
/// where its spectrum has the ceiling of lossy audio, if it has one.
fn decode_to_end(
    path: &Path,
    buffer: &mut [f32],
    analyse: bool,
    measure: bool,
) -> Result<(Option<u32>, Option<Loudness>), String> {
    let mut decoder = SymphoniaDecoder::open(path, DecoderOptions::default())
        .map_err(|error| format!("{} cannot be decoded: {error}", name(path)))?;
    if decoder.is_dsd() {
        decoder
            .enable_pcm_conversion(DSD_PCM_RATE)
            .map_err(|error| format!("{} cannot be decoded: {error}", name(path)))?;
    }
    let mut analyzer = analyse.then(|| Analyzer::new(decoder.sample_rate(), decoder.channels()));
    let mut meter = measure
        .then(|| Meter::new(decoder.sample_rate(), u32::from(decoder.channels())))
        .and_then(|meter| {
            meter
                .inspect_err(|error| tracing::warn!(file = %path.display(), "{error}"))
                .ok()
        });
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
        if let (Some(analyzer), Some(samples)) = (&mut analyzer, buffer.get(..read)) {
            analyzer.push(samples);
        }
        if let (Some(active), Some(samples)) = (&mut meter, buffer.get(..read))
            && let Err(error) = active.push(samples)
        {
            tracing::warn!(file = %path.display(), "{error}");
            meter = None;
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
    let loudness = meter.and_then(|meter| {
        meter
            .finish()
            .inspect_err(|error| tracing::warn!(file = %path.display(), "{error}"))
            .ok()
            .map(Loudness::new)
    });
    Ok((analyzer.and_then(|analyzer| analyzer.ceiling()), loudness))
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

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::ExpectedTrack;
    use crate::musicbrainz::testing;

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
            verify_spectrum: false,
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

    /// `seconds` of a flat spectrum of sines every 100 Hz up to `top` Hz, as stereo.
    fn tones(rate: u32, top: u32, seconds: u32) -> Vec<f32> {
        use std::f64::consts::PI;
        let frequencies: Vec<f64> = (1..=top / 100).map(|k| f64::from(k * 100) + 7.0).collect();
        let amplitude = 1.2 / frequencies.len() as f64 * 4.0;
        (0..rate * seconds)
            .flat_map(|n| {
                let t = f64::from(n) / f64::from(rate);
                let sample: f64 = frequencies
                    .iter()
                    .enumerate()
                    .map(|(k, f)| (2.0 * PI * f * t + (k * k) as f64).sin() * amplitude)
                    .sum();
                [sample as f32; 2]
            })
            .collect()
    }

    /// A 16-bit stereo WAV of `seconds` of flat-spectrum tones up to `top` Hz at 44.1 kHz.
    fn wav(top: u32, seconds: u32) -> Vec<u8> {
        let samples = tones(44_100, top, seconds);
        let data: Vec<u8> = samples
            .iter()
            .flat_map(|sample| ((sample * 32_767.0) as i16).to_le_bytes())
            .collect();
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF");
        bytes.extend((36 + data.len() as u32).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(44_100u32.to_le_bytes());
        bytes.extend((44_100u32 * 4).to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes
    }

    #[test]
    fn lossy_audio_in_a_lossless_file_fails_the_spectrum_check_only() {
        let dir = tempfile::tempdir().unwrap();
        let fake = put(dir.path(), "01 Song.wav", &wav(16_000, 2));
        let real = put(dir.path(), "02 Song.wav", &wav(21_000, 2));
        let settings = AutomationSettings {
            verify_spectrum: true,
            ..quick()
        };
        let error =
            verify(std::slice::from_ref(&fake), &Expected::default(), &settings).unwrap_err();
        assert!(
            error.starts_with(
                "01 Song.wav is lossy audio in a lossless container: the spectrum stops at 1"
            ),
            "{error}"
        );
        verify(std::slice::from_ref(&real), &Expected::default(), &settings).unwrap();
        // Off, it is not looked for; one fake file in two is not a majority.
        verify(std::slice::from_ref(&fake), &Expected::default(), &quick()).unwrap();
        verify(&[fake, real], &Expected::default(), &settings).unwrap();
    }

    #[test]
    fn lossy_files_have_no_spectrum_to_judge() {
        let dir = tempfile::tempdir().unwrap();
        let mp3 = put(dir.path(), "01 Song.mp3", MP3);
        assert!(!is_lossless(&mp3));
        let settings = AutomationSettings {
            verify_spectrum: true,
            ..quick()
        };
        verify(&[mp3], &Expected::default(), &settings).unwrap();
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

    // ---- AcoustID, against a fake transport ----

    fn recording_of(n: usize) -> String {
        format!("b0000000-0000-4000-8000-00000000000{n}")
    }

    /// Three tracks with recordings, and three files for them, in a folder.
    fn album(dir: &Path) -> (Vec<PathBuf>, Expected) {
        let files = (1..=3)
            .map(|n| put(dir, &format!("0{n} Song.flac"), FLAC))
            .collect();
        let mut expected = expected(&[None, None, None]);
        for (n, track) in expected.tracks.iter_mut().enumerate() {
            track.recording_id = Some(recording_of(n + 1));
        }
        (files, expected)
    }

    fn with_acoustid() -> AutomationSettings {
        AutomationSettings {
            acoustid_key: "secret".to_owned(),
            ..quick()
        }
    }

    /// AcoustID's answer naming `recording` with `score`.
    fn names(recording: &str, score: f32) -> String {
        format!(
            r#"{{"status":"ok","results":[{{"id":"fp","score":{score},"recordings":[{{"id":"{recording}"}}]}}]}}"#
        )
    }

    /// The forms of the lookups seen so far.
    type Forms = Arc<Mutex<Vec<Vec<(String, String)>>>>;

    /// The lookups answer one after the other from `answers` (`None`: the network fails); the
    /// forms of the requests are logged.
    fn acoustid(answers: Vec<Option<String>>) -> (testing::Installed, Forms) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let next = AtomicUsize::new(0);
        let installed = testing::install(move |url, form| {
            assert_eq!(url, "https://api.acoustid.org/v2/lookup");
            let form = form.unwrap();
            log.lock().unwrap().push(
                form.iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
            );
            match answers.get(next.fetch_add(1, Ordering::SeqCst)) {
                Some(Some(body)) => testing::ok("application/json", body.as_str()),
                _ => Err(tagcore::Error::Http("connection refused".to_owned())),
            }
        });
        (installed, seen)
    }

    #[test]
    fn a_majority_of_acoustid_matches_passes() {
        let dir = tempfile::tempdir().unwrap();
        let (files, expected) = album(dir.path());
        let (_fake, seen) = acoustid(vec![
            Some(names(&recording_of(1), 0.95)),
            Some(names("someone-else", 0.95)),
            // Its recording id is the track's in another case.
            Some(names(&recording_of(3).to_uppercase(), 0.8)),
        ]);
        let checked = verify(&files, &expected, &with_acoustid()).unwrap();
        assert_eq!(checked.len(), 3);
        let forms = seen.lock().unwrap();
        assert_eq!(forms.len(), 3);
        let form = forms.first().unwrap();
        assert!(form.contains(&("client".to_owned(), "secret".to_owned())));
        assert!(
            form.iter()
                .any(|(key, value)| key == "fingerprint" && !value.is_empty())
        );
    }

    #[test]
    fn files_acoustid_does_not_recognise_fail_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (files, expected) = album(dir.path());
        let (_fake, _) = acoustid(vec![
            Some(names("someone-else", 0.95)),
            Some(names(&recording_of(2), 0.95)),
            // Right recording, but not sure enough.
            Some(names(&recording_of(3), 0.2)),
        ]);
        let error = verify(&files, &expected, &with_acoustid()).unwrap_err();
        assert_eq!(
            error,
            "AcoustID recognises only 1 of 3 files as the release's recordings"
        );
    }

    #[test]
    fn acoustid_that_cannot_be_reached_is_skipped_not_held_against_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (files, expected) = album(dir.path());

        // Every lookup fails on the network, or with an error of AcoustID's own.
        let refused = r#"{"status":"error","error":{"message":"invalid API key"}}"#;
        let (fake, seen) = acoustid(vec![None, Some(refused.to_owned()), None]);
        assert!(verify(&files, &expected, &with_acoustid()).is_ok());
        assert_eq!(seen.lock().unwrap().len(), 3);
        drop(fake);

        // The lookups that worked still count, the ones that failed do not.
        let (fake, _) = acoustid(vec![
            None,
            Some(names(&recording_of(2), 0.9)),
            Some(names(&recording_of(3), 0.9)),
        ]);
        assert!(verify(&files, &expected, &with_acoustid()).is_ok());
        drop(fake);
        let (_fake, _) = acoustid(vec![
            None,
            Some(names(&recording_of(2), 0.9)),
            Some(names("x", 0.9)),
        ]);
        let error = verify(&files, &expected, &with_acoustid()).unwrap_err();
        assert_eq!(
            error,
            "AcoustID recognises only 1 of 2 files as the release's recordings"
        );
    }

    #[test]
    fn tracks_without_a_recording_are_not_looked_up() {
        let dir = tempfile::tempdir().unwrap();
        let (files, mut expected) = album(dir.path());
        for track in expected.tracks.iter_mut().skip(1) {
            track.recording_id = None;
        }
        let (fake, seen) = acoustid(vec![Some(names(&recording_of(1), 0.9))]);
        assert!(verify(&files, &expected, &with_acoustid()).is_ok());
        assert_eq!(seen.lock().unwrap().len(), 1);
        drop(fake);

        // Without a key nothing is looked up at all.
        let (_fake, seen) = acoustid(Vec::new());
        assert!(verify(&files, &expected, &quick()).is_ok());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn disc_folders_without_tags_are_returned_disc_by_disc() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for folder in ["Disc 10", "CD2", "CD1"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
            for track in ["01.flac", "02.flac"] {
                files.push(put(&dir.path().join(folder), track, FLAC));
            }
        }
        let order = |files: &[PathBuf]| -> Vec<String> {
            verify(files, &Expected::default(), &quick())
                .unwrap()
                .iter()
                .map(|file| {
                    let folder = file.path.parent().unwrap().file_name().unwrap();
                    format!("{}/{}", folder.to_string_lossy(), name(&file.path))
                })
                .collect()
        };
        let expected = [
            "CD1/01.flac",
            "CD1/02.flac",
            "CD2/01.flac",
            "CD2/02.flac",
            "Disc 10/01.flac",
            "Disc 10/02.flac",
        ];
        assert_eq!(order(&files), expected);

        // Tracks numbered within each disc, without a disc tag, still go by their folder.
        for file in &files {
            let number = name(file)[..2].trim_start_matches('0').to_owned();
            tag_track(file, None, &number);
        }
        assert_eq!(order(&files), expected);
    }
}
