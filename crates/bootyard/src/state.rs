//! State shared by the DHCP, TFTP and HTTP services: the clients seen and
//! their boot progress.

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::Mutex;

use serde::Serialize;

use crate::arch::Arch;
use crate::config::Config;
use crate::net::Iface;

pub type Mac = [u8; 6];

pub fn mac_str(m: &Mac) -> String {
    m.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn parse_mac(s: &str) -> Option<Mac> {
    let mut m = [0u8; 6];
    let mut parts = s.split([':', '-']);
    for b in &mut m {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(m)
}

#[derive(Debug, Clone, Serialize)]
pub struct Client {
    pub mac: String,
    pub arch: Option<Arch>,
    pub ip: Option<Ipv4Addr>,
    pub hostname: Option<String>,
    pub last_seen: u64,
    pub last_stage: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub at: u64,
    pub client: String,
    pub stage: String,
    pub detail: String,
}

const MAX_EVENTS: usize = 2000;

#[derive(Default)]
struct Inner {
    clients: HashMap<Mac, Client>,
    /// Architecture by client address, learned from DHCP and from the first
    /// TFTP file (the shim then asks for a fixed `/ipxe.efi`).
    ip_arch: HashMap<Ipv4Addr, Arch>,
    events: VecDeque<Event>,
}

pub struct Shared {
    pub cfg: Config,
    pub iface: Iface,
    pub library: std::sync::Arc<crate::library::Library>,
    inner: Mutex<Inner>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Shared {
    pub fn new(cfg: Config, iface: Iface) -> Self {
        let (server, http_port, nbd_port) = (iface.addr, cfg.http_port, cfg.nbd_port);
        let library = std::sync::Arc::new(crate::library::Library::new(
            cfg.iso_dir.clone(),
            std::sync::Arc::new(move |rel: &str, a: &crate::iso::Analysis| {
                // Only x86-64 has a hook build so far.
                if !a.bios && !a.efi.contains(&crate::arch::Arch::X64Efi) {
                    return Vec::new();
                }
                crate::hook::cpio(&crate::hook::HookConfig {
                    server,
                    http_port,
                    nbd_port,
                    export: rel,
                })
            }),
        ));
        Shared {
            cfg,
            iface,
            library,
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a step of a client's boot.
    pub fn event(&self, mac: Option<Mac>, ip: Option<Ipv4Addr>, stage: &str, detail: String) {
        let at = now();
        let mut g = self.lock();
        let client = match (mac, ip) {
            (Some(m), _) => mac_str(&m),
            (None, Some(ip)) => g
                .clients
                .values()
                .find(|c| c.ip == Some(ip))
                .map(|c| c.mac.clone())
                .unwrap_or_else(|| ip.to_string()),
            (None, None) => "?".into(),
        };
        if let Some(m) = mac {
            let c = g.clients.entry(m).or_insert_with(|| Client {
                mac: mac_str(&m),
                arch: None,
                ip: None,
                hostname: None,
                last_seen: at,
                last_stage: String::new(),
            });
            c.last_seen = at;
            c.last_stage = stage.to_string();
            if ip.is_some() {
                c.ip = ip;
            }
        }
        tracing::info!(client = %client, stage, "{detail}");
        g.events.push_back(Event {
            at,
            client,
            stage: stage.into(),
            detail,
        });
        while g.events.len() > MAX_EVENTS {
            g.events.pop_front();
        }
    }

    pub fn note_client(&self, mac: Mac, arch: Option<Arch>, hostname: Option<String>) {
        let mut g = self.lock();
        let c = g.clients.entry(mac).or_insert_with(|| Client {
            mac: mac_str(&mac),
            arch: None,
            ip: None,
            hostname: None,
            last_seen: now(),
            last_stage: String::new(),
        });
        if arch.is_some() {
            c.arch = arch;
        }
        if hostname.is_some() {
            c.hostname = hostname;
        }
    }

    pub fn set_ip_arch(&self, ip: Ipv4Addr, arch: Arch) {
        self.lock().ip_arch.insert(ip, arch);
    }

    pub fn ip_arch(&self, ip: Ipv4Addr) -> Option<Arch> {
        self.lock().ip_arch.get(&ip).copied()
    }

    pub fn clients(&self) -> Vec<Client> {
        let mut v: Vec<Client> = self.lock().clients.values().cloned().collect();
        v.sort_by_key(|c| std::cmp::Reverse(c.last_seen));
        v
    }

    pub fn events(&self, limit: usize) -> Vec<Event> {
        let g = self.lock();
        g.events.iter().rev().take(limit).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs() {
        let m = parse_mac("bc:24:11:1f:BE:79").unwrap();
        assert_eq!(mac_str(&m), "bc:24:11:1f:be:79");
        assert_eq!(parse_mac("bc-24-11-1f-be-79"), Some(m));
        assert!(parse_mac("bc:24:11").is_none());
        assert!(parse_mac("bc:24:11:1f:be:79:00").is_none());
        assert!(parse_mac("zz:24:11:1f:be:79").is_none());
    }
}
