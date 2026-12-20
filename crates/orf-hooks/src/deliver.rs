// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Webhooks and scripts: what the daemon calls when an event happens (slskd's
//! `integration.webhooks` and `integration.scripts`).

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use orf_api::v1::WebhookDelivery;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use crate::events::{Bus, Event};
use crate::ids;
use crate::settings::{Script, ScriptArgs, ScriptRun, Webhook};
use crate::time;

const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How many scripts run at once; the others wait their turn.
const SCRIPTS_AT_ONCE: usize = 8;
/// How long a script may run before it is killed.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(300);
/// How many webhook deliveries are in flight at once; a burst of events waits its turn.
const WEBHOOKS_AT_ONCE: usize = 32;
/// How many deliveries (webhook calls and scripts) may be waiting or running; an event that
/// would pass it is dropped, so a stuck endpoint cannot pile up tasks without end.
const PENDING_MAX: usize = 256;
/// The most a script's `SLSKD_SCRIPT_DATA` holds: one environment string may not pass 128 KiB.
const SCRIPT_DATA_MAX: usize = 100 * 1024;
/// How much of a script's stderr is kept for the log.
const STDERR_KEPT: u64 = 64 * 1024;

fn wants(on: &[String], event: &Event) -> bool {
    let kind = event.kind.to_ascii_lowercase();
    on.iter().any(|name| name == "any" || *name == kind)
}

/// The last delivery of each webhook, by name.
#[derive(Debug, Default)]
pub struct Deliveries {
    last: Mutex<HashMap<String, WebhookDelivery>>,
}

impl Deliveries {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers `delivery` as the last of its webhook.
    pub fn record(&self, delivery: WebhookDelivery) {
        self.last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(delivery.name.clone(), delivery);
    }

    /// The last delivery of each webhook that has made one, by name.
    #[must_use]
    pub fn all(&self) -> Vec<WebhookDelivery> {
        let mut all: Vec<WebhookDelivery> = self
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }
}

/// The task that delivers events. Dropping the handle leaves it running; [`stop`](Self::stop)
/// ends it, and the deliveries already under way finish.
#[derive(Debug)]
pub struct HookHandle {
    task: Option<JoinHandle<()>>,
}

impl HookHandle {
    /// Stops delivering.
    pub fn stop(self) {
        if let Some(task) = self.task {
            task.abort();
        }
    }
}

/// A place among the pending deliveries; it is given back when dropped.
struct Pending(Arc<AtomicUsize>);

impl Pending {
    fn take(count: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(count.clone()))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn client_of(hook: &Webhook) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(hook.timeout_ms))
        .danger_accept_invalid_certs(hook.ignore_certificate_errors)
        .build()
}

/// Starts the task that delivers the bus's events to `webhooks` and `scripts`, and records
/// each webhook's last delivery in `deliveries`. It must run inside a Tokio runtime.
pub fn spawn(
    bus: &Bus,
    webhooks: Vec<Webhook>,
    scripts: Vec<Script>,
    deliveries: Arc<Deliveries>,
) -> HookHandle {
    if webhooks.is_empty() && scripts.is_empty() {
        return HookHandle { task: None };
    }
    let mut events = bus.subscribe();
    let running = Arc::new(Semaphore::new(SCRIPTS_AT_ONCE));
    let sending = Arc::new(Semaphore::new(WEBHOOKS_AT_ONCE));
    let pending = Arc::new(AtomicUsize::new(0));
    let mut hooks = Vec::new();
    for hook in webhooks {
        match client_of(&hook) {
            Ok(client) => hooks.push((hook, client)),
            Err(error) => {
                tracing::error!(webhook = %hook.name, %error, "cannot build the webhook's HTTP client");
            }
        }
    }
    let task = tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "events were dropped before the hooks saw them");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            for (hook, client) in hooks.iter().filter(|(h, _)| wants(&h.on, &event)) {
                let Some(place) = Pending::take(&pending, PENDING_MAX) else {
                    tracing::warn!(webhook = %hook.name, event = %event.kind, "too many deliveries are waiting; the event is dropped for this webhook");
                    continue;
                };
                let call = call_webhook(
                    hook.clone(),
                    client.clone(),
                    event.clone(),
                    sending.clone(),
                    deliveries.clone(),
                );
                tokio::spawn(async move {
                    let _place = place;
                    call.await;
                });
            }
            for script in scripts.iter().filter(|s| wants(&s.on, &event)) {
                let Some(place) = Pending::take(&pending, PENDING_MAX) else {
                    tracing::warn!(script = %script.name, event = %event.kind, "too many deliveries are waiting; the event is dropped for this script");
                    continue;
                };
                let run = run_script(script.clone(), event.clone(), running.clone());
                tokio::spawn(async move {
                    let _place = place;
                    run.await;
                });
            }
        }
    });
    HookHandle { task: Some(task) }
}

/// Sends a `Noop` event to `hook` once, with its headers, timeout and certificate setting,
/// whatever its `attempts` and `on` say, and reports what came of it; it is also recorded in
/// `deliveries` when one is given.
pub async fn test_webhook(hook: &Webhook, deliveries: Option<&Deliveries>) -> WebhookDelivery {
    let event = Event {
        id: ids::random_guid(),
        at_ms: time::now_ms(),
        kind: "Noop".to_owned(),
        fields: serde_json::Map::new(),
    };
    let once = Webhook {
        attempts: 1,
        ..hook.clone()
    };
    let delivery = match client_of(&once) {
        Ok(client) => deliver(&once, &client, &event).await,
        Err(error) => WebhookDelivery {
            name: hook.name.clone(),
            at_ms: time::now_ms(),
            event: event.kind.clone(),
            ok: false,
            status: None,
            error: Some(error.to_string()),
            attempts: 0,
        },
    };
    if let Some(deliveries) = deliveries {
        deliveries.record(delivery.clone());
    }
    delivery
}

/// Calls the webhook up to its attempts, and says how it went.
async fn deliver(hook: &Webhook, client: &reqwest::Client, event: &Event) -> WebhookDelivery {
    let body = event.json();
    let mut delay = BACKOFF_START;
    let mut status = None;
    let mut error = None;
    let mut made = 0;
    let mut ok = false;
    for attempt in 1..=hook.attempts {
        made = attempt;
        let mut request = client.post(&hook.url).json(&body);
        for (name, value) in &hook.headers {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                tracing::debug!(webhook = %hook.name, event = %event.kind, "webhook delivered");
                status = Some(response.status().as_u16());
                error = None;
                ok = true;
                break;
            }
            Ok(response) => {
                tracing::warn!(
                    webhook = %hook.name, attempt, status = %response.status(),
                    "the webhook's endpoint refused the event"
                );
                status = Some(response.status().as_u16());
                error = Some(format!("the endpoint answered {}", response.status()));
            }
            Err(failure) => {
                tracing::warn!(webhook = %hook.name, attempt, error = %failure, "the webhook failed");
                status = None;
                error = Some(failure.without_url().to_string());
            }
        }
        if attempt < hook.attempts {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(BACKOFF_MAX);
        }
    }
    if !ok {
        tracing::error!(webhook = %hook.name, event = %event.kind, "the webhook gave up");
    }
    WebhookDelivery {
        name: hook.name.clone(),
        at_ms: time::now_ms(),
        event: event.kind.clone(),
        ok,
        status,
        error,
        attempts: made,
    }
}

async fn call_webhook(
    hook: Webhook,
    client: reqwest::Client,
    event: Arc<Event>,
    sending: Arc<Semaphore>,
    deliveries: Arc<Deliveries>,
) {
    // The semaphore is never closed.
    let Ok(_turn) = sending.acquire_owned().await else {
        return;
    };
    deliveries.record(deliver(&hook, &client, &event).await);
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
    let mut data = event.json().to_string();
    if data.len() > SCRIPT_DATA_MAX {
        // The system would refuse to start the script with it.
        tracing::warn!(script = %script.name, event = %event.kind, bytes = data.len(), "the event is too big for the script's environment; it gets the type only");
        data = serde_json::json!({
            "id": event.id,
            "type": event.kind,
            "version": 0,
            "truncated": true,
        })
        .to_string();
    }
    command
        .env("SLSKD_SCRIPT_DATA", data)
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use orf_core::Store;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// An endpoint that answers every request with `status` and keeps what it was sent.
    async fn endpoint(status: u16) -> (String, Arc<StdMutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let kept = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 8192];
                    let mut text = String::new();
                    // The request is small: read until the JSON body is in.
                    while !text.trim_end().ends_with('}') {
                        let Ok(read) = socket.read(&mut buffer).await else {
                            return;
                        };
                        if read == 0 {
                            break;
                        }
                        text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                    }
                    kept.lock().unwrap().push(text);
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        (url, seen)
    }

    fn hook(url: &str, attempts: u32) -> Webhook {
        Webhook {
            name: "h".to_owned(),
            on: vec!["any".to_owned()],
            url: url.to_owned(),
            headers: vec![("X-Token".to_owned(), "secret".to_owned())],
            ignore_certificate_errors: false,
            timeout_ms: 2000,
            attempts,
        }
    }

    #[test]
    fn pending_deliveries_are_bounded_and_given_back() {
        let count = Arc::new(AtomicUsize::new(0));
        let held: Vec<_> = (0..3).filter_map(|_| Pending::take(&count, 3)).collect();
        assert_eq!(held.len(), 3);
        assert!(Pending::take(&count, 3).is_none());
        drop(held);
        assert!(Pending::take(&count, 3).is_some());
    }

    #[tokio::test]
    async fn a_test_sends_a_noop_with_the_headers_and_records_the_answer() {
        let (url, seen) = endpoint(200).await;
        let deliveries = Deliveries::new();
        let delivery = test_webhook(&hook(&url, 5), Some(&deliveries)).await;
        assert!(delivery.ok, "{delivery:?}");
        assert_eq!(delivery.status, Some(200));
        assert_eq!(delivery.event, "Noop");
        assert_eq!(delivery.attempts, 1);
        assert_eq!(deliveries.all(), vec![delivery]);
        let request = seen.lock().unwrap().remove(0).to_ascii_lowercase();
        assert!(request.contains("x-token: secret"), "{request}");
        assert!(request.contains(r#""type":"noop""#), "{request}");
        assert!(request.contains(r#""version":0"#), "{request}");
    }

    #[tokio::test]
    async fn a_refusing_endpoint_and_a_dead_one_are_failed_deliveries() {
        let (url, _) = endpoint(500).await;
        let refused = test_webhook(&hook(&url, 1), None).await;
        assert!(!refused.ok);
        assert_eq!(refused.status, Some(500));
        assert!(refused.error.is_some());
        let dead = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}/hook", listener.local_addr().unwrap())
        };
        let gone = test_webhook(&hook(&dead, 1), None).await;
        assert!(!gone.ok);
        assert_eq!(gone.status, None);
        assert!(gone.error.is_some());
    }

    #[tokio::test]
    async fn events_are_delivered_and_the_last_one_of_each_hook_is_kept() {
        let (url, seen) = endpoint(204).await;
        let (failing, _) = endpoint(503).await;
        let bus = Bus::new(Arc::new(Store::open_in_memory().unwrap()));
        let deliveries = Arc::new(Deliveries::new());
        let mut good = hook(&url, 1);
        good.on = vec!["wantadded".to_owned()];
        let mut bad = hook(&failing, 2);
        bad.name = "bad".to_owned();
        bad.on = vec!["any".to_owned()];
        let handle = spawn(&bus, vec![good, bad], Vec::new(), deliveries.clone());
        bus.raise("WantAdded", json!({"wantId": 1})).await.unwrap();
        // The failing hook retries after a second.
        tokio::time::timeout(Duration::from_secs(10), async {
            while deliveries.all().len() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let all = deliveries.all();
        assert_eq!(all[0].name, "bad");
        assert!(!all[0].ok);
        assert_eq!(all[0].attempts, 2);
        assert_eq!(all[0].status, Some(503));
        assert_eq!(all[1].name, "h");
        assert!(all[1].ok);
        assert_eq!(all[1].status, Some(204));
        assert_eq!(all[1].event, "WantAdded");
        assert!(seen.lock().unwrap()[0].contains(r#""wantId":1"#));
        handle.stop();
        // Stopped: later events reach nobody.
        let before = deliveries.all()[1].at_ms;
        bus.raise("WantAdded", json!({"wantId": 2})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(deliveries.all()[1].at_ms, before);
    }
}
