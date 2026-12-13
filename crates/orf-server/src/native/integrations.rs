// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/integrations`: the webhooks and scripts the daemon runs, how each webhook's last delivery
//! went, and a test call.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use orf_api::v1::{HeaderPair, Integrations, RestartRequired, WebhookConfig, WebhookDelivery};
use orf_hooks::integrations::{from_hooks, from_tree, into_hooks, to_tree, webhook};

use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::settings_file::{self, REDACTED};

/// What the daemon runs, header values redacted.
pub async fn show(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Integrations>> {
    let mut integrations = running(&daemon);
    for hook in &mut integrations.webhooks {
        for header in &mut hook.headers {
            header.value = REDACTED.to_owned();
        }
    }
    Ok(Json(integrations))
}

fn running(daemon: &Daemon) -> Integrations {
    from_hooks(&daemon.settings.webhooks, &daemon.settings.scripts)
}

/// What `[daemon.integration]` of the file holds; nothing when it is absent or unreadable.
fn saved(table: &toml::Table) -> Integrations {
    table
        .get("daemon")
        .and_then(toml::Value::as_table)
        .and_then(|daemon| daemon.get("integration"))
        .and_then(|node| serde_json::to_value(node).ok())
        .and_then(|node| from_tree(&node).ok())
        .unwrap_or_default()
}

/// Puts back the header values a client sent as [`REDACTED`]: from the hook of the same name
/// in each of `known`, in order, by header name.
fn restore_headers(hook: &mut WebhookConfig, known: &[&Integrations]) -> Result<(), ApiError> {
    for header in &mut hook.headers {
        if header.value != REDACTED {
            continue;
        }
        let value = known
            .iter()
            .flat_map(|integrations| &integrations.webhooks)
            .filter(|old| old.name == hook.name)
            .flat_map(|old| &old.headers)
            .find(|old: &&HeaderPair| old.name.eq_ignore_ascii_case(&header.name))
            .map(|old| old.value.clone());
        header.value = value.ok_or_else(|| {
            ApiError::bad_request(format!(
                "the header '{}' of webhook '{}' has no saved value to keep",
                header.name, hook.name
            ))
        })?;
    }
    Ok(())
}

/// Replaces `[daemon.integration]` of `orf.toml`; the daemon runs the new webhooks and scripts
/// after a restart.
pub async fn replace(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Json(mut integrations): Json<Integrations>,
) -> NativeResult<Json<RestartRequired>> {
    identity.require_login_admin()?;
    let running = running(&daemon);
    settings_file::edit(&daemon.paths.orf_toml, |table| {
        let saved = saved(table);
        for hook in &mut integrations.webhooks {
            restore_headers(hook, &[&saved, &running])?;
        }
        into_hooks(&integrations).map_err(|error| ApiError::bad_request(error.to_string()))?;
        settings_file::set_integration(table, &to_tree(&integrations))
            .map_err(ApiError::bad_request)?;
        settings_file::validate(table).map_err(ApiError::bad_request)?;
        Ok(())
    })?;
    daemon
        .pending_restart
        .store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(Json(RestartRequired {
        restart_required: true,
    }))
}

/// The last delivery of each webhook that has made one.
pub async fn deliveries(State(daemon): State<Arc<Daemon>>) -> Json<Vec<WebhookDelivery>> {
    Json(daemon.deliveries.all())
}

/// Sends a `Noop` event to the webhook once. A hook the daemon runs has the result kept as its
/// last delivery.
pub async fn test(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Json(mut config): Json<WebhookConfig>,
) -> NativeResult<Json<WebhookDelivery>> {
    // The daemon makes a request to an address the caller picks, with headers the caller
    // may have stored: a login, as for changing them.
    identity.require_login_admin()?;
    let saved = saved(&settings_file::load(&daemon.paths.orf_toml)?);
    restore_headers(&mut config, &[&saved, &running(&daemon)])?;
    let hook = webhook(&config).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let runs = daemon
        .settings
        .webhooks
        .iter()
        .any(|running| running.name == hook.name);
    let record = runs.then_some(&*daemon.deliveries);
    Ok(Json(orf_hooks::deliver::test_webhook(&hook, record).await))
}
