// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The webhooks and scripts, and how slskd's `integration.webhooks` and `integration.scripts`
//! are read into them.

use serde_json::Value;

use crate::tree::{TreeError, at, bad, flag, normalize, number, strings, text};

/// The event types a hook may name, lowercased, besides the ones the API lists: `Noop` is what
/// a test sends.
const EXTRA_TYPES: &[&str] = &["noop"];

/// The most attempts a webhook may ask for; a larger number is lowered to it, so a typo does
/// not keep an endpoint under retry for hours.
pub const MAX_ATTEMPTS: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Webhook {
    pub name: String,
    /// Event type names, lowercased.
    pub on: Vec<String>,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub ignore_certificate_errors: bool,
    pub timeout_ms: u64,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptRun {
    /// Run by the system shell (`sh -c`).
    Command(String),
    Executable {
        executable: String,
        args: ScriptArgs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptArgs {
    None,
    /// One string, split on whitespace.
    Line(String),
    List(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub name: String,
    /// Event type names, lowercased.
    pub on: Vec<String>,
    pub run: ScriptRun,
}

/// The name an event type is spelled with in the API, for a lowercased `name`.
#[must_use]
pub fn canonical_event(name: &str) -> Option<&'static str> {
    orf_api::v1::EVENT_TYPES
        .iter()
        .copied()
        .chain(["Noop"])
        .find(|known| known.eq_ignore_ascii_case(name))
}

fn event_types(node: &Value) -> Result<Vec<String>, TreeError> {
    let mut out = Vec::new();
    for name in strings(node, &["on"]) {
        let lower = name.to_ascii_lowercase();
        let known = orf_api::v1::EVENT_TYPES
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&lower))
            || EXTRA_TYPES.contains(&lower.as_str());
        if !known {
            return bad(format!("unknown event type '{name}'"));
        }
        out.push(lower);
    }
    Ok(out)
}

/// Reads slskd's `integration` node (its `webhooks` and `scripts`). Keys may be spelled any
/// way slskd accepts; the names of the hooks are kept as written.
pub fn parse(integration: &Value) -> Result<(Vec<Webhook>, Vec<Script>), TreeError> {
    let mut root = serde_json::Map::new();
    root.insert("integration".to_owned(), integration.clone());
    let tree = normalize(Value::Object(root));
    let mut webhooks = Vec::new();
    let mut scripts = Vec::new();
    if let Some(Value::Object(hooks)) = at(&tree, &["integration", "webhooks"]) {
        for (name, hook) in hooks {
            webhooks.push(webhook(name, hook)?);
        }
    }
    if let Some(Value::Object(list)) = at(&tree, &["integration", "scripts"]) {
        for (name, script) in list {
            scripts.push(self::script(name, script)?);
        }
    }
    Ok((webhooks, scripts))
}

fn webhook(name: &str, hook: &Value) -> Result<Webhook, TreeError> {
    let on = event_types(hook)?;
    let url = text(hook, &["call", "url"])
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| TreeError(format!("webhook '{name}' has no call.url")))?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return bad(format!(
            "webhook '{name}': the url must include the protocol (http:// or https://)"
        ));
    }
    let headers = match at(hook, &["call", "headers"]) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| Some((text(item, &["name"])?, text(item, &["value"])?)))
            .collect(),
        _ => Vec::new(),
    };
    let timeout_ms = number(hook, &["timeout"])?.unwrap_or(5000);
    if timeout_ms < 500 {
        return bad(format!("webhook '{name}': timeout must be at least 500"));
    }
    let asked = number(hook, &["retry", "attempts"])?.unwrap_or(1).max(1);
    let attempts = u32::try_from(asked).unwrap_or(u32::MAX).min(MAX_ATTEMPTS);
    if asked > u64::from(MAX_ATTEMPTS) {
        tracing::warn!(webhook = %name, asked, max = MAX_ATTEMPTS, "retry.attempts is too high; using the maximum");
    }
    Ok(Webhook {
        name: name.to_owned(),
        on,
        url,
        headers,
        ignore_certificate_errors: flag(hook, &["call", "ignorecertificateerrors"])?
            .unwrap_or(false),
        timeout_ms,
        attempts,
    })
}

fn script(name: &str, script: &Value) -> Result<Script, TreeError> {
    let on = event_types(script)?;
    let command = text(script, &["run", "command"]).filter(|c| !c.trim().is_empty());
    let executable = text(script, &["run", "executable"]).filter(|c| !c.trim().is_empty());
    let line = text(script, &["run", "args"]).filter(|c| !c.trim().is_empty());
    let list_key = ["arglist", "argslist"]
        .into_iter()
        .find(|key| at(script, &["run", key]).is_some());
    let list = list_key.map(|key| strings(script, &["run", key]));
    let run = match (command, executable) {
        (Some(_), Some(_)) | (None, None) => {
            return bad(format!(
                "script '{name}': exactly one of run.command and run.executable must be set"
            ));
        }
        (Some(command), None) => ScriptRun::Command(command),
        (None, Some(executable)) => ScriptRun::Executable {
            executable,
            args: match (line, list) {
                (Some(_), Some(_)) => {
                    return bad(format!(
                        "script '{name}': only one of run.args and run.arglist may be set"
                    ));
                }
                (Some(line), None) => ScriptArgs::Line(line),
                (None, Some(list)) => ScriptArgs::List(list),
                (None, None) => ScriptArgs::None,
            },
        },
    };
    Ok(Script {
        name: name.to_owned(),
        on,
        run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_script_needs_exactly_one_way_to_run() {
        let error = parse(&json!({"scripts": {"s": {
            "on": ["downloadfilecomplete"],
            "run": {"command": "a", "executable": "b"}
        }}}))
        .unwrap_err();
        assert!(error.0.contains("exactly one"), "{error}");
    }

    #[test]
    fn webhooks_are_read_with_any_spelling_of_the_keys() {
        let (hooks, scripts) = parse(&json!({"webhooks": {"Hook": {
            "on": ["DownloadFileComplete"],
            "call": {
                "url": "http://example.org/x",
                "headers": [{"name": "X-A", "value": "b"}],
                "Ignore-Certificate-Errors": true
            },
            "retry": {"attempts": 3}
        }}}))
        .unwrap();
        assert!(scripts.is_empty());
        let hook = &hooks[0];
        assert_eq!(hook.name, "Hook");
        assert_eq!(hook.on, vec!["downloadfilecomplete"]);
        assert_eq!(hook.headers, vec![("X-A".to_owned(), "b".to_owned())]);
        assert_eq!(hook.attempts, 3);
        assert!(hook.ignore_certificate_errors);
        assert_eq!(hook.timeout_ms, 5000);
    }

    #[test]
    fn retry_attempts_are_capped() {
        let (hooks, _) = parse(&json!({"webhooks": {"h": {
            "on": ["Any"],
            "call": {"url": "http://a"},
            "retry": {"attempts": 4_000_000_000_u64}
        }}}))
        .unwrap();
        assert_eq!(hooks[0].attempts, MAX_ATTEMPTS);
    }

    #[test]
    fn what_a_hook_may_not_be_is_refused() {
        let hook = |call: Value, extra: Value| {
            let mut node = json!({"on": ["Any"], "call": call});
            node.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse(&json!({"webhooks": {"h": node}}))
        };
        assert!(hook(json!({"url": "ftp://a"}), json!({})).is_err());
        assert!(hook(json!({"url": "http://a"}), json!({"timeout": 100})).is_err());
        assert!(hook(json!({"url": "http://a"}), json!({"on": ["Nope"]})).is_err());
        assert!(hook(json!({}), json!({})).is_err());
        assert!(hook(json!({"url": "http://a"}), json!({"on": ["WantAdded"]})).is_ok());
    }
}
