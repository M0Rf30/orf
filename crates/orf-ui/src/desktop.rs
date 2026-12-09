// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the window meets the desktop: opening folders and registering the `slsk://` handler.
//! A page in the browser has neither.

/// The desktop file that carries the `slsk://` scheme.
pub const DESKTOP_ID: &str = "io.github.m0rf30.Orf.desktop";

/// Opens a file or folder with the desktop's default application.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_path(path: &str) {
    use std::process::{Command, Stdio};
    let _ = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Makes orf the handler of `slsk://` links.
///
/// # Errors
/// A readable reason when `xdg-mime` is missing or refuses.
#[cfg(not(target_arch = "wasm32"))]
pub fn register_url_handler() -> Result<(), String> {
    use std::process::Command;
    let status = Command::new("xdg-mime")
        .args(["default", DESKTOP_ID, "x-scheme-handler/slsk"])
        .status()
        .map_err(|e| e.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("xdg-mime: {status}"))
}

/// The browser cannot open a folder of the daemon's machine.
#[cfg(target_arch = "wasm32")]
pub fn open_path(_path: &str) {}

/// The browser cannot register a URL handler for the desktop.
///
/// # Errors
/// Always: the page is not an application of the desktop.
#[cfg(target_arch = "wasm32")]
pub fn register_url_handler() -> Result<(), String> {
    Err("not available in the browser".to_owned())
}

/// Opens `url` in aulos, which a running instance takes through MPRIS `OpenUri`.
///
/// # Errors
/// A readable reason when `busctl` is missing or aulos is not running.
#[cfg(not(target_arch = "wasm32"))]
pub fn play_in_aulos(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let output = Command::new("busctl")
        .args([
            "--user",
            "call",
            "org.mpris.MediaPlayer2.Aulos",
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "OpenUri",
            "s",
            url,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Appends `url` to the queue of the MPD server named by `MPD_HOST` and `MPD_PORT`
/// (default `127.0.0.1:6600`).
///
/// # Errors
/// A readable reason when the server is unreachable or refuses the URL.
#[cfg(not(target_arch = "wasm32"))]
pub fn add_to_rmpd(url: &str) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;

    let host = std::env::var("MPD_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("MPD_PORT").unwrap_or_else(|_| "6600".to_owned());
    let stream =
        std::net::TcpStream::connect(format!("{host}:{port}")).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let mut out = stream.try_clone().map_err(|e| e.to_string())?;
    let mut lines = BufReader::new(stream);
    let mut line = String::new();
    lines.read_line(&mut line).map_err(|e| e.to_string())?;
    if !line.starts_with("OK MPD") {
        return Err(format!("{host}:{port} is not an MPD server"));
    }
    let quoted = url.replace('\\', "\\\\").replace('"', "\\\"");
    writeln!(out, "add \"{quoted}\"").map_err(|e| e.to_string())?;
    line.clear();
    lines.read_line(&mut line).map_err(|e| e.to_string())?;
    if line.starts_with("OK") {
        Ok(())
    } else {
        Err(line.trim().to_owned())
    }
}
