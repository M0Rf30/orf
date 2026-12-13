// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Best-effort automatic port mapping, so an orf behind a home router is reachable for incoming
//! peer connections (browsing and downloading from firewalled peers, and the server-brokered
//! connect-back, both need that), and a check from outside that the port is open.
//!
//! Tries UPnP-IGD (through `igd-next`) first, then NAT-PMP (see [`pmp`]). Everything is
//! best-effort: a failure is logged and orf goes on; the user can still reach peers that are not
//! firewalled and can forward the port by hand. The mapping is renewed on a timer and removed
//! when the [`PortMapper`] is dropped.
//!
//! Ported from the `soulseek-rs` command line's `port_mapping` module, on `tracing` and with the
//! backends and the port check behind [`NatSettings`].

mod check;
mod pmp;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use igd_next::{PortMappingProtocol, SearchOptions, search_gateway};
use serde::{Deserialize, Serialize};

pub use check::{PortCheckError, PortStatus, check_port};

const MAPPING_DESCRIPTION: &str = "orf";
/// Lease we request; both backends renew at half this interval.
const LEASE_SECS: u32 = pmp::RECOMMENDED_LIFETIME;
/// Interactive NAT-PMP retransmit budget (about 3.75 s worst case), not the full 9.
const NATPMP_ATTEMPTS: u32 = 4;
/// How long to leave a router alone after it failed to map or renew.
const RETRY_AFTER: Duration = Duration::from_secs(300);

/// Settings of the network features (`[network]` in `orf.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NatSettings {
    /// Open the listen port on the router with UPnP.
    pub upnp: bool,
    /// Open the listen port on the router with NAT-PMP (tried when UPnP finds no router).
    pub nat_pmp: bool,
    /// Ask an outside web service whether the listen port is open (it sees our address).
    pub port_check: bool,
    /// The service to ask: a plain `http://` URL with `{port}` where the port goes. It must
    /// answer with `<port>/tcp open` or `<port>/tcp closed`, as Nicotine+'s does.
    pub port_check_url: String,
    /// Take distributed children: peers (firewalled ones included, reached through the
    /// server) that hang from us in the distributed search network, so searches are relayed
    /// to them. The client only takes them while it has a parent of its own, and tells the
    /// server whether it has room (`AcceptChildren`). Nicotine+ always does this.
    pub accept_children: bool,
}

impl Default for NatSettings {
    fn default() -> Self {
        Self {
            upnp: true,
            nat_pmp: true,
            port_check: false,
            port_check_url: "http://www.slsknet.org/porttest.php?port={port}".to_owned(),
            accept_children: true,
        }
    }
}

/// How a port was mapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapProtocol {
    Upnp,
    NatPmp,
}

/// Where the mapping stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingStatus {
    /// Both backends are off.
    Disabled,
    /// Looking for a router.
    Searching,
    Mapped {
        protocol: MapProtocol,
        /// The router's external address, when it said (NAT-PMP does not).
        external_ip: Option<IpAddr>,
        external_port: u16,
    },
    /// No router answered; retried every few minutes.
    Unavailable,
}

type SharedStatus = Arc<Mutex<MappingStatus>>;

fn set_status(status: &Mutex<MappingStatus>, value: MappingStatus) {
    *status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
}

/// A live port mapping and its renewal thread. Dropping it stops renewal and removes the
/// mapping (best-effort).
pub struct PortMapper {
    stop: Arc<AtomicBool>,
    done: Receiver<()>,
    status: SharedStatus,
}

impl std::fmt::Debug for PortMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortMapper")
            .field("status", &self.status())
            .finish()
    }
}

impl PortMapper {
    /// Starts a background mapper for TCP `port`. Returns at once; the discovery and mapping
    /// happen on the thread, so startup never waits for a router.
    #[must_use]
    pub fn spawn(port: u16, settings: &NatSettings) -> Self {
        let backends = Backends {
            upnp: settings.upnp,
            nat_pmp: settings.nat_pmp,
        };
        Self::start("port-mapper", port, backends.any(), move |status, stop| {
            run(port, backends, status, stop);
        })
    }

    fn start(
        name: &str,
        port: u16,
        enabled: bool,
        body: impl FnOnce(&SharedStatus, &AtomicBool) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done) = mpsc::channel();
        let status = Arc::new(Mutex::new(if enabled {
            MappingStatus::Searching
        } else {
            MappingStatus::Disabled
        }));
        if enabled {
            let thread_stop = Arc::clone(&stop);
            let thread_status = Arc::clone(&status);
            let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
                body(&thread_status, &thread_stop);
                let _ = done_tx.send(());
            });
            if let Err(error) = spawned {
                tracing::warn!(port, "cannot start the port mapper: {error}");
                set_status(&status, MappingStatus::Unavailable);
            }
        }
        Self { stop, done, status }
    }

    /// Where the mapping stands now.
    #[must_use]
    pub fn status(&self) -> MappingStatus {
        *self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Drop for PortMapper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wait briefly for the thread to remove its mapping, but never freeze shutdown: if it is
        // still in a blocking discovery or mapping call (which does not look at `stop`), let it
        // go and let the finite lease run out.
        let _ = self.done.recv_timeout(Duration::from_secs(1));
    }
}

/// The outcome of a port-mapping probe: a verdict a script can branch on plus the advice a
/// person needs when it fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub ok: bool,
    /// `upnp`, `natpmp` or `none`.
    pub backend: &'static str,
    /// The external `address:port` the mapping exposes, when the backend says it.
    pub external: Option<String>,
    pub advice: String,
}

/// Tries to map `port` now (UPnP, then NAT-PMP) and removes the probe mapping again. Lets a
/// user check that automatic mapping works on their router. Blocks for several seconds.
///
/// `live` is the status of the running [`PortMapper`] for this port, if there is one: a router
/// mapping it holds is reported, never probed over and removed.
#[must_use]
pub fn probe(port: u16, live: Option<MappingStatus>, settings: &NatSettings) -> Probe {
    if port == 0 {
        return Probe {
            ok: false,
            backend: "none",
            external: None,
            advice: "No port is being listened on yet; connect first, or set a listen port in the \
                     settings."
                .to_owned(),
        };
    }
    if let Some(MappingStatus::Mapped {
        protocol,
        external_ip,
        external_port,
    }) = live
    {
        return Probe {
            ok: true,
            backend: match protocol {
                MapProtocol::Upnp => "upnp",
                MapProtocol::NatPmp => "natpmp",
            },
            external: external_ip.map(|ip| format!("{ip}:{external_port}")),
            advice: format!(
                "Automatic port mapping works. TCP {external_port} is open on your router, so \
                 firewalled peers and the server can reach you."
            ),
        };
    }
    let backends = Backends {
        upnp: settings.upnp,
        nat_pmp: settings.nat_pmp,
    };
    if !backends.any() {
        return Probe {
            ok: false,
            backend: "none",
            external: None,
            advice: "Automatic port mapping is switched off in the settings.".to_owned(),
        };
    }
    let Some(local_ip) = local_lan_ip() else {
        return Probe {
            ok: false,
            backend: "none",
            external: None,
            advice: "Could not determine this machine's LAN address; is it connected to a network?"
                .to_owned(),
        };
    };
    match map_once(local_ip, port, false, backends) {
        Some((backend, _lease)) => {
            let (name, external) = match &backend {
                Backend::Upnp { external_ip, .. } => {
                    ("upnp", external_ip.map(|ip| format!("{ip}:{port}")))
                }
                Backend::NatPmp { .. } => ("natpmp", None),
            };
            remove(&backend);
            Probe {
                ok: true,
                backend: name,
                external,
                advice: format!(
                    "Automatic port mapping works. TCP {port} was opened on your router, so \
                     firewalled peers and the server can reach you. orf does this while it runs."
                ),
            }
        }
        None => Probe {
            ok: false,
            backend: "none",
            external: None,
            advice: format!(
                "No UPnP or NAT-PMP router answered for TCP {port}. To browse and download from \
                 firewalled peers, forward TCP {port} to this machine on your router, or turn on \
                 UPnP there."
            ),
        },
    }
}

#[derive(Debug, Clone, Copy)]
struct Backends {
    upnp: bool,
    nat_pmp: bool,
}

impl Backends {
    const fn any(self) -> bool {
        self.upnp || self.nat_pmp
    }
}

/// Which backend made the active mapping, with what is needed to renew and remove it.
enum Backend {
    Upnp {
        gateway: Box<igd_next::Gateway>,
        local_addr: SocketAddr,
        external_port: u16,
        external_ip: Option<IpAddr>,
        /// The lease the router accepted (0 is permanent).
        lease: u32,
    },
    NatPmp {
        gateway: SocketAddr,
        internal_port: u16,
        external_port: u16,
    },
}

impl Backend {
    const fn status(&self) -> MappingStatus {
        match self {
            Self::Upnp {
                external_ip,
                external_port,
                ..
            } => MappingStatus::Mapped {
                protocol: MapProtocol::Upnp,
                external_ip: *external_ip,
                external_port: *external_port,
            },
            Self::NatPmp { external_port, .. } => MappingStatus::Mapped {
                protocol: MapProtocol::NatPmp,
                external_ip: None,
                external_port: *external_port,
            },
        }
    }
}

fn run(port: u16, backends: Backends, status: &SharedStatus, stop: &AtomicBool) {
    keep_mapped(
        port,
        stop,
        status,
        |quiet| map_once(local_lan_ip()?, port, quiet, backends),
        &mut sleep_until,
    );
}

/// Holds a mapping until `stop`, starting over from discovery whenever the router stops
/// answering: a daemon outlives router reboots and network changes. `map` is told to keep quiet
/// once a failure has been reported, so a router that keeps refusing is logged once, not on every
/// retry.
fn keep_mapped(
    port: u16,
    stop: &AtomicBool,
    status: &Mutex<MappingStatus>,
    mut map: impl FnMut(bool) -> Option<(Backend, u32)>,
    wait: &mut impl FnMut(Duration, &AtomicBool) -> bool,
) {
    let mut warned = false;
    loop {
        if let Some((backend, lease)) = map(warned) {
            warned = false;
            set_status(status, backend.status());
            if manage(&backend, lease, stop, wait) {
                return;
            }
            set_status(status, MappingStatus::Searching);
        } else {
            set_status(status, MappingStatus::Unavailable);
            if !warned {
                warned = true;
                tracing::warn!(
                    "automatic port mapping unavailable (no UPnP or NAT-PMP router found for port \
                     {port}); browsing and downloading from firewalled peers may fail unless you \
                     forward TCP {port} on your router"
                );
            }
        }
        if wait(RETRY_AFTER, stop) {
            return;
        }
    }
}

/// Renews `backend`'s mapping until `stop`, then removes it. Renews at half the granted lease,
/// at least every 30 s so a very short lease cannot spin into a hot re-map loop. Returns whether
/// it was asked to stop; `false` means a renewal failed.
fn manage(
    backend: &Backend,
    lease: u32,
    stop: &AtomicBool,
    wait: &mut impl FnMut(Duration, &AtomicBool) -> bool,
) -> bool {
    let renew_after = Duration::from_secs(u64::from((lease / 2).max(30)));
    loop {
        if wait(renew_after, stop) {
            break;
        }
        if !renew(backend) {
            tracing::warn!("failed to renew the port mapping; starting over");
            return false;
        }
    }
    remove(backend);
    true
}

/// One attempt with UPnP, then NAT-PMP. Returns the backend and the lease in seconds.
fn map_once(
    local_ip: IpAddr,
    port: u16,
    quiet: bool,
    backends: Backends,
) -> Option<(Backend, u32)> {
    if backends.upnp
        && let Some(result) = map_upnp(local_ip, port, quiet)
    {
        return Some(result);
    }
    if backends.nat_pmp {
        return map_natpmp(port);
    }
    None
}

fn map_upnp(local_ip: IpAddr, port: u16, quiet: bool) -> Option<(Backend, u32)> {
    let mut options = SearchOptions::default();
    options.bind_addr = SocketAddr::new(local_ip, 0);
    options.timeout = Some(Duration::from_secs(5));
    let gateway = search_gateway(options).ok()?;
    map_via_gateway(gateway, SocketAddr::new(local_ip, port), port, quiet)
}

/// Maps `port` on an already-found IGD `gateway`; split from discovery so a mock IGD can test it.
fn map_via_gateway(
    gateway: igd_next::Gateway,
    local_addr: SocketAddr,
    port: u16,
    quiet: bool,
) -> Option<(Backend, u32)> {
    // The listen port is advertised to the server as it is, so the external port must be the
    // same. If that exact port cannot be mapped (another device on the LAN may hold it), a
    // different one would be unreachable, so give up instead of mapping a useless port. Some
    // routers only accept permanent leases, so a refused timed lease is retried with lease 0.
    let add = |lease: u32| {
        gateway.add_port(
            PortMappingProtocol::TCP,
            port,
            local_addr,
            lease,
            MAPPING_DESCRIPTION,
        )
    };
    let lease = match add(LEASE_SECS) {
        Ok(()) => LEASE_SECS,
        Err(_) => match add(0) {
            Ok(()) => 0,
            Err(error) => {
                if !quiet {
                    tracing::warn!(
                        "UPnP found a router but could not map port {port} ({error}); try another \
                         listen port or forward it by hand"
                    );
                }
                return None;
            }
        },
    };
    let external_ip = gateway.get_external_ip().ok();
    match external_ip {
        Some(ip) => tracing::info!("UPnP: mapped external {ip}:{port} to local {port}"),
        None => tracing::info!("UPnP: mapped external port {port} to local {port}"),
    }
    Some((
        Backend::Upnp {
            gateway: Box::new(gateway),
            local_addr,
            external_port: port,
            external_ip,
            lease,
        },
        // A permanent lease needs no renewal timer; renew at the requested lease's pace anyway.
        if lease == 0 { LEASE_SECS } else { lease },
    ))
}

fn map_natpmp(port: u16) -> Option<(Backend, u32)> {
    let gateway_ip = pmp::default_gateway()?;
    let gateway = SocketAddr::new(IpAddr::V4(gateway_ip), pmp::NAT_PMP_PORT);
    let response = pmp::map_tcp(gateway, port, port, LEASE_SECS, NATPMP_ATTEMPTS).ok()?;
    // The listen port is advertised as it is, so another external port is unreachable for
    // peers. Keep the mapping but say so.
    if response.external_port != port {
        tracing::warn!(
            "NAT-PMP granted external port {} instead of {port}; peers may not reach you, try \
             forwarding TCP {port} by hand",
            response.external_port
        );
    }
    tracing::info!(
        "NAT-PMP: mapped external port {} to local {port} (lease {} s)",
        response.external_port,
        response.lifetime
    );
    Some((
        Backend::NatPmp {
            gateway,
            internal_port: port,
            external_port: response.external_port,
        },
        response.lifetime,
    ))
}

fn renew(backend: &Backend) -> bool {
    match backend {
        Backend::Upnp {
            gateway,
            local_addr,
            external_port,
            lease,
            ..
        } => gateway
            .add_port(
                PortMappingProtocol::TCP,
                *external_port,
                *local_addr,
                *lease,
                MAPPING_DESCRIPTION,
            )
            .is_ok(),
        // Ask for the port the router granted, not the one first suggested.
        Backend::NatPmp {
            gateway,
            internal_port,
            external_port,
        } => pmp::map_tcp(
            *gateway,
            *internal_port,
            *external_port,
            LEASE_SECS,
            NATPMP_ATTEMPTS,
        )
        .is_ok(),
    }
}

fn remove(backend: &Backend) {
    match backend {
        Backend::Upnp {
            gateway,
            external_port,
            ..
        } => {
            let _ = gateway.remove_port(PortMappingProtocol::TCP, *external_port);
        }
        Backend::NatPmp {
            gateway,
            internal_port,
            ..
        } => {
            let _ = pmp::unmap_tcp(*gateway, *internal_port, 2);
        }
    }
}

/// Sleeps for `dur`, looking at `stop` every 500 ms. Returns whether `stop` was set, so the
/// caller can leave at once.
fn sleep_until(dur: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        thread::sleep(Duration::from_millis(500));
    }
    stop.load(Ordering::SeqCst)
}

/// The LAN address of the interface that routes to the internet, found by asking the OS which
/// local address a UDP socket would use to reach a public address. Nothing is sent (a UDP
/// `connect` only picks the route).
fn local_lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    // A loopback or unspecified address cannot be a forward target.
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip)
    }
}

#[cfg(test)]
impl PortMapper {
    /// A mapper that uses only NAT-PMP against an injected gateway (no UPnP, no routing-table
    /// discovery), so the spawn, map, renew and clean-up-on-drop lifecycle can run against a mock.
    fn spawn_natpmp_test(
        port: u16,
        gateway: SocketAddr,
        mut wait: impl FnMut(Duration, &AtomicBool) -> bool + Send + 'static,
    ) -> Self {
        Self::start("port-mapper-test", port, true, move |status, stop| {
            let map = |_quiet| {
                let response =
                    pmp::map_tcp(gateway, port, port, LEASE_SECS, NATPMP_ATTEMPTS).ok()?;
                let backend = Backend::NatPmp {
                    gateway,
                    internal_port: port,
                    external_port: response.external_port,
                };
                Some((backend, response.lifetime))
            };
            keep_mapped(port, stop, status, map, &mut wait);
        })
    }
}

#[cfg(test)]
mod tests;
