// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's `relay` section: whether the daemon is a controller (it serves the agents' files),
//! an agent (it serves its own to a controller), and who the agents are.

use ipnet::IpNet;
use serde_json::Value;

use super::{SettingsError, at, bad, everywhere, flag, parse_cidr, strings, text};

/// What the daemon does in a relay (`relay.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RelayMode {
    /// Takes the agents' shares and files, and serves them to the network.
    #[default]
    Controller,
    /// Gives its shares and files to a controller, and does not connect to the network.
    Agent,
    /// Both at once, for testing.
    Debug,
}

impl RelayMode {
    /// The name slskd's API gives the mode.
    #[must_use]
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Controller => "Controller",
            Self::Agent => "Agent",
            Self::Debug => "Debug",
        }
    }

    /// Whether the daemon takes agents.
    #[must_use]
    pub fn controls(self) -> bool {
        matches!(self, Self::Controller | Self::Debug)
    }

    /// Whether the daemon connects to a controller.
    #[must_use]
    pub fn is_agent(self) -> bool {
        matches!(self, Self::Agent | Self::Debug)
    }
}

/// The controller an agent connects to (`relay.controller`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelayController {
    pub address: String,
    pub ignore_certificate_errors: bool,
    pub api_key: String,
    pub secret: String,
    /// Whether the agent takes the controller's completed downloads.
    pub downloads: bool,
}

/// An agent a controller accepts (`relay.agents.<name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayAgent {
    pub instance_name: String,
    pub secret: String,
    /// Where the agent may connect from; everywhere by default.
    pub cidrs: Vec<IpNet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelaySettings {
    pub enabled: bool,
    pub mode: RelayMode,
    pub controller: RelayController,
    pub agents: Vec<RelayAgent>,
}

fn length(name: &str, value: &str, min: usize, max: usize) -> Result<(), SettingsError> {
    let count = value.chars().count();
    if value.trim().is_empty() {
        return bad(format!("{name} is required"));
    }
    if count < min || count > max {
        return bad(format!("{name} must be {min}-{max} characters"));
    }
    Ok(())
}

impl RelaySettings {
    /// Reads the `relay` section of `tree` (its keys already normalised) over what is here.
    pub(super) fn apply(&mut self, tree: &Value) -> Result<(), SettingsError> {
        if let Some(enabled) = flag(tree, &["relay", "enabled"])? {
            self.enabled = enabled;
        }
        if let Some(mode) = text(tree, &["relay", "mode"]) {
            self.mode = match mode.trim().to_ascii_lowercase().as_str() {
                "controller" => RelayMode::Controller,
                "agent" => RelayMode::Agent,
                "debug" => RelayMode::Debug,
                other => {
                    return bad(format!(
                        "relay.mode '{other}' is not one of controller, agent, debug"
                    ));
                }
            };
        }
        let controller = &mut self.controller;
        if let Some(address) = text(tree, &["relay", "controller", "address"]) {
            controller.address = address.trim().to_owned();
        }
        if let Some(ignore) = flag(tree, &["relay", "controller", "ignorecertificateerrors"])? {
            controller.ignore_certificate_errors = ignore;
        }
        if let Some(key) = text(tree, &["relay", "controller", "apikey"]) {
            controller.api_key = key;
        }
        if let Some(secret) = text(tree, &["relay", "controller", "secret"]) {
            controller.secret = secret;
        }
        if let Some(downloads) = flag(tree, &["relay", "controller", "downloads"])? {
            controller.downloads = downloads;
        }
        if let Some(Value::Object(agents)) = at(tree, &["relay", "agents"]) {
            for (entry, agent) in agents {
                let instance_name = text(agent, &["instancename"]).unwrap_or_default();
                let secret = text(agent, &["secret"]).unwrap_or_default();
                let cidrs = {
                    let listed = strings(agent, &["cidr"]);
                    if listed.is_empty() {
                        everywhere()
                    } else {
                        listed
                            .iter()
                            .map(|net| {
                                parse_cidr(net).map_err(|_| {
                                    SettingsError(format!(
                                        "relay.agents.{entry}.cidr {net} is invalid"
                                    ))
                                })
                            })
                            .collect::<Result<_, _>>()?
                    }
                };
                let agent = RelayAgent {
                    instance_name,
                    secret,
                    cidrs,
                };
                // The same agent in two sources is one agent.
                match self
                    .agents
                    .iter_mut()
                    .find(|known| known.instance_name == agent.instance_name)
                {
                    Some(known) => *known = agent,
                    None => self.agents.push(agent),
                }
            }
        }
        Ok(())
    }

    /// Refuses what slskd's validation refuses. `instance_name` is the daemon's own.
    pub fn validate(&self, instance_name: &str) -> Result<(), SettingsError> {
        if !self.enabled {
            return Ok(());
        }
        if self.mode == RelayMode::Agent {
            let controller = &self.controller;
            if controller.address.is_empty() {
                return bad("relay.controller.address is required in agent mode");
            }
            match reqwest::Url::parse(&controller.address) {
                Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => {}
                _ => {
                    return bad(format!(
                        "relay.controller.address '{}' is not an http(s) URL",
                        controller.address
                    ));
                }
            }
            length("relay.controller.api_key", &controller.api_key, 16, 255)?;
            length("relay.controller.secret", &controller.secret, 16, 255)?;
            if instance_name.eq_ignore_ascii_case("local") {
                return bad(
                    "instance_name 'local' is taken by the controller's own shares: an agent needs another",
                );
            }
            return Ok(());
        }
        for (at, agent) in self.agents.iter().enumerate() {
            length("relay.agents.instance_name", &agent.instance_name, 1, 255)?;
            length(
                &format!("relay.agents.{}.secret", agent.instance_name),
                &agent.secret,
                16,
                255,
            )?;
            if agent.instance_name.eq_ignore_ascii_case("local") {
                return bad("relay.agents.instance_name 'local' is the controller's own shares");
            }
            if self
                .agents
                .iter()
                .skip(at + 1)
                .any(|other| other.instance_name == agent.instance_name)
            {
                return bad("one or more agent instance names are duplicated");
            }
        }
        Ok(())
    }

    /// The agent a controller knows by `name`.
    #[must_use]
    pub fn agent(&self, name: &str) -> Option<&RelayAgent> {
        self.agents.iter().find(|agent| agent.instance_name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ServerSettings;
    use super::*;

    fn read(text: &str) -> Result<ServerSettings, SettingsError> {
        let mut settings = ServerSettings::default();
        settings.apply(yaml_serde::from_str(text).unwrap())?;
        Ok(settings)
    }

    const AGENT: &str = "
relay:
  enabled: true
  mode: Agent
  controller:
    address: https://controller.lan:5030
    ignore_certificate_errors: true
    api_key: 0123456789abcdef
    secret: fedcba9876543210
    downloads: true
instance_name: attic
";

    #[test]
    fn an_agents_section_is_read_whatever_the_spelling() {
        let settings = read(AGENT).unwrap();
        let relay = &settings.relay;
        assert!(relay.enabled && relay.mode.is_agent() && !relay.mode.controls());
        assert_eq!(relay.controller.address, "https://controller.lan:5030");
        assert!(relay.controller.ignore_certificate_errors && relay.controller.downloads);
        assert_eq!(settings.instance_name, "attic");
    }

    #[test]
    fn an_agent_needs_a_controller_with_a_key_and_a_secret_of_16_characters() {
        for (find, put) in [
            ("address: https://controller.lan:5030", "address: nonsense"),
            ("api_key: 0123456789abcdef", "api_key: short"),
            ("secret: fedcba9876543210", "secret: "),
        ] {
            let error = read(&AGENT.replace(find, put))
                .and_then(|settings| settings.relay.validate(&settings.instance_name))
                .unwrap_err();
            assert!(error.0.contains("relay.controller"), "{error}");
        }
        let settings = read(&AGENT.replace("attic", "local")).unwrap();
        assert!(settings.relay.validate(&settings.instance_name).is_err());
    }

    #[test]
    fn controllers_agents_are_unique_and_may_come_from_anywhere_by_default() {
        let text = "
relay:
  enabled: true
  agents:
    one: { instance_name: attic, secret: 0123456789abcdef, cidr: '10.0.0.0/8, 192.168.1.5' }
    two: { instance_name: cellar, secret: 0123456789abcdef }
";
        let settings = read(text).unwrap();
        settings.relay.validate("default").unwrap();
        let attic = settings.relay.agent("attic").unwrap();
        assert_eq!(attic.cidrs.len(), 2);
        let cellar = settings.relay.agent("cellar").unwrap();
        assert!(
            cellar
                .cidrs
                .iter()
                .any(|net| net.contains(&"::1".parse::<std::net::IpAddr>().unwrap()))
        );

        let twice = text.replace("cellar", "attic");
        // Two entries with one name are one agent (the later wins), as two sources would be.
        assert_eq!(read(&twice).unwrap().relay.agents.len(), 1);
        let mapped = text.replace("10.0.0.0/8", "::ffff:10.0.0.1");
        assert!(read(&mapped).is_err());
        let short = text.replace("0123456789abcdef", "tiny");
        assert!(read(&short).unwrap().relay.validate("default").is_err());
    }

    #[test]
    fn the_environment_configures_an_agent() {
        let mut settings = ServerSettings::default();
        let env = |name: &str| {
            Some(
                match name {
                    "SLSKD_RELAY" => "true",
                    "SLSKD_RELAY_MODE" => "agent",
                    "SLSKD_RELAY_CONTROLLER_ADDRESS" => "http://controller:5030",
                    "SLSKD_RELAY_CONTROLLER_API_KEY" => "0123456789abcdef",
                    "SLSKD_RELAY_CONTROLLER_SECRET" => "fedcba9876543210",
                    "SLSKD_RELAY_CONTROLLER_DOWNLOADS" => "true",
                    "SLSKD_INSTANCE_NAME" => "attic",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        settings.apply_env(&env).unwrap();
        assert!(settings.relay.mode.is_agent() && settings.relay.controller.downloads);
        settings.relay.validate(&settings.instance_name).unwrap();
    }
}
