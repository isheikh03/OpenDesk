//! Find a computer on the LAN from its ID, with no server: the viewer broadcasts the
//! ID, and only the computer with that ID answers, saying where to connect.
//!
//! It also asks each address on the network directly. A firewall on the viewer doesn't
//! recognise the answer to a broadcast as a reply, as it comes from an address nothing
//! was sent to, so it drops it. A reply to a direct question gets through, and direct
//! questions also work on routers that filter broadcasts. This only happens if the
//! broadcast gets no answer, as it's a lot of traffic for a simple question.
//!
//! Replies aren't trusted. A fake answer can only send the viewer to something that
//! then fails the passcode handshake, and learns nothing from doing so.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::session_code::ID_DIGITS;

pub const DISCOVERY_PORT: u16 = 47101;
const REQUEST_MAGIC: &[u8; 4] = b"ODQ1";
const REPLY_MAGIC: &[u8; 4] = b"ODR1";
const NONCE_LEN: usize = 8;
const REQUEST_LEN: usize = 4 + ID_DIGITS + NONCE_LEN;
const REPLY_LEN: usize = REQUEST_LEN + 2;
const RETRY_INTERVAL: Duration = Duration::from_millis(300);
/// How long the broadcast gets to work by itself. A reply normally takes milliseconds.
const SWEEP_DELAY: Duration = Duration::from_millis(400);
const SWEEP_INTERVAL: Duration = Duration::from_millis(1200);
/// Networks larger than this (a /22) only have the addresses nearest this one asked.
const MAX_SWEEP_HOSTS: u32 = 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Answers queries for one ID until dropped.
pub struct Responder {
    stop: Arc<AtomicBool>,
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn bind_shared(port: u16) -> anyhow::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Lets broadcasts reach every copy of the app on a machine, as in testing.
    socket.set_reuse_address(true)?;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    socket
        .bind(&addr.into())
        .with_context(|| format!("cannot listen on UDP port {port}"))?;
    Ok(socket.into())
}

/// The reply to `request`, if it's a query for `id`.
fn build_reply(request: &[u8], id: &str, tcp_port: u16) -> Option<Vec<u8>> {
    if request.len() != REQUEST_LEN || &request[..4] != REQUEST_MAGIC {
        return None;
    }
    if &request[4..4 + ID_DIGITS] != id.as_bytes() {
        return None;
    }
    let mut reply = REPLY_MAGIC.to_vec();
    reply.extend_from_slice(&request[4..]);
    reply.extend_from_slice(&tcp_port.to_be_bytes());
    Some(reply)
}

pub fn spawn_responder(id: String, tcp_port: u16) -> anyhow::Result<Responder> {
    spawn_responder_on(id, tcp_port, DISCOVERY_PORT)
}

fn spawn_responder_on(id: String, tcp_port: u16, udp_port: u16) -> anyhow::Result<Responder> {
    let socket = bind_shared(udp_port)?;
    socket.set_read_timeout(Some(POLL_INTERVAL))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::spawn(move || {
        let mut buffer = [0; 64];
        while !stopped.load(Ordering::Relaxed) {
            let Ok((len, from)) = socket.recv_from(&mut buffer) else {
                continue;
            };
            if let Some(reply) = build_reply(&buffer[..len], &id, tcp_port) {
                let _ = socket.send_to(&reply, from);
            }
        }
    });
    Ok(Responder { stop })
}

/// A network's broadcast address, worked out from its address and mask, because an
/// interface doesn't always have one configured. Loopback and single-address networks
/// have none.
fn directed_broadcast(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Ipv4Addr> {
    if ip.is_loopback() || u32::from(netmask) >= 0xffff_fffe {
        return None;
    }
    Some(Ipv4Addr::from(u32::from(ip) | !u32::from(netmask)))
}

/// Everywhere a broadcast should go: each network interface, and the general address.
fn broadcast_addresses() -> Vec<Ipv4Addr> {
    let mut addresses = vec![Ipv4Addr::BROADCAST];
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = interface.addr {
                if let Some(broadcast) = directed_broadcast(v4.ip, v4.netmask) {
                    if !addresses.contains(&broadcast) {
                        addresses.push(broadcast);
                    }
                }
            }
        }
    }
    addresses
}

/// The other addresses worth asking directly on a network: all of a small one, or this
/// address's surrounding /24 of a large one.
fn addresses_to_sweep(ip: Ipv4Addr, netmask: Ipv4Addr) -> Vec<Ipv4Addr> {
    if ip.is_loopback() || ip.is_link_local() {
        return Vec::new();
    }
    let mask = u32::from(netmask);
    let mask = if (!mask) >= MAX_SWEEP_HOSTS {
        0xffff_ff00
    } else {
        mask
    };
    let own = u32::from(ip);
    let network = own & mask;
    let broadcast = network | !mask;
    if broadcast.saturating_sub(network) < 2 {
        return Vec::new();
    }
    (network + 1..broadcast)
        .filter(|&address| address != own)
        .map(Ipv4Addr::from)
        .collect()
}

fn sweep_addresses() -> Vec<Ipv4Addr> {
    let mut addresses = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if let if_addrs::IfAddr::V4(v4) = interface.addr {
                addresses.extend(addresses_to_sweep(v4.ip, v4.netmask));
            }
        }
    }
    addresses
}

/// Asks a list of addresses directly and repeatedly, until dropped. It's on its own
/// thread because sends block: a packet for an address nobody has holds on to socket
/// buffer space for seconds, and answers must not wait for that.
struct Sweep {
    stop: Arc<AtomicBool>,
}

impl Sweep {
    fn start(
        socket: &UdpSocket,
        request: Vec<u8>,
        targets: Vec<Ipv4Addr>,
        udp_port: u16,
    ) -> anyhow::Result<Self> {
        let socket = socket.try_clone()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                for target in &targets {
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = socket.send_to(&request, (*target, udp_port));
                }
                std::thread::sleep(SWEEP_INTERVAL);
            }
        });
        Ok(Self { stop })
    }
}

impl Drop for Sweep {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Look for the computer with this ID. `None` means nothing answered in time.
pub fn find_host(id: &str, timeout: Duration) -> anyhow::Result<Option<SocketAddr>> {
    find_host_on(
        id,
        timeout,
        &broadcast_addresses(),
        &sweep_addresses(),
        DISCOVERY_PORT,
    )
}

fn find_host_on(
    id: &str,
    timeout: Duration,
    broadcasts: &[Ipv4Addr],
    sweep: &[Ipv4Addr],
    udp_port: u16,
) -> anyhow::Result<Option<SocketAddr>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;

    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("the OS random source failed: {e}"))?;
    let mut request = REQUEST_MAGIC.to_vec();
    request.extend_from_slice(id.as_bytes());
    request.extend_from_slice(&nonce);

    let started = Instant::now();
    let mut last_sent = None::<Instant>;
    let mut sweep_thread = None;
    let mut buffer = [0; 64];
    while started.elapsed() < timeout {
        if last_sent.is_none_or(|sent| sent.elapsed() >= RETRY_INTERVAL) {
            for target in broadcasts {
                // An interface that can't send doesn't stop the others.
                let _ = socket.send_to(&request, (*target, udp_port));
            }
            last_sent = Some(Instant::now());
        }
        if sweep_thread.is_none() && !sweep.is_empty() && started.elapsed() >= SWEEP_DELAY {
            sweep_thread = Some(Sweep::start(
                &socket,
                request.clone(),
                sweep.to_vec(),
                udp_port,
            )?);
        }
        let Ok((len, from)) = socket.recv_from(&mut buffer) else {
            continue;
        };
        let reply = &buffer[..len];
        // Must echo our query, so stray or late packets don't count.
        if len == REPLY_LEN && &reply[..4] == REPLY_MAGIC && reply[4..REQUEST_LEN] == request[4..] {
            let port = u16::from_be_bytes([reply[REQUEST_LEN], reply[REQUEST_LEN + 1]]);
            return Ok(Some(SocketAddr::new(from.ip(), port)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "123456789";

    fn free_udp_port() -> u16 {
        UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn query(id: &str) -> Vec<u8> {
        let mut request = REQUEST_MAGIC.to_vec();
        request.extend_from_slice(id.as_bytes());
        request.extend_from_slice(&[9; NONCE_LEN]);
        request
    }

    #[test]
    fn broadcast_addresses_come_from_the_address_and_mask() {
        let v4 = |text: &str| text.parse::<Ipv4Addr>().unwrap();
        assert_eq!(
            directed_broadcast(v4("192.168.1.42"), v4("255.255.255.0")),
            Some(v4("192.168.1.255"))
        );
        assert_eq!(
            directed_broadcast(v4("10.1.2.3"), v4("255.255.0.0")),
            Some(v4("10.1.255.255"))
        );
        assert_eq!(directed_broadcast(v4("127.0.0.1"), v4("255.0.0.0")), None);
        assert_eq!(
            directed_broadcast(v4("10.0.0.1"), v4("255.255.255.255")),
            None
        );
    }

    #[test]
    fn a_query_finds_the_right_port_and_address() {
        let port = free_udp_port();
        let _responder = spawn_responder_on(ID.to_string(), 47100, port).unwrap();
        let found = find_host_on(
            ID,
            Duration::from_secs(2),
            &[Ipv4Addr::LOCALHOST],
            &[],
            port,
        )
        .unwrap()
        .unwrap();
        assert_eq!(found, SocketAddr::from(([127, 0, 0, 1], 47100)));
    }

    #[test]
    fn a_different_id_gets_no_answer() {
        let port = free_udp_port();
        let _responder = spawn_responder_on(ID.to_string(), 47100, port).unwrap();
        let found = find_host_on(
            "987654321",
            Duration::from_millis(400),
            &[Ipv4Addr::LOCALHOST],
            &[],
            port,
        )
        .unwrap();
        assert_eq!(found, None);
    }

    #[test]
    fn asking_directly_finds_it_with_no_broadcast_at_all() {
        let port = free_udp_port();
        let _responder = spawn_responder_on(ID.to_string(), 47100, port).unwrap();
        let found = find_host_on(
            ID,
            Duration::from_secs(2),
            &[],
            &[Ipv4Addr::LOCALHOST],
            port,
        )
        .unwrap()
        .unwrap();
        assert_eq!(found, SocketAddr::from(([127, 0, 0, 1], 47100)));
    }

    #[test]
    fn a_broadcast_answer_does_not_wait_for_the_sweep() {
        let port = free_udp_port();
        let _responder = spawn_responder_on(ID.to_string(), 47100, port).unwrap();
        let started = Instant::now();
        let found = find_host_on(
            ID,
            Duration::from_secs(5),
            &[Ipv4Addr::LOCALHOST],
            // Never reached, as the answer comes first.
            &[Ipv4Addr::new(192, 0, 2, 1)],
            port,
        )
        .unwrap();
        assert!(found.is_some());
        assert!(started.elapsed() < SWEEP_DELAY, "{:?}", started.elapsed());
    }

    #[test]
    fn the_sweep_covers_the_network_but_not_itself() {
        let v4 = |text: &str| text.parse::<Ipv4Addr>().unwrap();
        let hosts = addresses_to_sweep(v4("192.168.1.42"), v4("255.255.255.0"));
        assert_eq!(hosts.len(), 253);
        assert_eq!(hosts[0], v4("192.168.1.1"));
        assert_eq!(*hosts.last().unwrap(), v4("192.168.1.254"));
        assert!(!hosts.contains(&v4("192.168.1.42")));
    }

    #[test]
    fn large_networks_are_limited_and_odd_ones_are_skipped() {
        let v4 = |text: &str| text.parse::<Ipv4Addr>().unwrap();
        // A /22 is covered; anything larger only gets the nearby /24.
        assert_eq!(
            addresses_to_sweep(v4("10.0.0.5"), v4("255.255.252.0")).len(),
            1021
        );
        let large = addresses_to_sweep(v4("10.9.8.7"), v4("255.0.0.0"));
        assert_eq!(large.len(), 253);
        assert_eq!(large[0], v4("10.9.8.1"));
        assert!(addresses_to_sweep(v4("127.0.0.1"), v4("255.0.0.0")).is_empty());
        assert!(addresses_to_sweep(v4("169.254.1.1"), v4("255.255.0.0")).is_empty());
        assert!(addresses_to_sweep(v4("10.0.0.1"), v4("255.255.255.255")).is_empty());
    }

    #[test]
    fn stopping_the_responder_stops_the_answers() {
        let port = free_udp_port();
        let responder = spawn_responder_on(ID.to_string(), 47100, port).unwrap();
        drop(responder);
        std::thread::sleep(POLL_INTERVAL * 2);
        let found = find_host_on(
            ID,
            Duration::from_millis(400),
            &[Ipv4Addr::LOCALHOST],
            &[],
            port,
        )
        .unwrap();
        assert_eq!(found, None);
    }

    #[test]
    fn only_well_formed_queries_get_replies() {
        assert!(build_reply(&query(ID), ID, 1).is_some());
        assert!(build_reply(&query("987654321"), ID, 1).is_none());
        assert!(build_reply(b"short", ID, 1).is_none());
        let mut bad_magic = query(ID);
        bad_magic[0] = b'X';
        assert!(build_reply(&bad_magic, ID, 1).is_none());
        let mut long = query(ID);
        long.push(0);
        assert!(build_reply(&long, ID, 1).is_none());
    }

    #[test]
    fn replies_echo_the_query_and_carry_the_port() {
        let reply = build_reply(&query(ID), ID, 0x1234).unwrap();
        assert_eq!(reply.len(), REPLY_LEN);
        assert_eq!(&reply[..4], REPLY_MAGIC);
        assert_eq!(&reply[4..REQUEST_LEN], &query(ID)[4..]);
        assert_eq!(&reply[REQUEST_LEN..], &[0x12, 0x34]);
    }

    #[test]
    fn stray_replies_are_ignored() {
        // A "responder" that answers with the wrong nonce must not be believed.
        let liar = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = liar.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buffer = [0; 64];
            while let Ok((_, from)) = liar.recv_from(&mut buffer) {
                let mut reply = REPLY_MAGIC.to_vec();
                reply.extend_from_slice(ID.as_bytes());
                reply.extend_from_slice(&[0; NONCE_LEN]);
                reply.extend_from_slice(&[0, 80]);
                let _ = liar.send_to(&reply, from);
            }
        });
        let found = find_host_on(
            ID,
            Duration::from_millis(500),
            &[Ipv4Addr::LOCALHOST],
            &[],
            port,
        )
        .unwrap();
        assert_eq!(found, None);
    }
}
