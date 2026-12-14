//! LAN discovery over mDNS/DNS-SD (`_tablex._udp.local.`). Every peer both
//! advertises itself and browses for others, so devices can be reached by name.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

const SERVICE: &str = "_tablex._udp.local.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub name: String,
    /// "macOS" / "Windows".
    pub os: String,
    pub addr: SocketAddr,
    /// Short certificate fingerprint (pairing code).
    pub code: String,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    peers: Arc<Mutex<HashMap<String, Discovered>>>,
}

impl Discovery {
    pub fn start(name: &str, os: &str, port: u16, code: &str) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        // Instance names must be unique on the network: append the code.
        let instance = format!("{name} ({code})");
        let host = format!("{}.local.", sanitize(name));
        let props = [("name", name), ("os", os), ("code", code)];
        let info =
            ServiceInfo::new(SERVICE, &instance, &host, "", port, &props[..])?.enable_addr_auto();
        let own = info.get_fullname().to_string();
        daemon.register(info)?;

        let peers: Arc<Mutex<HashMap<String, Discovered>>> = Default::default();
        let events = daemon.browse(SERVICE)?;
        let map = peers.clone();
        std::thread::Builder::new()
            .name("tablex-mdns".into())
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(s) if s.get_fullname() != own => {
                            // Prefer IPv4 on a LAN: simpler and what users type.
                            let ip = s
                                .get_addresses_v4()
                                .into_iter()
                                .next()
                                .map(IpAddr::V4)
                                .or_else(|| {
                                    s.get_addresses().iter().next().map(|a| a.to_ip_addr())
                                });
                            let Some(ip) = ip else { continue };
                            let peer = Discovered {
                                name: s.get_property_val_str("name").unwrap_or("?").to_string(),
                                os: s.get_property_val_str("os").unwrap_or("").to_string(),
                                addr: SocketAddr::new(ip, s.get_port()),
                                code: s.get_property_val_str("code").unwrap_or("").to_string(),
                            };
                            map.lock()
                                .unwrap()
                                .insert(s.get_fullname().to_string(), peer);
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            map.lock().unwrap().remove(&fullname);
                        }
                        _ => {}
                    }
                }
            })
            .expect("spawn mdns thread");
        Ok(Self { daemon, peers })
    }

    /// Peers currently visible on the network, sorted by name.
    pub fn peers(&self) -> Vec<Discovered> {
        let mut v: Vec<_> = self.peers.lock().unwrap().values().cloned().collect();
        v.sort_by_key(|d| d.name.to_lowercase());
        v
    }

    /// Finds a peer by name or pairing code (case-insensitive).
    pub fn find(&self, query: &str) -> Option<Discovered> {
        let q = query.trim().to_lowercase();
        self.peers()
            .into_iter()
            .find(|p| p.name.to_lowercase() == q || p.code.to_lowercase() == q)
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() { "tablex".into() } else { s }
}
