// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Ban and ignore lists for users and addresses.

use std::collections::HashSet;
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::RwLock;

use crate::store::{ListKind, Store, StoreResult};

/// One entry of an address list: an address, a CIDR block (`10.0.0.0/8`) or an octet pattern
/// (`192.168.*.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpRule {
    Block { network: u128, bits: u32, v6: bool },
    Octets([Option<u8>; 4]),
}

/// `value` is not an address, a CIDR block or an octet pattern.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not an address, CIDR block or pattern: {0}")]
pub struct BadIpRule(String);

fn bits_of(ip: IpAddr) -> (u128, bool) {
    match ip.to_canonical() {
        IpAddr::V4(v4) => (u128::from(u32::from(v4)), false),
        IpAddr::V6(v6) => (u128::from(v6), true),
    }
}

impl FromStr for IpRule {
    type Err = BadIpRule;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bad = || BadIpRule(value.to_owned());
        let value = value.trim();
        if let Some((address, prefix)) = value.split_once('/') {
            let ip: IpAddr = address.parse().map_err(|_| bad())?;
            let prefix: u32 = prefix.parse().map_err(|_| bad())?;
            let (network, v6) = bits_of(ip);
            let width = if v6 { 128 } else { 32 };
            if prefix > width {
                return Err(bad());
            }
            return Ok(Self::Block {
                network: mask(network, width, prefix),
                bits: prefix,
                v6,
            });
        }
        if value.contains('*') {
            let mut octets = [None; 4];
            let mut parts = value.split('.');
            for slot in &mut octets {
                *slot = match parts.next().ok_or_else(bad)? {
                    "*" => None,
                    part => Some(part.parse().map_err(|_| bad())?),
                };
            }
            if parts.next().is_some() {
                return Err(bad());
            }
            return Ok(Self::Octets(octets));
        }
        let ip: IpAddr = value.parse().map_err(|_| bad())?;
        let (network, v6) = bits_of(ip);
        Ok(Self::Block {
            network,
            bits: if v6 { 128 } else { 32 },
            v6,
        })
    }
}

/// Keeps the top `prefix` of `width` bits.
const fn mask(value: u128, width: u32, prefix: u32) -> u128 {
    if prefix == 0 {
        return 0;
    }
    let host = width - prefix;
    (value >> host) << host
}

impl IpRule {
    #[must_use]
    pub fn matches(&self, ip: IpAddr) -> bool {
        let (value, v6) = bits_of(ip);
        match self {
            Self::Block {
                network,
                bits,
                v6: rule_v6,
            } => *rule_v6 == v6 && mask(value, if v6 { 128 } else { 32 }, *bits) == *network,
            Self::Octets(pattern) => {
                if v6 {
                    return false;
                }
                let octets = (value as u32).to_be_bytes();
                pattern
                    .iter()
                    .zip(octets)
                    .all(|(want, got)| want.is_none_or(|want| want == got))
            }
        }
    }
}

#[derive(Debug, Default)]
struct Lists {
    banned_users: HashSet<String>,
    ignored_users: HashSet<String>,
    banned_ips: Vec<IpRule>,
    ignored_ips: Vec<IpRule>,
}

/// Who is banned from downloading from us and who is ignored.
#[derive(Debug, Default)]
pub struct NetworkFilter {
    lists: RwLock<Lists>,
}

impl NetworkFilter {
    /// Reads the four lists from the store. Address entries that do not parse are skipped.
    pub fn load(&self, store: &Store) -> StoreResult<()> {
        let users = |kind| -> StoreResult<HashSet<String>> {
            Ok(store
                .list_entries(kind)?
                .into_iter()
                .map(|entry| entry.value)
                .collect())
        };
        let ips = |kind| -> StoreResult<Vec<IpRule>> {
            Ok(store
                .list_entries(kind)?
                .into_iter()
                .filter_map(|entry| match entry.value.parse() {
                    Ok(rule) => Some(rule),
                    Err(error) => {
                        tracing::warn!("ignoring a list entry: {error}");
                        None
                    }
                })
                .collect())
        };
        let lists = Lists {
            banned_users: users(ListKind::BannedUsers)?,
            ignored_users: users(ListKind::IgnoredUsers)?,
            banned_ips: ips(ListKind::BannedIps)?,
            ignored_ips: ips(ListKind::IgnoredIps)?,
        };
        *self
            .lists
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lists;
        Ok(())
    }

    fn lists(&self) -> std::sync::RwLockReadGuard<'_, Lists> {
        self.lists
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The user or their address is banned.
    #[must_use]
    pub fn is_banned(&self, user: &str, ip: Option<IpAddr>) -> bool {
        let lists = self.lists();
        lists.banned_users.contains(user)
            || ip.is_some_and(|ip| lists.banned_ips.iter().any(|rule| rule.matches(ip)))
    }

    /// The user or their address is ignored.
    #[must_use]
    pub fn is_ignored(&self, user: &str, ip: Option<IpAddr>) -> bool {
        let lists = self.lists();
        lists.ignored_users.contains(user)
            || ip.is_some_and(|ip| lists.ignored_ips.iter().any(|rule| rule.matches(ip)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn rules_match_addresses_blocks_and_patterns() {
        let exact: IpRule = "203.0.113.9".parse().unwrap();
        assert!(exact.matches(ip("203.0.113.9")) && !exact.matches(ip("203.0.113.10")));
        let block: IpRule = "10.4.0.0/14".parse().unwrap();
        assert!(block.matches(ip("10.7.255.1")) && !block.matches(ip("10.8.0.1")));
        let everything: IpRule = "0.0.0.0/0".parse().unwrap();
        assert!(everything.matches(ip("8.8.8.8")) && !everything.matches(ip("::1")));
        let pattern: IpRule = "192.168.*.7".parse().unwrap();
        assert!(pattern.matches(ip("192.168.44.7")) && !pattern.matches(ip("192.168.44.8")));
        let v6: IpRule = "2001:db8::/32".parse().unwrap();
        assert!(v6.matches(ip("2001:db8:1::5")) && !v6.matches(ip("2001:db9::1")));
        // An IPv4 peer arriving over a dual-stack socket is still an IPv4 peer.
        assert!(block.matches(ip("::ffff:10.5.0.1")));
        for bad in [
            "",
            "banana",
            "10.0.0.0/33",
            "1.2.*",
            "1.2.3.4.*",
            "300.*.*.*",
            "::/129",
        ] {
            assert!(bad.parse::<IpRule>().is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn lists_come_from_the_store() {
        let store = Store::open_in_memory().unwrap();
        store
            .add_list_entry(ListKind::BannedUsers, "leech", "", 1)
            .unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "198.51.100.0/24", "", 1)
            .unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "not an ip", "", 2)
            .unwrap();
        store
            .add_list_entry(ListKind::IgnoredUsers, "spammer", "", 1)
            .unwrap();
        store
            .add_list_entry(ListKind::IgnoredIps, "10.*.*.*", "", 1)
            .unwrap();
        let filter = NetworkFilter::default();
        assert!(!filter.is_banned("leech", None));
        filter.load(&store).unwrap();
        assert!(filter.is_banned("leech", None));
        assert!(filter.is_banned("fine", Some(ip("198.51.100.77"))));
        assert!(!filter.is_banned("fine", Some(ip("198.51.101.1"))));
        assert!(filter.is_ignored("spammer", None) && filter.is_ignored("x", Some(ip("10.1.2.3"))));
        assert!(!filter.is_ignored("leech", None));
    }
}
