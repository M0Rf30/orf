// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Packs the web UI (the `trunk build` output of `crates/orf-web`) for `src/web.rs` to embed:
//! every file is compressed into `$OUT_DIR/web/<path>.br` (brotli) and `<path>.gz` (gzip, for browsers
//! on plain HTTP, which do not take brotli there).
//!
//! The dist comes from `ORF_WEB_DIST` or `crates/orf-web/dist`. Without one the page says how to
//! build it, so `cargo build`, `clippy` and `test` work on a checkout that never ran trunk.

use std::env;
use std::error::Error;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const PLACEHOLDER: &str = "<!doctype html>\n<meta charset=\"utf-8\">\n<title>orfd</title>\n\
<body style=\"font:16px system-ui,sans-serif;max-width:40em;margin:4em auto;padding:0 1em\">\n\
<h1>orfd is running</h1>\n\
<p>This build of orfd does not carry the web UI. The API is at <code>api/orf/v1/</code>.</p>\n\
<p>To embed the UI, run <code>trunk build --release</code> in <code>crates/orf-web</code> and \
build orfd again (or point <code>ORF_WEB_DIST</code> at another dist).</p>\n";

fn files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn compress(bytes: &[u8], quality: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut packed = Vec::with_capacity(bytes.len() / 3);
    {
        let mut writer = brotli::CompressorWriter::new(&mut packed, 64 * 1024, quality, 22);
        writer.write_all(bytes)?;
        writer.flush()?;
    }
    Ok(packed)
}

fn gzip(bytes: &[u8], level: u32) -> std::io::Result<Vec<u8>> {
    let mut writer = flate2::write::GzEncoder::new(
        Vec::with_capacity(bytes.len() / 2),
        flate2::Compression::new(level),
    );
    writer.write_all(bytes)?;
    writer.finish()
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-env-changed=ORF_WEB_DIST");
    println!("cargo:rerun-if-changed=build.rs");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let dist =
        env::var_os("ORF_WEB_DIST").map_or_else(|| manifest.join("../orf-web/dist"), PathBuf::from);
    println!("cargo:rerun-if-changed={}", dist.display());

    let out = PathBuf::from(env::var("OUT_DIR")?).join("web");
    if out.exists() {
        fs::remove_dir_all(&out)?;
    }
    fs::create_dir_all(&out)?;
    // Quality 11 is slow on a big wasm file; a release build is the one that ships.
    let (quality, level) = if env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        (11, 9)
    } else {
        (5, 6)
    };

    let mut found = Vec::new();
    if dist.join("index.html").is_file() {
        files(&dist, &mut found)?;
    }
    if found.is_empty() {
        fs::write(
            out.join("index.html.br"),
            compress(PLACEHOLDER.as_bytes(), 5)?,
        )?;
        fs::write(out.join("index.html.gz"), gzip(PLACEHOLDER.as_bytes(), 6)?)?;
        return Ok(());
    }
    for path in found {
        let relative = path.strip_prefix(&dist)?;
        let target = out.join(format!("{}.br", relative.display()));
        let bytes = fs::read(&path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(target, compress(&bytes, quality)?)?;
        let target = out.join(format!("{}.gz", relative.display()));
        fs::write(target, gzip(&bytes, level)?)?;
    }
    Ok(())
}
