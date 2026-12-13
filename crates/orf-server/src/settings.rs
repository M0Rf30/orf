// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The daemon's own settings: where it listens, who may talk to it, what it calls when
//! something happens. They come from slskd's `web`, `integration` and `metrics` sections (in
//! `slskd.yml`, or in `[daemon]` of `orf.toml`, which takes the same keys), then from the
//! `SLSKD_*` variables slskd reads.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;

use ipnet::IpNet;
use orf_api::v1::Role;
use serde_json::Value;

mod relay;
pub use relay::{RelayAgent, RelayController, RelayMode, RelaySettings};

/// Why the settings were refused.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SettingsError(pub String);

fn bad<T>(message: impl Into<String>) -> Result<T, SettingsError> {
    Err(SettingsError(message.into()))
}

/// An API key (`web.authentication.api_keys`, or `SLSKD_API_KEY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub name: String,
    pub key: String,
    pub role: Role,
    /// Where the key may be used from; everywhere by default.
    pub cidrs: Vec<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSettings {
    /// Whether anyone may use the API without credentials.
    pub disabled: bool,
    pub username: String,
    pub password: String,
    /// Whether the password was made up at startup, not configured.
    pub generated_password: bool,
    pub jwt_key: String,
    pub jwt_ttl_ms: u64,
    pub api_keys: Vec<ApiKey>,
    /// Failed logins from one address before it is locked out.
    pub max_failed_logins: u32,
    /// How long a lockout lasts.
    pub lockout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Https {
    pub port: u16,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
    /// Redirect plain HTTP to HTTPS.
    pub force: bool,
}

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
    pub on: Vec<String>,
    pub run: ScriptRun,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsSettings {
    pub enabled: bool,
    pub url: String,
    pub auth_disabled: bool,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSettings {
    pub instance_name: String,
    pub http_port: u16,
    pub http_ip: Option<IpAddr>,
    pub https: Option<Https>,
    /// Always starts with `/`, never ends with one (empty for the root).
    pub url_base: String,
    pub auth: AuthSettings,
    pub cors_allowed_origins: Vec<String>,
    /// Reverse proxies whose `X-Forwarded-For` and `X-Forwarded-Proto` are believed; none by
    /// default, so the address of the TCP peer is the client's.
    pub trusted_proxies: Vec<IpNet>,
    pub metrics: MetricsSettings,
    pub webhooks: Vec<Webhook>,
    pub scripts: Vec<Script>,
    pub relay: RelaySettings,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            instance_name: "default".to_owned(),
            http_port: 5030,
            http_ip: None,
            https: None,
            url_base: String::new(),
            auth: AuthSettings {
                disabled: false,
                username: "orf".to_owned(),
                password: String::new(),
                generated_password: false,
                jwt_key: String::new(),
                jwt_ttl_ms: 604_800_000,
                api_keys: Vec::new(),
                max_failed_logins: 5,
                lockout_secs: 900,
            },
            cors_allowed_origins: Vec::new(),
            trusted_proxies: Vec::new(),
            metrics: MetricsSettings {
                enabled: false,
                url: "/metrics".to_owned(),
                auth_disabled: false,
                username: "orf".to_owned(),
                password: String::new(),
            },
            webhooks: Vec::new(),
            scripts: Vec::new(),
            relay: RelaySettings::default(),
        }
    }
}

/// A key's spelling does not matter in slskd's settings: case, `_` and `-` are ignored.
fn normalize(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let key: String = key
                        .chars()
                        .filter(|c| !matches!(c, '_' | '-'))
                        .flat_map(char::to_lowercase)
                        .collect();
                    (key, normalize(value))
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(normalize).collect()),
        other => other,
    }
}

fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut node = root;
    for key in path {
        node = node.get(*key)?;
    }
    (!node.is_null()).then_some(node)
}

fn text(root: &Value, path: &[&str]) -> Option<String> {
    match at(root, path)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn number(root: &Value, path: &[&str]) -> Result<Option<u64>, SettingsError> {
    match at(root, path) {
        None => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| SettingsError(format!("{} must be a positive number", path.join(".")))),
        Some(Value::String(text)) => text
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| SettingsError(format!("{} must be a number", path.join(".")))),
        Some(_) => bad(format!("{} must be a number", path.join("."))),
    }
}

fn flag(root: &Value, path: &[&str]) -> Result<Option<bool>, SettingsError> {
    match at(root, path) {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" | "" => Ok(Some(false)),
            _ => bad(format!("{} must be true or false", path.join("."))),
        },
        Some(_) => bad(format!("{} must be true or false", path.join("."))),
    }
}

fn port(root: &Value, path: &[&str]) -> Result<Option<u16>, SettingsError> {
    match number(root, path)? {
        None => Ok(None),
        Some(port) => u16::try_from(port)
            .ok()
            .filter(|port| *port > 0)
            .map(Some)
            .ok_or_else(|| SettingsError(format!("{} must be 1-65535", path.join(".")))),
    }
}

fn strings(root: &Value, path: &[&str]) -> Vec<String> {
    match at(root, path) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads `ADDRESS` or `ADDRESS/BITS`.
fn parse_cidr(text: &str) -> Result<IpNet, SettingsError> {
    let text = text.trim();
    if text.to_ascii_lowercase().starts_with("::ffff") {
        return bad(format!(
            "API key CIDR {text} is invalid: IPv4 mapped IPv6 addresses are not allowed"
        ));
    }
    if let Ok(net) = text.parse::<IpNet>() {
        return Ok(net);
    }
    text.parse::<IpAddr>()
        .map(IpNet::from)
        .map_err(|_| SettingsError(format!("API key CIDR {text} is invalid")))
}

fn parse_role(text: &str) -> Result<Role, SettingsError> {
    match text.trim().to_ascii_lowercase().as_str() {
        "readonly" => Ok(Role::ReadOnly),
        "readwrite" => Ok(Role::ReadWrite),
        "administrator" => Ok(Role::Administrator),
        other => bad(format!(
            "API key role '{other}' must be readonly, readwrite or administrator"
        )),
    }
}

fn check_key(key: &str) -> Result<(), SettingsError> {
    if (16..=255).contains(&key.len()) {
        Ok(())
    } else {
        bad("API key must be between 16 and 255 characters")
    }
}

/// `SLSKD_API_KEY` and `api_key`: `KEY` or `KEY;role=ROLE;cidr=CIDR[,CIDR…]` in any order.
fn parse_api_key_line(line: &str) -> Result<ApiKey, SettingsError> {
    let mut key = None;
    let mut role = Role::ReadOnly;
    let mut cidrs = Vec::new();
    for part in line.split(';').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        if lower.starts_with("role=") {
            role = parse_role(part.split_once('=').map_or("", |(_, role)| role))?;
        } else if lower.starts_with("cidr=") {
            for cidr in part
                .split_once('=')
                .map_or("", |(_, cidrs)| cidrs)
                .split(',')
            {
                cidrs.push(parse_cidr(cidr)?);
            }
        } else {
            check_key(part)?;
            if key.replace(part.to_owned()).is_some() {
                return bad("the API key has more than one value");
            }
        }
    }
    let key = key.ok_or_else(|| SettingsError("the API key has no value".to_owned()))?;
    if cidrs.is_empty() {
        cidrs = everywhere();
    }
    Ok(ApiKey {
        name: "primary".to_owned(),
        key,
        role,
        cidrs,
    })
}

fn everywhere() -> Vec<IpNet> {
    ["0.0.0.0/0", "::/0"]
        .iter()
        .filter_map(|net| net.parse().ok())
        .collect()
}

fn random_base62(bytes: usize) -> String {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut buffer = vec![0_u8; bytes];
    // Without a system source of randomness there is nothing safe to fall back on.
    if getrandom::fill(&mut buffer).is_err() {
        buffer = uuid::Uuid::new_v4().into_bytes().repeat(bytes.div_ceil(16));
    }
    buffer
        .iter()
        .map(|byte| {
            char::from(
                ALPHABET
                    .get(usize::from(*byte) % 62)
                    .copied()
                    .unwrap_or(b'0'),
            )
        })
        .collect()
}

impl ServerSettings {
    /// The settings of one source, over what is there already. `tree` has slskd's layout:
    /// `web`, `integration`, `metrics`, `instance_name`.
    pub fn apply(&mut self, tree: Value) -> Result<(), SettingsError> {
        let tree = normalize(tree);
        if let Some(name) = text(&tree, &["instancename"]) {
            self.instance_name = name;
        }
        if let Some(value) = port(&tree, &["web", "port"])? {
            self.http_port = value;
        }
        if let Some(ip) = text(&tree, &["web", "ipaddress"]) {
            // slskd takes a comma separated list; the first address is the one used.
            let first = ip.split(',').next().unwrap_or_default().trim();
            self.http_ip = Some(first.parse().map_err(|_| {
                SettingsError(format!("web.ip_address '{first}' is not an address"))
            })?);
        }
        if let Some(base) = text(&tree, &["web", "urlbase"]) {
            self.url_base = normalize_url_base(&base);
        }
        self.apply_https(&tree)?;
        self.apply_auth(&tree)?;
        let origins = strings(&tree, &["web", "cors", "allowedorigins"]);
        if !origins.is_empty() {
            self.cors_allowed_origins = origins;
        }
        let proxies = strings(&tree, &["web", "trustedproxies"]);
        if !proxies.is_empty() {
            self.trusted_proxies = proxies
                .iter()
                .map(|net| {
                    parse_cidr(net).map_err(|_| {
                        SettingsError(format!("web.trusted_proxies entry {net} is invalid"))
                    })
                })
                .collect::<Result<_, _>>()?;
        }
        self.apply_metrics(&tree)?;
        self.relay.apply(&tree)?;
        self.apply_integrations(&tree)
    }

    fn apply_https(&mut self, tree: &Value) -> Result<(), SettingsError> {
        let disabled = flag(tree, &["web", "https", "disabled"])?;
        let wanted = port(tree, &["web", "https", "port"])?;
        let cert = text(tree, &["web", "https", "certificate", "cert"])
            .or_else(|| text(tree, &["web", "https", "cert"]));
        let key = text(tree, &["web", "https", "certificate", "key"])
            .or_else(|| text(tree, &["web", "https", "key"]));
        let force = flag(tree, &["web", "https", "force"])?;
        if disabled == Some(true) {
            self.https = None;
            return Ok(());
        }
        if wanted.is_none() && cert.is_none() && key.is_none() && force.is_none() {
            return Ok(());
        }
        let current = self.https.clone().unwrap_or(Https {
            port: 5031,
            cert: None,
            key: None,
            force: false,
        });
        self.https = Some(Https {
            port: wanted.unwrap_or(current.port),
            cert: cert.map(PathBuf::from).or(current.cert),
            key: key.map(PathBuf::from).or(current.key),
            force: force.unwrap_or(current.force),
        });
        Ok(())
    }

    fn apply_auth(&mut self, tree: &Value) -> Result<(), SettingsError> {
        let auth = &mut self.auth;
        let base = ["web", "authentication"];
        let key = |leaf: &'static [&'static str]| -> Vec<&str> {
            base.iter().chain(leaf.iter()).copied().collect()
        };
        if let Some(disabled) = flag(tree, &key(&["disabled"]))? {
            auth.disabled = disabled;
        }
        if let Some(name) = text(tree, &key(&["username"])) {
            auth.username = name;
        }
        if let Some(password) = text(tree, &key(&["password"])) {
            auth.password = password;
            auth.generated_password = false;
        }
        if let Some(secret) = text(tree, &key(&["jwt", "key"])) {
            if !(32..=255).contains(&secret.len()) {
                return bad("web.authentication.jwt.key must be between 32 and 255 characters");
            }
            auth.jwt_key = secret;
        }
        if let Some(ttl) = number(tree, &key(&["jwt", "ttl"]))? {
            if ttl < 3_600_000 {
                return bad("web.authentication.jwt.ttl must be at least 3600000 (one hour)");
            }
            auth.jwt_ttl_ms = ttl;
        }
        if let Some(line) = text(tree, &key(&["apikey"])) {
            auth.api_keys.retain(|existing| existing.name != "primary");
            auth.api_keys.push(parse_api_key_line(&line)?);
        }
        if let Some(Value::Object(keys)) = at(tree, &key(&["apikeys"])) {
            for (name, entry) in keys {
                let value = text(entry, &["key"])
                    .ok_or_else(|| SettingsError(format!("API key '{name}' has no key")))?;
                check_key(&value)?;
                let role = match text(entry, &["role"]) {
                    Some(role) => parse_role(&role)?,
                    None => Role::ReadOnly,
                };
                let cidrs = match text(entry, &["cidr"]) {
                    Some(list) => list
                        .split(',')
                        .map(parse_cidr)
                        .collect::<Result<Vec<_>, _>>()?,
                    None => everywhere(),
                };
                auth.api_keys.retain(|existing| existing.name != *name);
                auth.api_keys.push(ApiKey {
                    name: name.clone(),
                    key: value,
                    role,
                    cidrs,
                });
            }
        }
        if let Some(max) = number(tree, &key(&["maxfailedlogins"]))? {
            auth.max_failed_logins = u32::try_from(max).unwrap_or(u32::MAX);
        }
        if let Some(secs) = number(tree, &key(&["lockoutseconds"]))? {
            auth.lockout_secs = secs;
        }
        Ok(())
    }

    fn apply_metrics(&mut self, tree: &Value) -> Result<(), SettingsError> {
        let metrics = &mut self.metrics;
        if let Some(enabled) = flag(tree, &["metrics", "enabled"])? {
            metrics.enabled = enabled;
        }
        if let Some(url) = text(tree, &["metrics", "url"]) {
            metrics.url = if url.starts_with('/') {
                url
            } else {
                format!("/{url}")
            };
        }
        if let Some(disabled) = flag(tree, &["metrics", "authentication", "disabled"])? {
            metrics.auth_disabled = disabled;
        }
        if let Some(name) = text(tree, &["metrics", "authentication", "username"]) {
            metrics.username = name;
        }
        if let Some(password) = text(tree, &["metrics", "authentication", "password"]) {
            metrics.password = password;
        }
        Ok(())
    }

    fn apply_integrations(&mut self, tree: &Value) -> Result<(), SettingsError> {
        if let Some(Value::Object(hooks)) = at(tree, &["integration", "webhooks"]) {
            for (name, hook) in hooks {
                let on = event_types(hook)?;
                let url = text(hook, &["call", "url"])
                    .filter(|url| !url.trim().is_empty())
                    .ok_or_else(|| SettingsError(format!("webhook '{name}' has no call.url")))?;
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
                let attempts = number(hook, &["retry", "attempts"])?.unwrap_or(1).max(1);
                self.webhooks.retain(|existing| existing.name != *name);
                self.webhooks.push(Webhook {
                    name: name.clone(),
                    on,
                    url,
                    headers,
                    ignore_certificate_errors: flag(hook, &["call", "ignorecertificateerrors"])?
                        .unwrap_or(false),
                    timeout_ms,
                    attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                });
            }
        }
        if let Some(Value::Object(scripts)) = at(tree, &["integration", "scripts"]) {
            for (name, script) in scripts {
                let on = event_types(script)?;
                let command = text(script, &["run", "command"]).filter(|c| !c.trim().is_empty());
                let executable =
                    text(script, &["run", "executable"]).filter(|c| !c.trim().is_empty());
                let line = text(script, &["run", "args"]).filter(|c| !c.trim().is_empty());
                let list = at(script, &["run", "arglist"])
                    .or_else(|| at(script, &["run", "argslist"]))
                    .map(|_| {
                        let mut path = ["run", "arglist"];
                        if at(script, &path).is_none() {
                            path = ["run", "argslist"];
                        }
                        strings(script, &path)
                    });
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
                self.scripts.retain(|existing| existing.name != *name);
                self.scripts.push(Script {
                    name: name.clone(),
                    on,
                    run,
                });
            }
        }
        Ok(())
    }

    /// The `SLSKD_*` variables slskd reads for these settings.
    pub fn apply_env(&mut self, env: &dyn Fn(&str) -> Option<String>) -> Result<(), SettingsError> {
        let mut web = serde_json::Map::new();
        let set = |tree: &mut serde_json::Map<String, Value>, path: &[&str], name: &str| {
            if let Some(value) = env(name).filter(|value| !value.is_empty()) {
                let mut node = tree;
                for key in path.iter().take(path.len().saturating_sub(1)) {
                    node = match node
                        .entry((*key).to_owned())
                        .or_insert_with(|| Value::Object(serde_json::Map::new()))
                    {
                        Value::Object(map) => map,
                        _ => return,
                    };
                }
                if let Some(leaf) = path.last() {
                    node.insert((*leaf).to_owned(), Value::String(value));
                }
            }
        };
        let mut metrics = serde_json::Map::new();
        let mut root = serde_json::Map::new();
        set(&mut web, &["port"], "SLSKD_HTTP_PORT");
        set(&mut web, &["ip_address"], "SLSKD_HTTP_IP_ADDRESS");
        set(&mut web, &["url_base"], "SLSKD_URL_BASE");
        set(&mut web, &["https", "port"], "SLSKD_HTTPS_PORT");
        set(&mut web, &["https", "disabled"], "SLSKD_NO_HTTPS");
        set(&mut web, &["https", "force"], "SLSKD_HTTPS_FORCE");
        set(&mut web, &["https", "cert"], "SLSKD_HTTPS_CERT");
        set(&mut web, &["https", "key"], "SLSKD_HTTPS_KEY");
        set(&mut web, &["authentication", "disabled"], "SLSKD_NO_AUTH");
        set(&mut web, &["authentication", "username"], "SLSKD_USERNAME");
        set(&mut web, &["authentication", "password"], "SLSKD_PASSWORD");
        set(&mut web, &["authentication", "jwt", "key"], "SLSKD_JWT_KEY");
        set(&mut web, &["authentication", "jwt", "ttl"], "SLSKD_JWT_TTL");
        set(&mut web, &["authentication", "api_key"], "SLSKD_API_KEY");
        set(
            &mut web,
            &["cors", "allowed_origins"],
            "SLSKD_CORS_ALLOWED_ORIGINS",
        );
        set(&mut web, &["trusted_proxies"], "SLSKD_TRUSTED_PROXIES");
        set(&mut metrics, &["enabled"], "SLSKD_METRICS");
        set(&mut metrics, &["url"], "SLSKD_METRICS_URL");
        set(
            &mut metrics,
            &["authentication", "disabled"],
            "SLSKD_METRICS_NO_AUTH",
        );
        set(
            &mut metrics,
            &["authentication", "username"],
            "SLSKD_METRICS_USERNAME",
        );
        set(
            &mut metrics,
            &["authentication", "password"],
            "SLSKD_METRICS_PASSWORD",
        );
        set(&mut root, &["instance_name"], "SLSKD_INSTANCE_NAME");
        let mut relay = serde_json::Map::new();
        set(&mut relay, &["enabled"], "SLSKD_RELAY");
        set(&mut relay, &["mode"], "SLSKD_RELAY_MODE");
        for (key, name) in [
            ("address", "SLSKD_RELAY_CONTROLLER_ADDRESS"),
            (
                "ignore_certificate_errors",
                "SLSKD_RELAY_CONTROLLER_IGNORE_CERTIFICATE_ERRORS",
            ),
            ("api_key", "SLSKD_RELAY_CONTROLLER_API_KEY"),
            ("secret", "SLSKD_RELAY_CONTROLLER_SECRET"),
            ("downloads", "SLSKD_RELAY_CONTROLLER_DOWNLOADS"),
        ] {
            set(&mut relay, &["controller", key], name);
        }
        root.insert("relay".to_owned(), Value::Object(relay));
        root.insert("web".to_owned(), Value::Object(web));
        root.insert("metrics".to_owned(), Value::Object(metrics));
        self.apply(Value::Object(root))
    }

    /// Fills what is still missing: a signing key, and a password nobody chose.
    pub fn finish(&mut self) {
        if self.auth.jwt_key.is_empty() {
            self.auth.jwt_key = random_base62(48);
        }
        if self.auth.password.is_empty() && !self.auth.disabled {
            self.auth.password = random_base62(16);
            self.auth.generated_password = true;
        }
        if self.metrics.password.is_empty() {
            self.metrics.password = random_base62(16);
        }
    }

    /// The URL base to serve under: empty for the root.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.url_base
    }

    /// The keys by name, for the options endpoint.
    #[must_use]
    pub fn api_key_roles(&self) -> BTreeMap<&str, Role> {
        self.auth
            .api_keys
            .iter()
            .map(|key| (key.name.as_str(), key.role))
            .collect()
    }
}

/// The names slskd gives its events, lowercased.
pub const EVENT_TYPES: &[&str] = &[
    "any",
    "downloadfilecomplete",
    "downloaddirectorycomplete",
    "uploadfilecomplete",
    "privatemessagereceived",
    "roommessagereceived",
    "soulseekclientconnected",
    "soulseekclientdisconnected",
    "noop",
];

fn event_types(node: &Value) -> Result<Vec<String>, SettingsError> {
    let mut out = Vec::new();
    for name in strings(node, &["on"]) {
        let lower = name.to_ascii_lowercase();
        if !EVENT_TYPES.contains(&lower.as_str()) {
            return bad(format!("unknown event type '{name}'"));
        }
        out.push(lower);
    }
    Ok(out)
}

fn normalize_url_base(base: &str) -> String {
    let trimmed = base.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("/{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        yaml_serde::from_str(text).unwrap()
    }

    #[test]
    fn slskds_web_section_is_read_whatever_the_spelling_of_its_keys() {
        let mut settings = ServerSettings::default();
        settings
            .apply(yaml(
                "web:\n  port: 6000\n  url_base: /slskd/\n  authentication:\n    username: bob\n    password: secret\n    api_keys:\n      soularr:\n        key: 0123456789abcdef\n        role: readwrite\n        cidr: 10.0.0.0/8,192.168.1.5\n",
            ))
            .unwrap();
        assert_eq!(settings.http_port, 6000);
        assert_eq!(settings.url_base, "/slskd");
        assert_eq!(settings.auth.username, "bob");
        let key = &settings.auth.api_keys[0];
        assert_eq!(key.name, "soularr");
        assert_eq!(key.role, Role::ReadWrite);
        assert_eq!(key.cidrs.len(), 2);
        assert!(key.cidrs[1].contains(&"192.168.1.5".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn spaces_around_the_parts_of_an_api_key_line_do_not_replace_the_key() {
        let key = parse_api_key_line("0123456789abcdefghij; role=administrator ; cidr=10.0.0.0/8")
            .unwrap();
        assert_eq!(key.key, "0123456789abcdefghij");
        assert_eq!(key.role, Role::Administrator);
        assert!(parse_api_key_line("0123456789abcdefghij;abcdefghijklmnopqrst").is_err());
    }

    #[test]
    fn trusted_proxies_are_none_unless_configured() {
        let mut settings = ServerSettings::default();
        assert!(settings.trusted_proxies.is_empty());
        settings
            .apply(yaml("web:\n  trusted_proxies: 10.0.0.0/8, 192.168.1.5\n"))
            .unwrap();
        assert_eq!(settings.trusted_proxies.len(), 2);
        assert!(
            settings
                .apply(yaml("web:\n  trusted_proxies: not-an-address\n"))
                .is_err()
        );
    }

    #[test]
    fn the_env_api_key_takes_a_role_and_cidrs() {
        let mut settings = ServerSettings::default();
        let env = |name: &str| match name {
            "SLSKD_API_KEY" => {
                Some("0123456789abcdefghij;role=administrator;cidr=127.0.0.1/32".to_owned())
            }
            "SLSKD_NO_AUTH" => Some("false".to_owned()),
            _ => None,
        };
        settings.apply_env(&env).unwrap();
        let key = &settings.auth.api_keys[0];
        assert_eq!(key.key, "0123456789abcdefghij");
        assert_eq!(key.role, Role::Administrator);
        assert_eq!(key.cidrs, vec!["127.0.0.1/32".parse::<IpNet>().unwrap()]);
    }

    #[test]
    fn a_short_api_key_is_refused() {
        let mut settings = ServerSettings::default();
        let err = settings
            .apply(yaml("web:\n  authentication:\n    api_key: short\n"))
            .unwrap_err();
        assert!(err.0.contains("16 and 255"), "{err}");
    }

    #[test]
    fn a_script_needs_exactly_one_way_to_run() {
        let mut settings = ServerSettings::default();
        let err = settings
            .apply(yaml(
                "integration:\n  scripts:\n    s:\n      on: [downloadfilecomplete]\n      run:\n        command: a\n        executable: b\n",
            ))
            .unwrap_err();
        assert!(err.0.contains("exactly one"), "{err}");
    }

    #[test]
    fn webhooks_and_event_types_are_read() {
        let mut settings = ServerSettings::default();
        settings
            .apply(yaml(
                "integration:\n  webhooks:\n    hook:\n      on: [DownloadFileComplete]\n      call:\n        url: http://example.org/x\n        headers:\n          - name: X-A\n            value: b\n      retry:\n        attempts: 3\n",
            ))
            .unwrap();
        let hook = &settings.webhooks[0];
        assert_eq!(hook.on, vec!["downloadfilecomplete"]);
        assert_eq!(hook.headers, vec![("X-A".to_owned(), "b".to_owned())]);
        assert_eq!(hook.attempts, 3);
        assert!(
            settings
                .apply(yaml("integration:\n  webhooks:\n    h:\n      on: [Nope]\n      call:\n        url: http://a\n"))
                .is_err()
        );
    }

    #[test]
    fn unset_credentials_are_generated_not_defaulted() {
        let mut settings = ServerSettings::default();
        settings.finish();
        assert!(settings.auth.generated_password);
        assert_eq!(settings.auth.password.len(), 16);
        assert!(settings.auth.jwt_key.len() >= 32);
    }
}
