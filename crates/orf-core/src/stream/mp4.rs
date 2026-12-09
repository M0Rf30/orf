// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Telling an MP4/M4A whose index follows its audio data from one whose index comes first.

/// Looks at the start of a file (the first 64 KiB is enough).
///
/// `Some(true)`: an MP4 whose `mdat` comes before its `moov`, which a player cannot start
/// playing before the whole file is there. `Some(false)`: `moov` first, or not an MP4.
/// `None`: the head ends before the question is settled.
#[must_use]
pub fn moov_after_mdat(head: &[u8]) -> Option<bool> {
    let mut at = 0usize;
    let mut first = true;
    loop {
        let header = head.get(at..at.checked_add(8)?)?;
        let size32 = u32::from_be_bytes(header.get(..4)?.try_into().ok()?);
        let kind = header.get(4..8)?;
        if first && kind != b"ftyp" {
            return Some(false);
        }
        first = false;
        match kind {
            b"moov" => return Some(false),
            b"mdat" => {
                let size = match size32 {
                    0 => return Some(true),
                    1 => {
                        let large = head.get(at + 8..at + 16)?;
                        u64::from_be_bytes(large.try_into().ok()?)
                    }
                    n => u64::from(n),
                };
                let end = u64::try_from(at).ok()?.checked_add(size)?;
                if end > u64::try_from(head.len()).ok()? {
                    return Some(true);
                }
                at = usize::try_from(end).ok()?;
                continue;
            }
            _ => {}
        }
        let size = match size32 {
            0 => return Some(false),
            1 => {
                let large = head.get(at + 8..at + 16)?;
                usize::try_from(u64::from_be_bytes(large.try_into().ok()?)).ok()?
            }
            n => usize::try_from(n).ok()?,
        };
        if size < 8 {
            return Some(false);
        }
        at = at.checked_add(size)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: usize) -> Vec<u8> {
        let mut out = u32::try_from(body + 8).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.resize(body + 8, 0);
        out
    }

    #[test]
    fn mdat_before_moov_holds_playback() {
        let mut file = boxed(b"ftyp", 16);
        file.extend(boxed(b"free", 8));
        // An mdat larger than what the head shows.
        file.extend_from_slice(&1_000_000u32.to_be_bytes());
        file.extend_from_slice(b"mdat");
        file.resize(512, 0);
        assert_eq!(moov_after_mdat(&file), Some(true));
    }

    #[test]
    fn moov_first_plays_at_once() {
        let mut file = boxed(b"ftyp", 16);
        file.extend(boxed(b"moov", 100));
        file.extend(boxed(b"mdat", 100));
        assert_eq!(moov_after_mdat(&file), Some(false));
    }

    #[test]
    fn a_small_mdat_followed_by_moov_is_not_held() {
        let mut file = boxed(b"ftyp", 16);
        file.extend(boxed(b"mdat", 50));
        file.extend(boxed(b"moov", 50));
        assert_eq!(moov_after_mdat(&file), Some(false));
    }

    #[test]
    fn other_formats_and_short_heads_are_not_held() {
        assert_eq!(moov_after_mdat(b"fLaC\0\0\0\"somebytes"), Some(false));
        assert_eq!(moov_after_mdat(&boxed(b"ftyp", 16)), None);
        assert_eq!(moov_after_mdat(b""), None);
    }
}
