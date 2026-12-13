// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The API's [`Integrations`] and slskd's `integration` settings tree (what is stored under
//! `[daemon.integration]` of `orf.toml`), both ways, with the same rules checking either.

use std::collections::HashSet;

use orf_api::v1::{HeaderPair, HookRun, HookScript, Integrations, WebhookConfig};
use serde_json::{Map, Value, json};

use crate::settings::{Script, ScriptArgs, ScriptRun, Webhook, canonical_event, parse};
use crate::tree::{TreeError, bad};

/// The `integration` node slskd's settings hold for `integrations`: `webhooks` and `scripts`,
/// each a map from name to the hook.
#[must_use]
pub fn to_tree(integrations: &Integrations) -> Value {
    let mut webhooks = Map::new();
    for hook in &integrations.webhooks {
        let headers: Vec<Value> = hook
            .headers
            .iter()
            .map(|pair| json!({"name": pair.name, "value": pair.value}))
            .collect();
        webhooks.insert(
            hook.name.clone(),
            json!({
                "on": hook.on,
                "call": {
                    "url": hook.url,
                    "headers": headers,
                    "ignore_certificate_errors": hook.ignore_certificate_errors,
                },
                "timeout": hook.timeout_ms,
                "retry": {"attempts": hook.attempts},
            }),
        );
    }
    let mut scripts = Map::new();
    for script in &integrations.scripts {
        let run = match &script.run {
            HookRun::Command { command } => json!({"command": command}),
            HookRun::Executable { executable, args } if args.is_empty() => {
                json!({"executable": executable})
            }
            HookRun::Executable { executable, args } => {
                json!({"executable": executable, "arglist": args})
            }
        };
        scripts.insert(script.name.clone(), json!({"on": script.on, "run": run}));
    }
    json!({"webhooks": webhooks, "scripts": scripts})
}

/// Checks `integrations` the way the daemon checks what it loads, and gives the webhooks and
/// scripts to run.
pub fn into_hooks(integrations: &Integrations) -> Result<(Vec<Webhook>, Vec<Script>), TreeError> {
    let mut names = HashSet::new();
    let hook_names = integrations.webhooks.iter().map(|hook| &hook.name);
    for name in hook_names {
        if name.trim().is_empty() {
            return bad("a webhook has no name");
        }
        if !names.insert(name) {
            return bad(format!("two webhooks are named '{name}'"));
        }
    }
    names.clear();
    for script in &integrations.scripts {
        if script.name.trim().is_empty() {
            return bad("a script has no name");
        }
        if !names.insert(&script.name) {
            return bad(format!("two scripts are named '{}'", script.name));
        }
    }
    parse(&to_tree(integrations))
}

/// Reads an `integration` node, the way the daemon does.
pub fn from_tree(node: &Value) -> Result<Integrations, TreeError> {
    let (webhooks, scripts) = parse(node)?;
    Ok(from_hooks(&webhooks, &scripts))
}

/// What the daemon runs, as the API shows it.
#[must_use]
pub fn from_hooks(webhooks: &[Webhook], scripts: &[Script]) -> Integrations {
    let on = |names: &[String]| {
        names
            .iter()
            .map(|name| canonical_event(name).unwrap_or(name.as_str()).to_owned())
            .collect()
    };
    Integrations {
        webhooks: webhooks
            .iter()
            .map(|hook| WebhookConfig {
                name: hook.name.clone(),
                on: on(&hook.on),
                url: hook.url.clone(),
                headers: hook
                    .headers
                    .iter()
                    .map(|(name, value)| HeaderPair {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .collect(),
                ignore_certificate_errors: hook.ignore_certificate_errors,
                timeout_ms: hook.timeout_ms,
                attempts: hook.attempts,
            })
            .collect(),
        scripts: scripts
            .iter()
            .map(|script| HookScript {
                name: script.name.clone(),
                on: on(&script.on),
                run: match &script.run {
                    ScriptRun::Command(command) => HookRun::Command {
                        command: command.clone(),
                    },
                    ScriptRun::Executable { executable, args } => HookRun::Executable {
                        executable: executable.clone(),
                        args: match args {
                            ScriptArgs::None => Vec::new(),
                            ScriptArgs::Line(line) => {
                                line.split_whitespace().map(str::to_owned).collect()
                            }
                            ScriptArgs::List(list) => list.clone(),
                        },
                    },
                },
            })
            .collect(),
    }
}

/// The webhook a [`WebhookConfig`] stands for, checked like any other.
pub fn webhook(config: &WebhookConfig) -> Result<Webhook, TreeError> {
    let (mut hooks, _) = into_hooks(&Integrations {
        webhooks: vec![config.clone()],
        scripts: Vec::new(),
    })?;
    hooks
        .pop()
        .ok_or_else(|| TreeError("the webhook is missing".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Integrations {
        Integrations {
            webhooks: vec![WebhookConfig {
                name: "Notify".to_owned(),
                on: vec!["DownloadFileComplete".to_owned(), "WantAdded".to_owned()],
                url: "https://example.org/hook".to_owned(),
                headers: vec![HeaderPair {
                    name: "Authorization".to_owned(),
                    value: "Bearer x".to_owned(),
                }],
                ignore_certificate_errors: true,
                timeout_ms: 1500,
                attempts: 3,
            }],
            scripts: vec![
                HookScript {
                    name: "shell".to_owned(),
                    on: vec!["Any".to_owned()],
                    run: HookRun::Command {
                        command: "echo hi".to_owned(),
                    },
                },
                HookScript {
                    name: "prog".to_owned(),
                    on: vec!["UploadFileComplete".to_owned()],
                    run: HookRun::Executable {
                        executable: "/bin/true".to_owned(),
                        args: vec!["a b".to_owned(), "c".to_owned()],
                    },
                },
            ],
        }
    }

    #[test]
    fn integrations_survive_the_trip_through_slskds_tree() {
        let original = sample();
        let tree = to_tree(&original);
        let mut back = from_tree(&tree).unwrap();
        // Names come back in the tree's order.
        back.scripts.sort_by(|a, b| b.name.cmp(&a.name));
        let mut expected = original;
        expected.scripts.sort_by(|a, b| b.name.cmp(&a.name));
        assert_eq!(back, expected);
    }

    #[test]
    fn the_tree_uses_slskds_layout() {
        let tree = to_tree(&sample());
        let hook = &tree["webhooks"]["Notify"];
        assert_eq!(hook["call"]["url"], "https://example.org/hook");
        assert_eq!(hook["call"]["headers"][0]["name"], "Authorization");
        assert_eq!(hook["timeout"], 1500);
        assert_eq!(hook["retry"]["attempts"], 3);
        assert_eq!(tree["scripts"]["prog"]["run"]["arglist"][0], "a b");
        assert_eq!(tree["scripts"]["shell"]["run"]["command"], "echo hi");
    }

    #[test]
    fn the_rules_are_the_daemons() {
        let mut bad_url = sample();
        bad_url.webhooks[0].url = "example.org".to_owned();
        assert!(into_hooks(&bad_url).is_err());
        let mut short = sample();
        short.webhooks[0].timeout_ms = 499;
        assert!(into_hooks(&short).is_err());
        let mut both = sample();
        both.scripts[0].run = HookRun::Executable {
            executable: String::new(),
            args: Vec::new(),
        };
        assert!(into_hooks(&both).is_err());
        let mut unknown = sample();
        unknown.scripts[0].on = vec!["Nope".to_owned()];
        assert!(into_hooks(&unknown).is_err());
        let mut twice = sample();
        twice.webhooks.push(twice.webhooks[0].clone());
        assert!(into_hooks(&twice).is_err());
        let (hooks, scripts) = into_hooks(&sample()).unwrap();
        assert_eq!(hooks[0].on, vec!["downloadfilecomplete", "wantadded"]);
        assert_eq!(scripts.len(), 2);
    }
}
