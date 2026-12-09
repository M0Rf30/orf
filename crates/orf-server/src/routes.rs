// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Routes that remember what they are, so a spec can be checked against them.

use std::sync::Arc;

use axum::Router;
use axum::routing::MethodRouter;

use crate::daemon::Daemon;

pub struct RouteSet {
    router: Router<Arc<Daemon>>,
    table: Vec<(&'static str, &'static str)>,
}

impl RouteSet {
    #[must_use]
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            table: Vec::new(),
        }
    }

    /// Adds `handler` for `method` (lowercase, as the spec writes it) at `path`.
    #[must_use]
    pub fn add(
        mut self,
        method: &'static str,
        path: &'static str,
        handler: MethodRouter<Arc<Daemon>>,
    ) -> Self {
        self.router = self.router.route(path, handler);
        self.table.push((method, path));
        self
    }

    pub fn into_router(self) -> Router<Arc<Daemon>> {
        self.router
    }

    #[must_use]
    pub fn into_table(self) -> Vec<(&'static str, &'static str)> {
        self.table
    }
}

impl Default for RouteSet {
    fn default() -> Self {
        Self::new()
    }
}
