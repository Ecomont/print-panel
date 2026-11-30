use crate::core::{local_ip, valid_serial};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SERVICE: &str = "urn:bambulab-com:device:3dprinter:1";
const PORTS: [u16; 2] = [2021, 1990];

fn announcement(packet: &[u8], sender: IpAddr) -> Option<String> {
    if !local_ip(sender) {
        return None;
    }
    let text = std::str::from_utf8(packet).ok()?;
    let mut lines = text.lines();
    let start = lines.next()?.trim().to_ascii_uppercase();
    if !(start.starts_with("NOTIFY ") || start.starts_with("HTTP/1.1 200")) {
        return None;
    }
    let mut serial = None;
    let mut printer = false;
    for (key, value) in lines.filter_map(|line| line.split_once(':')) {
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("usn") {
            let value = value
                .strip_prefix("uuid:")
                .unwrap_or(value)
                .split("::")
                .next()?
                .to_ascii_uppercase();
            if valid_serial(&value) {
                serial = Some(value);
            }
        } else if key.eq_ignore_ascii_case("nt") || key.eq_ignore_ascii_case("st") {
            printer |= value.eq_ignore_ascii_case(SERVICE);
        }
    }
    if printer { serial } else { None }
}

fn listener(port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.bind(&SockAddr::from(SocketAddrV4::new(
        Ipv4Addr::UNSPECIFIED,
        port,
    )))?;
    socket.set_nonblocking(true)?;
    let socket: UdpSocket = socket.into();
    let _ = socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED);
    Ok(socket)
}

#[derive(Default)]
struct Observations {
    wanted: BTreeSet<String>,
    candidates: BTreeMap<String, (IpAddr, Instant)>,
    query_pending: bool,
}

#[derive(Clone, Default)]
pub struct Discovery(Arc<Mutex<Observations>>);

impl Discovery {
    pub fn start() -> Self {
        let discovery = Self::default();
        let observations = Arc::downgrade(&discovery.0);
        thread::spawn(move || {
            let listeners: Vec<_> = PORTS
                .into_iter()
                .chain([0])
                .filter_map(|port| listener(port).ok())
                .collect();
            let mut last_query = None;
            let mut packet = [0; 4096];
            loop {
                let Some(handle) = observations.upgrade() else {
                    break;
                };
                let mut state = handle.lock().expect("discovery observations");
                if !state.wanted.is_empty() {
                    if state.query_pending
                        && last_query
                            .is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(15))
                    {
                        if let Some(socket) = listeners.last() {
                            for port in PORTS {
                                let request = format!(
                                    "M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{port}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {SERVICE}\r\n\r\n"
                                );
                                let _ = socket
                                    .send_to(request.as_bytes(), SocketAddrV4::new(GROUP, port));
                            }
                        }
                        state.query_pending = false;
                        last_query = Some(Instant::now());
                    }
                    for socket in &listeners {
                        for _ in 0..32 {
                            let Ok((length, sender)) = socket.recv_from(&mut packet) else {
                                break;
                            };
                            if let Some(serial) = announcement(&packet[..length], sender.ip())
                                && state.wanted.contains(&serial)
                            {
                                state
                                    .candidates
                                    .insert(serial, (sender.ip(), Instant::now()));
                            }
                        }
                    }
                }
                drop(state);
                drop(handle);
                thread::sleep(Duration::from_millis(500));
            }
        });
        discovery
    }

    pub fn watch(&self, serial: &str) {
        self.0
            .lock()
            .expect("discovery observations")
            .wanted
            .insert(serial.into());
    }
    pub fn unwatch(&self, serial: &str) {
        let mut state = self.0.lock().expect("discovery observations");
        state.wanted.remove(serial);
        state.candidates.remove(serial);
    }
    pub fn search(&self) {
        self.0.lock().expect("discovery observations").query_pending = true;
    }

    pub fn latest(&self, serial: &str) -> Option<IpAddr> {
        let state = self.0.lock().expect("discovery observations");
        let &(ip, seen) = state.candidates.get(serial)?;
        (seen.elapsed() < Duration::from_secs(90)).then_some(ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognises_bambu_only_and_uses_network_sender() {
        let packet = b"NOTIFY * HTTP/1.1\r\nNT: urn:bambulab-com:device:3dprinter:1\r\nUSN: FAKE000000000\r\nLocation: 192.168.1.5\r\n";
        assert_eq!(
            announcement(packet, "192.168.1.45".parse().unwrap()).as_deref(),
            Some("FAKE000000000")
        );
        assert!(announcement(packet, "8.8.8.8".parse().unwrap()).is_none());
        assert!(
            announcement(
                b"NOTIFY * HTTP/1.1\r\nNT: unrelated\r\nUSN: FAKE000000000\r\n",
                "192.168.1.45".parse().unwrap()
            )
            .is_none()
        );
    }
}
