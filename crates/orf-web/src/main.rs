// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The browser entry: `trunk build` compiles this for wasm32 and bundles it with `index.html`.

// The browser: trunk runs this when the page loads.
#[cfg(target_arch = "wasm32")]
fn main() {
    orf_ui::run_web();
}

// The dependency only serves the browser build.
#[cfg(not(target_arch = "wasm32"))]
use orf_ui as _;

// On a desktop this crate only exists so the workspace builds; the desktop app is `orf`.
#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("orf-web is the browser build: run `trunk build` in crates/orf-web, or use `orf`.");
}
