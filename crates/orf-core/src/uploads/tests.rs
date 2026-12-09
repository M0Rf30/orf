// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;

use soulseek_rs::UploadPolicy;

use super::*;
use crate::store::{ListKind, Store, UserEntry};

struct Countries(&'static [(&'static str, &'static str)]);

impl CountryLookup for Countries {
    fn country(&self, ip: IpAddr) -> Option<String> {
        let ip = ip.to_string();
        self.0
            .iter()
            .find(|(address, _)| *address == ip)
            .map(|(_, code)| (*code).to_owned())
    }
}

struct Fixture {
    store: Store,
    filter: Arc<NetworkFilter>,
    buddies: Arc<BuddyAccess>,
    ledger: Arc<UploadLedger>,
}

fn fixture() -> Fixture {
    Fixture {
        store: Store::open_in_memory().unwrap(),
        filter: Arc::new(NetworkFilter::default()),
        buddies: Arc::new(BuddyAccess::new(Some("me"))),
        ledger: Arc::new(UploadLedger::new()),
    }
}

impl Fixture {
    fn policy(&self, settings: UploadSettings) -> StandardUploadPolicy {
        StandardUploadPolicy::new(
            settings,
            self.filter.clone(),
            self.buddies.clone(),
            self.ledger.clone(),
        )
    }

    fn buddy(&self, user: &str, prioritized: bool) {
        self.store
            .save_user(&UserEntry {
                prioritized,
                ..UserEntry::buddy(user)
            })
            .unwrap();
        self.buddies.refresh(&self.store).unwrap();
    }
}

fn ip(s: &str) -> Option<IpAddr> {
    Some(s.parse().unwrap())
}

fn queue_up(policy: &StandardUploadPolicy, user: &str, path: &str, size: u64) {
    assert!(matches!(
        policy.decide(user, None, path, size),
        UploadDecision::Accept { .. }
    ));
}

#[test]
fn banned_users_and_addresses_are_refused_with_the_custom_message() {
    let fx = fixture();
    fx.store
        .add_list_entry(ListKind::BannedUsers, "leech", "", 1)
        .unwrap();
    fx.store
        .add_list_entry(ListKind::BannedIps, "203.0.113.0/24", "", 1)
        .unwrap();
    fx.filter.load(&fx.store).unwrap();
    let plain = fx.policy(UploadSettings::default());
    assert_eq!(
        plain.decide("leech", None, "f", 1),
        UploadDecision::Refuse(RefuseReason::Banned)
    );
    assert_eq!(
        plain.decide("innocent", ip("203.0.113.5"), "f", 1),
        UploadDecision::Refuse(RefuseReason::Banned)
    );
    assert_eq!(
        plain.decide("innocent", ip("198.51.100.5"), "f", 1),
        UploadDecision::Accept {
            priority: -500,
            group: Some("default".into())
        }
    );
    let polite = fx.policy(UploadSettings {
        ban_message: "Go away".into(),
        ..UploadSettings::default()
    });
    assert_eq!(
        polite.decide("leech", None, "f", 1),
        UploadDecision::Refuse(RefuseReason::Other("Go away".into()))
    );
}

#[test]
fn the_geoblock_refuses_listed_countries_except_buddies() {
    let fx = fixture();
    fx.buddy("pal", false);
    let block = GeoBlock::new(
        Arc::new(Countries(&[("1.1.1.1", "au"), ("2.2.2.2", "FR")])),
        ["AU"],
    );
    let settings = UploadSettings {
        geoblock: GeoBlockSettings {
            message: "Not from there".into(),
            ..GeoBlockSettings::default()
        },
        ..UploadSettings::default()
    };
    let policy = fx.policy(settings).with_geoblock(Some(block));
    assert_eq!(
        policy.decide("far", ip("1.1.1.1"), "f", 1),
        UploadDecision::Refuse(RefuseReason::Other("Not from there".into()))
    );
    assert!(matches!(
        policy.decide("near", ip("2.2.2.2"), "f", 1),
        UploadDecision::Accept { .. }
    ));
    assert!(matches!(
        policy.decide("pal", ip("1.1.1.1"), "f", 1),
        UploadDecision::Accept { .. }
    ));
    assert!(
        matches!(
            policy.decide("far", None, "f", 1),
            UploadDecision::Accept { .. }
        ),
        "no address, no verdict"
    );
}

#[test]
fn queue_limits_refuse_by_files_then_by_megabytes() {
    let fx = fixture();
    let policy = fx.policy(UploadSettings {
        queue_files: 2,
        queue_megabytes: 10,
        ..UploadSettings::default()
    });
    queue_up(&policy, "u", "one", 1);
    queue_up(&policy, "u", "two", 1);
    assert_eq!(
        policy.decide("u", None, "three", 1),
        UploadDecision::Refuse(RefuseReason::TooManyFiles)
    );
    assert!(matches!(
        policy.decide("other", None, "three", 1),
        UploadDecision::Accept { .. }
    ));
    assert!(
        matches!(
            policy.decide("u", None, "one", 1),
            UploadDecision::Accept { .. }
        ),
        "a file asked for again takes no more room"
    );
    assert_eq!(policy.ledger().usage("u").files, 2);

    let big = fixture();
    let policy = big.policy(UploadSettings {
        queue_megabytes: 10,
        ..UploadSettings::default()
    });
    queue_up(&policy, "u", "a", 6 * 1024 * 1024);
    queue_up(&policy, "u", "b", 6 * 1024 * 1024);
    assert_eq!(
        policy.decide("u", None, "c", 1),
        UploadDecision::Refuse(RefuseReason::TooManyMegabytes)
    );
}

#[test]
fn buddies_can_be_exempt_from_the_queue_limits() {
    let fx = fixture();
    fx.buddy("pal", false);
    let strict = UploadSettings {
        queue_files: 1,
        ..UploadSettings::default()
    };
    let exempt = UploadSettings {
        buddies_no_limits: true,
        ..strict.clone()
    };
    let policy = fx.policy(strict);
    queue_up(&policy, "pal", "a", 1);
    assert_eq!(
        policy.decide("pal", None, "b", 1),
        UploadDecision::Refuse(RefuseReason::TooManyFiles)
    );
    assert!(matches!(
        fx.policy(exempt).decide("pal", None, "b", 1),
        UploadDecision::Accept { .. }
    ));
}

#[test]
fn priorities_rank_prioritized_buddies_first_and_leechers_last_users_first_and_leechers_last() {
    let fx = fixture();
    fx.buddy("best", true);
    fx.buddy("pal", false);
    let settings = UploadSettings {
        leechers: LeecherSettings {
            enabled: true,
            min_files: 10,
            ..LeecherSettings::default()
        },
        groups: BTreeMap::from([(
            "friends of friends".to_owned(),
            GroupSettings {
                members: vec!["fof".into()],
                priority: Some(250),
                queue_files: Some(5),
                ..GroupSettings::default()
            },
        )]),
        ..UploadSettings::default()
    };
    let policy = fx.policy(settings);
    policy.set_peer_shares("lurker", 3, 2);
    policy.set_peer_shares("sharer", 300, 20);
    policy.set_peer_shares("pal", 0, 0);
    let priority = |user: &str| match policy.decide(user, None, "f", 1) {
        UploadDecision::Accept { priority, .. } => -priority,
        other => panic!("{other:?}"),
    };
    assert_eq!(priority("best"), PRIVILEGED_PRIORITY);
    assert_eq!(
        priority("pal"),
        DEFAULT_PRIORITY,
        "a buddy who shares nothing is no leecher"
    );
    assert_eq!(priority("fof"), 250);
    assert_eq!(priority("sharer"), DEFAULT_PRIORITY);
    assert_eq!(
        priority("stranger"),
        DEFAULT_PRIORITY,
        "unknown stats are not a leecher"
    );
    assert_eq!(priority("lurker"), LEECHER_PRIORITY);
    assert!(policy.is_leecher("lurker") && !policy.is_leecher("sharer"));
    let leecher = policy.class_of("lurker");
    assert_eq!(&*leecher.group, "leechers");
    assert_eq!(policy.class_of("fof").queue_files, 5);
    let mut unknown = policy.take_unknown_peers();
    unknown.sort();
    assert_eq!(
        unknown,
        ["fof", "stranger"],
        "buddies and users with stats are known"
    );
    assert!(policy.take_unknown_peers().is_empty());

    // prioritize_buddies lifts every buddy.
    let all = fx.policy(UploadSettings {
        prioritize_buddies: true,
        ..UploadSettings::default()
    });
    assert_eq!(all.class_of("pal").priority, PRIVILEGED_PRIORITY);
    assert_eq!(all.class_of("stranger").priority, DEFAULT_PRIORITY);
}

#[test]
fn a_leecher_hits_the_leecher_queue_limit() {
    let fx = fixture();
    let policy = fx.policy(UploadSettings {
        leechers: LeecherSettings {
            enabled: true,
            queue_files: Some(1),
            ..LeecherSettings::default()
        },
        queue_files: 10,
        ..UploadSettings::default()
    });
    policy.set_peer_shares("lurker", 0, 0);
    queue_up(&policy, "lurker", "a", 1);
    assert_eq!(
        policy.decide("lurker", None, "b", 1),
        UploadDecision::Refuse(RefuseReason::TooManyFiles)
    );
}

#[test]
fn the_settings_open_a_geoblock_only_when_it_is_on_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("c.mmdb");
    std::fs::write(&path, geo::tests::build_mmdb(&[("1.0.0.0/8", "AU")])).unwrap();
    let mut settings = GeoBlockSettings {
        enabled: true,
        database: Some(path),
        countries: vec!["AU".into()],
        message: String::new(),
    };
    let block = geoblock_from_settings(&settings).unwrap().unwrap();
    assert!(block.blocks("1.2.3.4".parse().unwrap()));
    settings.enabled = false;
    assert!(geoblock_from_settings(&settings).unwrap().is_none());
    settings.enabled = true;
    settings.database = Some(dir.path().join("missing.mmdb"));
    assert!(geoblock_from_settings(&settings).is_err());
    settings.database = None;
    assert!(geoblock_from_settings(&settings).unwrap().is_none());
}

#[test]
fn upload_settings_parse_from_toml_and_reject_unknown_keys() {
    let settings: UploadSettings = toml::from_str(
        r#"
        slots = 4
        strategy = "fifo"
        [leechers]
        enabled = true
        min_files = 5
        [groups.friends]
        members = ["a", "b"]
        priority = 10
        "#,
    )
    .unwrap();
    assert_eq!(
        (settings.slots, settings.strategy),
        (4, QueueStrategy::Fifo)
    );
    assert_eq!(settings.leechers.min_files, 5);
    assert_eq!(
        settings.leechers.slots,
        Some(1),
        "unset leecher fields keep their defaults"
    );
    assert_eq!(settings.groups["friends"].priority, Some(10));
    assert!(toml::from_str::<UploadSettings>("slotz = 1").is_err());
}

struct Panics;

impl CountryLookup for Panics {
    fn country(&self, _: IpAddr) -> Option<String> {
        panic!("a broken database");
    }
}

#[test]
fn a_panic_inside_the_policy_refuses_the_request_instead_of_unwinding() {
    let fx = fixture();
    let policy = fx
        .policy(UploadSettings::default())
        .with_geoblock(Some(GeoBlock::new(Arc::new(Panics), ["AU"])));
    assert!(matches!(
        policy.decide("u", ip("1.1.1.1"), "f", 1),
        UploadDecision::Refuse(RefuseReason::Other(_))
    ));
    assert!(matches!(
        policy.decide("u", None, "f", 1),
        UploadDecision::Accept { .. }
    ));
}

#[test]
fn the_policy_puts_group_members_and_leechers_in_their_library_groups() {
    let fx = fixture();
    let policy = fx.policy(UploadSettings {
        leechers: LeecherSettings {
            enabled: true,
            ..LeecherSettings::default()
        },
        groups: BTreeMap::from([(
            "leechers".to_owned(),
            GroupSettings {
                members: vec!["pal".into()],
                ..GroupSettings::default()
            },
        )]),
        ..UploadSettings::default()
    });
    policy.set_peer_shares("lurker", 0, 0);
    let group = |user: &str| match policy.decide(user, None, "f", 1) {
        UploadDecision::Accept { group, .. } => group,
        other => panic!("{other:?}"),
    };
    assert_eq!(group("stranger").as_deref(), Some("default"));
    assert_eq!(group("lurker").as_deref(), Some("leechers"));
    assert_eq!(
        group("pal").as_deref(),
        Some("group:leechers"),
        "a configured group named like the leecher group stays a different group"
    );
}

#[test]
fn groups_reach_the_library_with_bytes_per_second_and_zero_as_no_limit() {
    let settings = UploadSettings {
        leechers: LeecherSettings {
            enabled: true,
            ..LeecherSettings::default()
        },
        groups: BTreeMap::from([
            (
                "slow".to_owned(),
                GroupSettings {
                    slots: Some(3),
                    speed_limit: Some(50),
                    strategy: Some(QueueStrategy::Fifo),
                    ..GroupSettings::default()
                },
            ),
            (
                "open".to_owned(),
                GroupSettings {
                    slots: Some(0),
                    speed_limit: Some(0),
                    ..GroupSettings::default()
                },
            ),
        ]),
        ..UploadSettings::default()
    };
    let groups: BTreeMap<_, _> = settings.enforced_groups().into_iter().collect();
    assert_eq!(
        groups["group:slow"],
        soulseek_rs::UploadGroup {
            slots: Some(3),
            speed_limit: Some(50 * 1024),
            order: Some(soulseek_rs::QueueOrder::Fifo),
        }
    );
    assert_eq!(groups["group:open"], soulseek_rs::UploadGroup::default());
    assert_eq!(groups["default"], soulseek_rs::UploadGroup::default());

    let held: BTreeMap<_, _> = settings.held_groups().into_iter().collect();
    assert_eq!(held.len(), groups.len());
    assert!(held.values().all(|group| group.slots == Some(0)));
    assert_eq!(held["group:slow"].speed_limit, Some(50 * 1024));
    assert_eq!(
        groups["leechers"],
        soulseek_rs::UploadGroup {
            slots: Some(1),
            speed_limit: Some(100 * 1024),
            order: None,
        },
        "the leecher defaults are one slot at 100 KiB/s"
    );
    let off = UploadSettings::default();
    assert_eq!(
        off.enforced_groups(),
        [("default".to_owned(), soulseek_rs::UploadGroup::default())],
        "with no groups, everyone is in the default one"
    );
}
