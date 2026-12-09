// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::sync::mpsc;
use std::time::Duration as StdDuration;

/// A mock NAT-PMP gateway that answers each map-TCP request with the next
/// of `results` (success once they run out), granting what was asked
/// for, and forwards each raw request to the test.
fn mock_gateway(
    mut results: impl Iterator<Item = u16> + Send + 'static,
) -> (SocketAddr, mpsc::Receiver<Vec<u8>>) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = socket.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 64];
        // Answer many requests (initial map + cleanup unmap + any renews).
        loop {
            let (n, from) = match socket.recv_from(&mut buf) {
                Ok(received) => received,
                // Windows reports a reply that met an already-closed
                // client socket on the next receive; the gateway is fine.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                    continue;
                }
                Err(_) => break,
            };
            let request = buf[..n].to_vec();
            let internal = u16::from_be_bytes([request[4], request[5]]);
            let lifetime = u32::from_be_bytes([request[8], request[9], request[10], request[11]]);
            // Response: version 0, opcode 130, the scripted result, echo
            // internal port and grant the SAME external port + lifetime.
            let mut reply = vec![0u8, 130];
            reply.extend_from_slice(&results.next().unwrap_or(0).to_be_bytes());
            reply.extend_from_slice(&7u32.to_be_bytes()); // epoch
            reply.extend_from_slice(&internal.to_be_bytes());
            reply.extend_from_slice(&internal.to_be_bytes());
            reply.extend_from_slice(&lifetime.to_be_bytes());
            if tx.send(request).is_err() {
                break;
            }
            let _ = socket.send_to(&reply, from);
        }
    });
    (addr, rx)
}

#[test]
fn service_maps_on_start_and_unmaps_on_drop() {
    let (gateway, requests) = mock_gateway(std::iter::empty());
    let mapper = PortMapper::spawn_natpmp_test(2234, gateway, sleep_until);

    // The first request must be a map with our full requested lifetime.
    let map_req = requests
        .recv_timeout(StdDuration::from_secs(3))
        .expect("mapper should send an initial map request");
    assert_eq!(u16::from_be_bytes([map_req[4], map_req[5]]), 2234);
    assert_eq!(
        u32::from_be_bytes([map_req[8], map_req[9], map_req[10], map_req[11]]),
        LEASE_SECS,
        "initial map should request the full lease"
    );

    // Dropping the mapper must remove the mapping (a lifetime-0 request).
    // A map the gateway was slow to answer is sent again, and that resend
    // can arrive first.
    drop(mapper);
    let unmapped = std::iter::from_fn(|| requests.recv_timeout(StdDuration::from_secs(3)).ok())
        .any(|request| u32::from_be_bytes([request[8], request[9], request[10], request[11]]) == 0);
    assert!(unmapped, "cleanup should request lifetime 0");
}

#[test]
fn a_failed_renewal_does_not_stop_port_mapping() {
    // Granted once, refused from then on: a resent request cannot use up
    // the refusal the renewal is meant to get.
    let (gateway, requests) = mock_gateway(std::iter::once(0).chain(std::iter::repeat(3)));
    let (advance, waits) = mpsc::channel::<()>();
    let mapper = PortMapper::spawn_natpmp_test(2234, gateway, move |_, _| waits.recv().is_err());

    for phase in ["initial lease", "renewal", "mapping after failed renewal"] {
        let request = requests
            .recv_timeout(StdDuration::from_secs(3))
            .unwrap_or_else(|error| panic!("missing {phase}: {error}"));
        assert_eq!(
            request,
            [0, 2, 0, 0, 8, 186, 8, 186, 0, 0, 28, 32],
            "{phase} should map TCP 2234 for 7200 seconds"
        );
        let _ = advance.send(());
    }
    drop(advance);
    drop(mapper);
}

/// A minimal in-process UPnP IGD: an HTTP server that answers every SOAP
/// control request with a canned envelope containing the Add/Delete/GetIP
/// response elements, and forwards each request body to the test.
fn mock_igd() -> (SocketAddr, mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            // Read headers, then Content-Length bytes of body.
            let body = loop {
                let n = match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break String::new(),
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(hdr_end) = text.find("\r\n\r\n") {
                    let len = text
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("Content-Length: ")
                                .or_else(|| l.strip_prefix("content-length: "))
                        })
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= hdr_end + 4 + len {
                        break text[hdr_end + 4..].to_string();
                    }
                }
            };
            if tx.send(body).is_err() {
                break;
            }
            let soap = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
<s:Body>
<u:AddPortMappingResponse xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1"></u:AddPortMappingResponse>
<u:DeletePortMappingResponse xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1"></u:DeletePortMappingResponse>
<u:GetExternalIPAddressResponse xmlns:u="urn:schemas-upnp-org:service:WANIPConnection:1"><NewExternalIPAddress>203.0.113.7</NewExternalIPAddress></u:GetExternalIPAddressResponse>
</s:Body>
</s:Envelope>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{soap}",
                soap.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (addr, rx)
}

fn igd_control_schema() -> std::collections::HashMap<String, Vec<String>> {
    let mut schema = std::collections::HashMap::new();
    schema.insert(
        "AddPortMapping".to_string(),
        [
            "NewRemoteHost",
            "NewExternalPort",
            "NewProtocol",
            "NewInternalPort",
            "NewInternalClient",
            "NewEnabled",
            "NewPortMappingDescription",
            "NewLeaseDuration",
        ]
        .iter()
        .map(ToString::to_string)
        .collect(),
    );
    schema.insert(
        "DeletePortMapping".to_string(),
        ["NewRemoteHost", "NewExternalPort", "NewProtocol"]
            .iter()
            .map(ToString::to_string)
            .collect(),
    );
    schema
}

#[test]
fn upnp_maps_a_port_against_a_mock_igd() {
    let (igd_addr, requests) = mock_igd();
    let gateway = igd_next::Gateway {
        addr: igd_addr,
        root_url: format!("http://{igd_addr}/rootDesc.xml"),
        control_url: "/ctl".to_string(),
        control_schema_url: format!("http://{igd_addr}/scpd.xml"),
        control_schema: igd_control_schema(),
        service_type: "urn:schemas-upnp-org:service:WANIPConnection:1".to_string(),
    };

    let local_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 2234);
    let result = map_via_gateway(gateway, local_addr, 2234, false);

    let (backend, _lease) = result.expect("mapping against a healthy IGD should succeed");
    match backend {
        Backend::Upnp { external_port, .. } => {
            assert_eq!(external_port, 2234, "must map the exact listen port");
        }
        Backend::NatPmp { .. } => panic!("expected a UPnP backend"),
    }

    // The IGD must have received an AddPortMapping SOAP call quoting our
    // external and internal port and the LAN client address.
    let body = requests
        .recv_timeout(StdDuration::from_secs(3))
        .expect("IGD should receive an AddPortMapping request");
    assert!(
        body.contains("<NewExternalPort>2234</NewExternalPort>"),
        "request should map external port 2234: {body}"
    );
    assert!(
        body.contains("<NewInternalPort>2234</NewInternalPort>"),
        "request should target internal port 2234: {body}"
    );
    assert!(
        body.contains("192.168.1.50"),
        "request should point at the LAN client: {body}"
    );
}

#[test]
fn drop_does_not_hang_when_gateway_is_unresponsive() {
    // A bound-but-silent gateway: the mapper thread blocks in the NAT-PMP
    // retransmit budget (~3.75s). Dropping the mapper must NOT wait that
    // long — it detaches after a bounded grace period.
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = silent.local_addr().unwrap();
    let mapper = PortMapper::spawn_natpmp_test(2234, addr, sleep_until);
    // Ensure the thread is mid-transaction before we drop.
    thread::sleep(StdDuration::from_millis(100));

    let start = Instant::now();
    drop(mapper);
    let elapsed = start.elapsed();
    assert!(
        elapsed < StdDuration::from_millis(1500),
        "drop blocked for {elapsed:?}; it should detach promptly"
    );
    drop(silent);
}
