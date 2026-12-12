// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

/// What can go wrong managing scripts. A script's own failures are not errors: they are kept in
/// its [`ScriptInfo`](orf_api::v1::ScriptInfo).
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no script of that name in the scripts folder.
    #[error("there is no script '{0}' in the scripts folder")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, Error>;
