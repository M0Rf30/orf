// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Store rows as the native API's DTOs.

use orf_api::v1::{self, TransferInfo};
use orf_core::store::{Direction, TransferRecord};

#[must_use]
pub fn direction(direction: Direction) -> v1::Direction {
    match direction {
        Direction::Download => v1::Direction::Download,
        Direction::Upload => v1::Direction::Upload,
    }
}

#[must_use]
pub fn transfer_info(record: &TransferRecord) -> TransferInfo {
    TransferInfo {
        id: record.id,
        direction: direction(record.direction),
        user: record.username.clone(),
        path: record.remote_path.clone(),
        size: record.size,
        state: record.api_state(),
        bytes_transferred: record.bytes_transferred,
        average_speed: record.average_speed,
        queue_position: record.queue_position,
        local_path: record.local_path.clone(),
        requested_at: record.requested_at,
        started_at: record.started_at,
        ended_at: record.ended_at,
    }
}
