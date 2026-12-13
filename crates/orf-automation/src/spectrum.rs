// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The fake-lossless check: lossy audio (an MP3 or AAC decoded and stored again as FLAC or
//! WAV) has a sharp ceiling in its spectrum where the encoder's low-pass filter stood, between
//! about 15 and 19.5 kHz, with nothing but noise above it. Real lossless audio runs on up to
//! the 20 kHz or more that CD audio holds, or rolls off slowly.
//!
//! An [`Analyzer`] is fed the decoded samples of a file, averages the power spectrum of its
//! audible frames, and looks for a cliff in that average.

use std::f64::consts::PI;

/// Samples per analysed frame (a power of two).
const FRAME: usize = 2048;
/// Frames quieter than this (RMS, about -60 dBFS) say nothing about the spectrum.
const SILENT: f64 = 0.001;
/// Fewer audible frames than this are no evidence either way (about a second at 44.1 kHz).
const MIN_FRAMES: u32 = 20;
/// Sample rates below this cannot hold a lossy ceiling apart from the format's own.
const MIN_RATE: u32 = 44_100;
/// Where a ceiling is looked for, in Hz, and how finely.
const FIRST_CUTOFF: u32 = 15_000;
const LAST_CUTOFF: u32 = 19_500;
const CUTOFF_STEP: u32 = 250;
/// The bands compared around a candidate ceiling, in Hz relative to it, and the width of the
/// bands checked above that.
const BELOW: (u32, u32) = (1_000, 100);
const ABOVE_FROM: u32 = 300;
const ABOVE_WIDTH: u32 = 1_000;
/// How far under the band below the ceiling everything above it must stay, in dB.
const DROP_DB: f64 = 30.0;
/// Room left under the Nyquist frequency, where resampling filters have their own edge.
const NYQUIST_MARGIN: u32 = 200;

/// Averages the spectrum of the audible frames of what is pushed into it.
pub struct Analyzer {
    rate: u32,
    channels: usize,
    window: Vec<f64>,
    window_power: f64,
    twiddles: Vec<(f64, f64)>,
    reversed: Vec<usize>,
    re: Vec<f64>,
    im: Vec<f64>,
    /// The mono mix of the frame being filled.
    frame: Vec<f64>,
    /// The channels of the sample frame being read, summed, and how many are in.
    sum: f64,
    seen: usize,
    power: Vec<f64>,
    audible: u32,
}

impl Analyzer {
    /// For interleaved samples at `rate` Hz in `channels` channels.
    #[must_use]
    pub fn new(rate: u32, channels: u8) -> Self {
        let window: Vec<f64> = (0..FRAME)
            .map(|n| 0.5 - 0.5 * (2.0 * PI * n as f64 / FRAME as f64).cos())
            .collect();
        let window_power = window.iter().map(|w| w * w).sum();
        let bits = FRAME.trailing_zeros();
        Self {
            rate,
            channels: usize::from(channels.max(1)),
            window,
            window_power,
            twiddles: (0..FRAME / 2)
                .map(|k| {
                    let angle = -2.0 * PI * k as f64 / FRAME as f64;
                    (angle.cos(), angle.sin())
                })
                .collect(),
            reversed: (0..FRAME)
                .map(|n| n.reverse_bits() >> (usize::BITS - bits))
                .collect(),
            re: vec![0.0; FRAME],
            im: vec![0.0; FRAME],
            frame: Vec::with_capacity(FRAME),
            sum: 0.0,
            seen: 0,
            power: vec![0.0; FRAME / 2 + 1],
            audible: 0,
        }
    }

    /// Adds interleaved samples; a sample frame may be split between two calls.
    pub fn push(&mut self, samples: &[f32]) {
        for sample in samples {
            self.sum += f64::from(*sample);
            self.seen += 1;
            if self.seen < self.channels {
                continue;
            }
            self.frame.push(self.sum / self.channels as f64);
            self.sum = 0.0;
            self.seen = 0;
            if self.frame.len() == FRAME {
                self.analyse();
                self.frame.clear();
            }
        }
    }

    /// Adds the power spectrum of the frame, when it is loud enough to have one.
    fn analyse(&mut self) {
        let rms = (self.frame.iter().map(|s| s * s).sum::<f64>() / FRAME as f64).sqrt();
        if rms < SILENT {
            return;
        }
        for (n, &target) in self.reversed.iter().enumerate() {
            if let (Some(re), Some(sample), Some(window)) = (
                self.re.get_mut(target),
                self.frame.get(n),
                self.window.get(n),
            ) {
                *re = sample * window;
            }
        }
        self.im.fill(0.0);
        self.transform();
        for (k, power) in self.power.iter_mut().enumerate() {
            if let (Some(re), Some(im)) = (self.re.get(k), self.im.get(k)) {
                *power += re * re + im * im;
            }
        }
        self.audible += 1;
    }

    /// The radix-2 FFT over `re` and `im`, whose input is in bit-reversed order.
    fn transform(&mut self) {
        let mut half = 1;
        while half < FRAME {
            let stride = FRAME / (2 * half);
            let blocks = self
                .re
                .chunks_exact_mut(2 * half)
                .zip(self.im.chunks_exact_mut(2 * half));
            for (re, im) in blocks {
                let (re_lo, re_hi) = re.split_at_mut(half);
                let (im_lo, im_hi) = im.split_at_mut(half);
                let pairs = re_lo.iter_mut().zip(re_hi).zip(im_lo.iter_mut().zip(im_hi));
                for (k, ((re_a, re_b), (im_a, im_b))) in pairs.enumerate() {
                    let (c, s) = self.twiddles.get(k * stride).copied().unwrap_or((1.0, 0.0));
                    let re_t = *re_b * c - *im_b * s;
                    let im_t = *re_b * s + *im_b * c;
                    *re_b = *re_a - re_t;
                    *im_b = *im_a - im_t;
                    *re_a += re_t;
                    *im_a += im_t;
                }
            }
            half *= 2;
        }
    }

    /// The mean level, in dB, of the average spectrum between two frequencies.
    fn level(&self, from: u32, to: u32) -> f64 {
        let bin = |hz: u32| (f64::from(hz) * FRAME as f64 / f64::from(self.rate)).round() as usize;
        let (first, last) = (bin(from), bin(to).min(FRAME / 2));
        let bins = self.power.get(first..=last).unwrap_or_default();
        if bins.is_empty() {
            return f64::NEG_INFINITY;
        }
        let mean = bins.iter().sum::<f64>() / bins.len() as f64;
        10.0 * (mean / (f64::from(self.audible) * self.window_power) + 1e-30).log10()
    }

    /// The frequency, in Hz, where the spectrum falls off a cliff in the range lossy encoders
    /// put their low-pass in, if it does there and stays down to the Nyquist frequency.
    /// `None` for a spectrum without one, and for too little audible sound or too low a sample
    /// rate to tell.
    #[must_use]
    pub fn ceiling(&self) -> Option<u32> {
        if self.audible < MIN_FRAMES || self.rate < MIN_RATE {
            return None;
        }
        let top = self.rate / 2 - NYQUIST_MARGIN;
        for cutoff in (FIRST_CUTOFF..=LAST_CUTOFF).step_by(CUTOFF_STEP as usize) {
            let first_above = cutoff + ABOVE_FROM;
            if first_above + ABOVE_WIDTH > top {
                break;
            }
            let below = self.level(cutoff - BELOW.0, cutoff - BELOW.1);
            let drop = below - self.level(first_above, first_above + ABOVE_WIDTH);
            if drop < DROP_DB {
                continue;
            }
            let stays_down = (first_above..top)
                .step_by(ABOVE_WIDTH as usize)
                .all(|from| below - self.level(from, (from + ABOVE_WIDTH).min(top)) >= DROP_DB);
            // The first such place is the ceiling: the candidates below it still have
            // sound in the band that is compared above them.
            if stays_down {
                return Some(cutoff);
            }
        }
        None
    }
}

/// Synthetic audio for the tests of this module and of the verification.
#[cfg(test)]
pub(crate) mod testing {
    use super::PI;

    /// `seconds` of a flat spectrum of sines every 100 Hz up to `top` Hz, as stereo.
    pub(crate) fn tones(rate: u32, top: u32, seconds: u32, channels: u8) -> Vec<f32> {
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
                std::iter::repeat_n(sample as f32, usize::from(channels))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::tones;
    use super::*;

    fn ceiling_of(samples: &[f32], rate: u32, channels: u8) -> Option<u32> {
        let mut analyzer = Analyzer::new(rate, channels);
        // Reads of an odd size split sample frames, as a decoder may.
        for chunk in samples.chunks(1001) {
            analyzer.push(chunk);
        }
        analyzer.ceiling()
    }

    #[test]
    fn a_ceiling_at_16_khz_is_found_where_the_encoder_left_it() {
        let found = ceiling_of(&tones(44_100, 16_000, 2, 2), 44_100, 2).unwrap();
        assert!(
            (15_500..=16_500).contains(&found),
            "a ceiling at 16 kHz was found at {found} Hz"
        );
    }

    #[test]
    fn audio_that_runs_up_to_the_top_has_no_ceiling() {
        assert_eq!(ceiling_of(&tones(44_100, 21_000, 2, 2), 44_100, 2), None);
        // Nor does a spectrum that only ends above where lossy encoders stop.
        assert_eq!(ceiling_of(&tones(44_100, 20_300, 2, 2), 44_100, 2), None);
    }

    #[test]
    fn a_mono_file_at_a_high_rate_is_read_the_same() {
        let found = ceiling_of(&tones(96_000, 17_000, 2, 1), 96_000, 1).unwrap();
        assert!((16_500..=17_500).contains(&found), "{found}");
    }

    #[test]
    fn silence_and_a_short_clip_prove_nothing() {
        assert_eq!(ceiling_of(&vec![0.0; 44_100 * 3 * 2], 44_100, 2), None);
        assert_eq!(
            ceiling_of(&tones(44_100, 16_000, 1, 2)[..8_000], 44_100, 2),
            None
        );
    }

    #[test]
    fn a_low_sample_rate_has_its_own_ceiling() {
        assert_eq!(ceiling_of(&tones(32_000, 14_000, 2, 2), 32_000, 2), None);
    }
}
