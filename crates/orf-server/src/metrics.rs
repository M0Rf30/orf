// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What `/metrics` and `/api/v0/telemetry/metrics` report, in Prometheus's text format or as
//! JSON.

use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use orf_core::store::{Direction, TransferStates};
use serde_json::{Map, Value, json};

use crate::daemon::Daemon;
use crate::error::ApiError;
use orf_hooks::time;

pub struct Metric {
    pub name: &'static str,
    pub help: &'static str,
    /// `gauge` or `counter`.
    pub kind: &'static str,
    pub samples: Vec<(Vec<(&'static str, String)>, f64)>,
}

fn metric(
    name: &'static str,
    help: &'static str,
    kind: &'static str,
    samples: Vec<(Vec<(&'static str, String)>, f64)>,
) -> Metric {
    Metric {
        name,
        help,
        kind,
        samples,
    }
}

#[allow(clippy::cast_precision_loss)]
fn number(value: u64) -> f64 {
    value as f64
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Download => "download",
        Direction::Upload => "upload",
    }
}

pub async fn collect(daemon: &Daemon) -> Result<Vec<Metric>, ApiError> {
    let mut active = Vec::new();
    let mut queued = Vec::new();
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    let mut bytes = Vec::new();
    for direction in [Direction::Download, Direction::Upload] {
        let rows = daemon
            .db(move |store| store.transfers(direction, None))
            .await?;
        let label = || vec![("direction", direction_name(direction).to_owned())];
        let (mut a, mut q, mut s, mut f, mut b) = (0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
        for row in &rows {
            if row.state.is_succeeded() {
                s += 1;
                b += row.size;
            } else if row.state.is_completed() {
                f += 1;
            } else if row.state.contains(TransferStates::IN_PROGRESS) {
                a += 1;
            } else {
                q += 1;
            }
        }
        active.push((label(), number(a)));
        queued.push((label(), number(q)));
        succeeded.push((label(), number(s)));
        failed.push((label(), number(f)));
        bytes.push((label(), number(b)));
    }
    let (files, folders) = match daemon.engine.shares().await {
        Ok(shares) => (
            number(shares.file_count() as u64),
            number(shares.folder_count() as u64),
        ),
        Err(_) => (0.0, 0.0),
    };
    let uptime = (time::now_ms() - daemon.started_at_ms).max(0);
    #[allow(clippy::cast_precision_loss)]
    let uptime = uptime as f64 / 1000.0;
    let searches = number(daemon.searches.all().len() as u64);
    Ok(vec![
        metric(
            "orf_info",
            "The daemon's version.",
            "gauge",
            vec![(vec![("version", crate::VERSION.to_owned())], 1.0)],
        ),
        metric(
            "orf_uptime_seconds",
            "Seconds since the daemon started.",
            "gauge",
            vec![(vec![], uptime)],
        ),
        metric(
            "orf_server_connected",
            "Whether the Soulseek session is up.",
            "gauge",
            vec![(vec![], f64::from(u8::from(daemon.engine.is_connected())))],
        ),
        metric(
            "orf_transfers_active",
            "Transfers running.",
            "gauge",
            active,
        ),
        metric(
            "orf_transfers_queued",
            "Transfers waiting.",
            "gauge",
            queued,
        ),
        metric(
            "orf_transfers_succeeded",
            "Transfers finished whole, kept in the history.",
            "gauge",
            succeeded,
        ),
        metric(
            "orf_transfers_failed",
            "Transfers that ended without the file, kept in the history.",
            "gauge",
            failed,
        ),
        metric(
            "orf_transferred_bytes",
            "Bytes of the finished transfers.",
            "gauge",
            bytes,
        ),
        metric(
            "orf_searches",
            "Searches kept.",
            "gauge",
            vec![(vec![], searches)],
        ),
        metric(
            "orf_shared_files",
            "Files shared.",
            "gauge",
            vec![(vec![], files)],
        ),
        metric(
            "orf_shared_directories",
            "Folders shared.",
            "gauge",
            vec![(vec![], folders)],
        ),
        metric(
            "orf_http_requests_total",
            "Requests the HTTP API served.",
            "counter",
            vec![(vec![], number(daemon.http_requests.load(Ordering::Relaxed)))],
        ),
        metric(
            "orf_events_total",
            "Events raised since the daemon started.",
            "counter",
            vec![(vec![], number(daemon.bus.raised()))],
        ),
    ])
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// The text format Prometheus scrapes.
#[must_use]
pub fn prometheus(metrics: &[Metric]) -> String {
    let mut out = String::new();
    for metric in metrics {
        let _ = writeln!(out, "# HELP {} {}", metric.name, metric.help);
        let _ = writeln!(out, "# TYPE {} {}", metric.name, metric.kind);
        for (labels, value) in &metric.samples {
            if labels.is_empty() {
                let _ = writeln!(out, "{} {value}", metric.name);
            } else {
                let labels: Vec<String> = labels
                    .iter()
                    .map(|(key, value)| format!("{key}=\"{}\"", escape(value)))
                    .collect();
                let _ = writeln!(out, "{}{{{}}} {value}", metric.name, labels.join(","));
            }
        }
    }
    out
}

/// A metric name mapped to its value, or to its labelled values.
#[must_use]
pub fn as_json(metrics: &[Metric]) -> Value {
    let mut out = Map::new();
    for metric in metrics {
        let value = match metric.samples.as_slice() {
            [(labels, value)] if labels.is_empty() => json!(value),
            samples => Value::Array(
                samples
                    .iter()
                    .map(|(labels, value)| {
                        let labels: Map<String, Value> = labels
                            .iter()
                            .map(|(key, value)| ((*key).to_owned(), json!(value)))
                            .collect();
                        json!({"labels": labels, "value": value})
                    })
                    .collect(),
            ),
        };
        out.insert(metric.name.to_owned(), value);
    }
    Value::Object(out)
}

/// The headline numbers: each metric's total.
#[must_use]
pub fn kpis(metrics: &[Metric]) -> Value {
    let out: Map<String, Value> = metrics
        .iter()
        .filter(|metric| metric.name != "orf_info")
        .map(|metric| {
            let total: f64 = metric.samples.iter().map(|(_, value)| value).sum();
            (metric.name.to_owned(), json!(total))
        })
        .collect();
    Value::Object(out)
}
