// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Country lookup for the geo-block, from a DB-IP Lite (or any MaxMind-format) country database.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Finds the country of an address.
pub trait CountryLookup: Send + Sync {
    /// The two-letter ISO code, or none when the address is not in the database (private
    /// ranges, for one).
    fn country(&self, ip: IpAddr) -> Option<String>;
}

/// A country database that could not be opened.
#[derive(Debug, thiserror::Error)]
#[error("cannot read the country database {}: {source}", path.display())]
pub struct GeoError {
    path: PathBuf,
    source: maxminddb::MaxMindDbError,
}

/// A MaxMind-format database read into memory. DB-IP Lite country files are about 4 MB.
pub struct MmdbCountries {
    reader: maxminddb::Reader<Vec<u8>>,
}

impl std::fmt::Debug for MmdbCountries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MmdbCountries")
            .field("database_type", &self.reader.metadata().database_type)
            .finish()
    }
}

impl MmdbCountries {
    pub fn open(path: &Path) -> Result<Self, GeoError> {
        maxminddb::Reader::open_readfile(path)
            .map(|reader| Self { reader })
            .map_err(|source| GeoError {
                path: path.to_owned(),
                source,
            })
    }
}

impl CountryLookup for MmdbCountries {
    fn country(&self, ip: IpAddr) -> Option<String> {
        self.reader
            .lookup(ip)
            .ok()?
            .decode_path::<String>(&maxminddb::path!["country", "iso_code"])
            .ok()
            .flatten()
    }
}

/// Refuses addresses from the listed countries.
#[derive(Clone)]
pub struct GeoBlock {
    lookup: Arc<dyn CountryLookup>,
    countries: HashSet<String>,
}

impl std::fmt::Debug for GeoBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeoBlock")
            .field("countries", &self.countries)
            .finish_non_exhaustive()
    }
}

impl GeoBlock {
    /// `countries` are two-letter codes, in any case.
    pub fn new<I, S>(lookup: Arc<dyn CountryLookup>, countries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            lookup,
            countries: countries
                .into_iter()
                .map(|code| code.as_ref().trim().to_ascii_uppercase())
                .filter(|code| !code.is_empty())
                .collect(),
        }
    }

    /// Opens the database at `path` and blocks `countries`.
    pub fn open<I, S>(path: &Path, countries: I) -> Result<Self, GeoError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Ok(Self::new(Arc::new(MmdbCountries::open(path)?), countries))
    }

    /// The address comes from a blocked country. An address the database does not know is not
    /// blocked.
    #[must_use]
    pub fn blocks(&self, ip: IpAddr) -> bool {
        !self.countries.is_empty()
            && self
                .lookup
                .country(ip.to_canonical())
                .is_some_and(|code| self.countries.contains(&code.to_ascii_uppercase()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A MaxMind DB with IPv4 networks mapped to `{"country": {"iso_code": ..}}`, 24-bit records.
    pub(crate) fn build_mmdb(networks: &[(&str, &str)]) -> Vec<u8> {
        fn string(text: &str) -> Vec<u8> {
            let mut out = vec![0x40 | u8::try_from(text.len()).unwrap()];
            out.extend_from_slice(text.as_bytes());
            out
        }
        const EMPTY: u32 = u32::MAX;
        const DATA: u32 = 0x8000_0000;

        // The data section: one small map per network.
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        for (_, code) in networks {
            offsets.push(data.len());
            data.push(0xE1);
            data.extend(string("country"));
            data.push(0xE1);
            data.extend(string("iso_code"));
            data.extend(string(code));
        }

        // The search tree, one bit per level.
        let mut nodes: Vec<[u32; 2]> = vec![[EMPTY; 2]];
        for (index, (network, _)) in networks.iter().enumerate() {
            let (address, prefix) = network.split_once('/').unwrap();
            let address: u32 = address.parse::<std::net::Ipv4Addr>().unwrap().into();
            let prefix: u32 = prefix.parse().unwrap();
            let mut node = 0;
            for depth in 0..prefix {
                let bit = ((address >> (31 - depth)) & 1) as usize;
                if depth == prefix - 1 {
                    nodes[node][bit] = DATA | u32::try_from(index).unwrap();
                } else if nodes[node][bit] == EMPTY {
                    nodes.push([EMPTY; 2]);
                    nodes[node][bit] = u32::try_from(nodes.len() - 1).unwrap();
                    node = nodes.len() - 1;
                } else {
                    node = nodes[node][bit] as usize;
                }
            }
        }
        let node_count = u32::try_from(nodes.len()).unwrap();
        let record = |value: u32| -> u32 {
            if value == EMPTY {
                node_count
            } else if value & DATA != 0 {
                node_count + 16 + u32::try_from(offsets[(value & !DATA) as usize]).unwrap()
            } else {
                value
            }
        };

        let mut out = Vec::new();
        for [left, right] in &nodes {
            out.extend_from_slice(&record(*left).to_be_bytes()[1..]);
            out.extend_from_slice(&record(*right).to_be_bytes()[1..]);
        }
        out.extend_from_slice(&[0; 16]);
        out.extend(data);

        out.extend_from_slice(b"\xAB\xCD\xEFMaxMind.com");
        out.push(0xE9);
        out.extend(string("binary_format_major_version"));
        out.extend([0xA1, 2]);
        out.extend(string("binary_format_minor_version"));
        out.push(0xA0);
        out.extend(string("build_epoch"));
        out.extend([0x00, 0x02]);
        out.extend(string("database_type"));
        out.extend(string("Test-Country"));
        out.extend(string("description"));
        out.push(0xE0);
        out.extend(string("ip_version"));
        out.extend([0xA1, 4]);
        out.extend(string("languages"));
        out.extend([0x00, 0x04]);
        out.extend(string("node_count"));
        out.push(0xC4);
        out.extend_from_slice(&node_count.to_be_bytes());
        out.extend(string("record_size"));
        out.extend([0xA1, 24]);
        out
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn a_generated_database_maps_addresses_to_countries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("country.mmdb");
        std::fs::write(
            &path,
            build_mmdb(&[
                ("1.0.0.0/8", "AU"),
                ("2.16.0.0/12", "FR"),
                ("3.0.0.0/8", "DE"),
            ]),
        )
        .unwrap();
        let lookup = MmdbCountries::open(&path).unwrap();
        assert_eq!(lookup.country(ip("1.2.3.4")).as_deref(), Some("AU"));
        assert_eq!(lookup.country(ip("2.17.0.1")).as_deref(), Some("FR"));
        assert_eq!(lookup.country(ip("3.200.0.1")).as_deref(), Some("DE"));
        assert_eq!(lookup.country(ip("9.9.9.9")), None);
        assert_eq!(
            lookup.country(ip("2001:db8::1")),
            None,
            "an IPv4-only database knows no IPv6"
        );

        let block = GeoBlock::open(&path, ["au", " fr "]).unwrap();
        assert!(block.blocks(ip("1.1.1.1")) && block.blocks(ip("2.17.1.1")));
        assert!(!block.blocks(ip("3.200.0.1")) && !block.blocks(ip("9.9.9.9")));
        assert!(
            block.blocks(ip("::ffff:1.1.1.1")),
            "a mapped IPv4 address is looked up as IPv4"
        );
        assert!(
            !GeoBlock::open(&path, Vec::<String>::new())
                .unwrap()
                .blocks(ip("1.1.1.1"))
        );
    }

    #[test]
    fn a_missing_or_broken_database_is_an_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.mmdb");
        let error = MmdbCountries::open(&missing).unwrap_err();
        assert!(error.to_string().contains("nope.mmdb"));
        let junk = dir.path().join("junk.mmdb");
        std::fs::write(&junk, b"not a database").unwrap();
        assert!(MmdbCountries::open(&junk).is_err());
    }
}
