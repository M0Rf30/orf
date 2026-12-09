// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd names transfers, searches and events by GUID; the store counts them. A GUID carries
//! the counter in its low 48 bits behind a fixed mark, so one maps back to the other with no table.

use uuid::Uuid;

const MARK: u128 = 0x6f72_6600_0000_4000_8000_0000_0000_0000;
const LOW: u128 = 0x0000_0000_0000_0000_0000_ffff_ffff_ffff;

/// The GUID of the row `id`, in the lowercase hyphenated form .NET writes.
#[must_use]
pub fn guid(id: i64) -> String {
    let counter = u128::from(id.unsigned_abs()) & LOW;
    Uuid::from_u128(MARK | counter).to_string()
}

/// The row a GUID made by [`guid`] stands for.
#[must_use]
pub fn unguid(text: &str) -> Option<i64> {
    let value = Uuid::parse_str(text.trim()).ok()?.as_u128();
    if value & !LOW != MARK {
        return None;
    }
    i64::try_from(value & LOW).ok()
}

/// A new random GUID.
#[must_use]
pub fn random_guid() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guid_maps_back_to_its_row() {
        assert_eq!(unguid(&guid(42)), Some(42));
        assert_eq!(unguid(&guid(1 << 40)), Some(1 << 40));
        assert_eq!(unguid(&random_guid()), None);
        assert_eq!(unguid("nonsense"), None);
    }
}
