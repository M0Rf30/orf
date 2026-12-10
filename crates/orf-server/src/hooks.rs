// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Webhooks and scripts: what the daemon calls when an event happens (slskd's
//! `integration.webhooks` and `integration.scripts`).

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;

use crate::daemon::Daemon;
use crate::events::Event;
use crate::settings::{Script, ScriptArgs, ScriptRun, Webhook};

const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How many scripts run at once; the others wait their turn.
const SCRIPTS_AT_ONCE: usize = 8;
/// How long a script may run before it is killed.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);
/// How much of a script's stderr is kept for the log.
const STDERR_KEPT: u64 = 64 * 1024;

fn wants(on: &[String], event: &Event) -> bool {
    let kind = event.kind.to_ascii_lowercase();
    on.iter().any(|name| name == "any" || *name == kind)
}

/// Starts the task that delivers events to the configured webhooks and scripts.
pub fn spawn(daemon: &Arc<Daemon>) {
    if daemon.settings.webhooks.is_empty() && daemon.settings.scripts.is_empty() {
        return;
    }
    let mut events = daemon.bus.subscribe();
    let daemon = daemon.clone();
    let running = Arc::new(Semaphore::new(SCRIPTS_AT_ONCE));
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "events were dropped before the hooks saw them");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            for hook in daemon
                .settings
                .webhooks
                .iter()
                .filter(|h| wants(&h.on, &event))
            {
                tokio::spawn(call_webhook(hook.clone(), event.clone()));
            }
            for script in daemon
                .settings
                .scripts
                .iter()
                .filter(|s| wants(&s.on, &event))
            {
                tokio::spawn(run_script(script.clone(), event.clone(), running.clone()));
            }
        }
    });
}

async fn call_webhook(hook: Webhook, event: Arc<Event>) {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(hook.timeout_ms))
        .danger_accept_invalid_certs(hook.ignore_certificate_errors)
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(webhook = %hook.name, %error, "cannot build the webhook's HTTP client");
            return;
        }
    };
    let body = event.json();
    let mut delay = BACKOFF_START;
    for attempt in 1..=hook.attempts {
        let mut request = client.post(&hook.url).json(&body);
        for (name, value) in &hook.headers {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                tracing::debug!(webhook = %hook.name, event = %event.kind, "webhook delivered");
                return;
            }
            Ok(response) => tracing::warn!(
                webhook = %hook.name, attempt, status = %response.status(),
                "the webhook's endpoint refused the event"
            ),
            Err(error) => {
                tracing::warn!(webhook = %hook.name, attempt, %error, "the webhook failed")
            }
        }
        if attempt < hook.attempts {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(BACKOFF_MAX);
        }
    }
    tracing::error!(webhook = %hook.name, event = %event.kind, "the webhook gave up");
}

async fn run_script(script: Script, event: Arc<Event>, running: Arc<Semaphore>) {
    // The semaphore is never closed.
    let Ok(_turn) = running.acquire_owned().await else {
        return;
    };
    let mut command = match &script.run {
        ScriptRun::Command(line) => {
            let mut command = Command::new("sh");
            command.arg("-c").arg(line);
            command
        }
        ScriptRun::Executable { executable, args } => {
            let mut command = Command::new(executable);
            match args {
                ScriptArgs::None => {}
                ScriptArgs::Line(line) => {
                    command.args(line.split_whitespace());
                }
                ScriptArgs::List(list) => {
                    command.args(list);
                }
            }
            command
        }
    };
    command
        .env("SLSKD_SCRIPT_DATA", event.json().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::error!(script = %script.name, %error, "the script could not be started");
            return;
        }
    };
    let finished = tokio::time::timeout(SCRIPT_TIMEOUT, async {
        let mut stderr = Vec::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = (&mut pipe).take(STDERR_KEPT).read_to_end(&mut stderr).await;
            // The rest is read and dropped, so a chatty script never blocks on a full pipe.
            let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
        }
        child.wait().await.map(|status| (status, stderr))
    })
    .await;
    let outcome = match finished {
        Ok(outcome) => outcome,
        Err(_) => {
            let _ = child.kill().await;
            tracing::warn!(script = %script.name, "the script ran too long and was killed");
            return;
        }
    };
    match outcome.map(|(status, stderr)| (status, String::from_utf8_lossy(&stderr).into_owned())) {
        Ok((status, stderr)) if status.success() && stderr.trim().is_empty() => {
            tracing::debug!(script = %script.name, event = %event.kind, "script finished");
        }
        Ok((status, stderr)) => tracing::warn!(
            script = %script.name, %status, stderr = %stderr.trim(),
            "the script reported a failure"
        ),
        Err(error) => {
            tracing::warn!(script = %script.name, %error, "the script could not be awaited")
        }
    }
}
