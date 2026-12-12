// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Store records as the API shows them.

use orf_api::v1::{CandidateInfo, JobInfo, WantInfo};
use orf_core::Store;
use orf_core::store::{CandidateRecord, JobRecord, StoreResult, WantRecord};

#[must_use]
pub fn want_info(want: &WantRecord) -> WantInfo {
    WantInfo {
        id: want.id,
        kind: want.kind,
        target: want.target.clone(),
        title: want.title.clone(),
        artist: want.artist.clone(),
        date: want.date.clone(),
        enabled: want.enabled,
        parent_id: want.parent_id,
        added_at: want.added_at,
        checked_at: want.checked_at,
        fulfilled_at: want.fulfilled_at,
    }
}

/// `bytes` and `total` are the job's current download's (see [`progress`]).
#[must_use]
pub fn job_info(job: &JobRecord, bytes: u64, total: u64) -> JobInfo {
    JobInfo {
        id: job.id,
        want_id: job.want_id,
        kind: job.kind,
        title: job.title.clone(),
        artist: job.artist.clone(),
        date: job.date.clone(),
        stage: job.stage,
        candidate: job.candidate,
        bytes,
        total,
        error: job.error.clone(),
        library_dir: job
            .library_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned()),
        created_at: job.created_at,
        updated_at: job.updated_at,
        finished_at: job.finished_at,
    }
}

#[must_use]
pub fn candidate_info(candidate: &CandidateRecord) -> CandidateInfo {
    CandidateInfo {
        rank: candidate.rank,
        user: candidate.username.clone(),
        directory: candidate.directory.clone(),
        files: candidate.files.clone(),
        score: candidate.score,
        reasons: candidate.reasons.clone(),
        rejected: candidate.rejected.clone(),
        state: candidate.state,
        failure: candidate.failure.clone(),
    }
}

/// Bytes downloaded so far and the size of the job's current download, from its transfer
/// rows. Blocking.
pub fn progress(store: &Store, job: &JobRecord) -> StoreResult<(u64, u64)> {
    let mut bytes = 0u64;
    let mut total = 0u64;
    for id in &job.transfer_ids {
        if let Some(row) = store.transfer(*id)? {
            bytes = bytes.saturating_add(row.bytes_transferred);
            total = total.saturating_add(row.size);
        }
    }
    Ok((bytes, total))
}
