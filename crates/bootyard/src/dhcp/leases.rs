//! Address pool for full mode, saved to `<state_dir>/leases.json`.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub type Mac = [u8; 6];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// Offered, not yet requested.
    Offered,
    Bound,
    /// A client said someone else uses it (DHCPDECLINE).
    Declined,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub ip: Ipv4Addr,
    pub mac: Mac,
    pub state: State,
    pub expires: u64,
}

const OFFER_HOLD: u64 = 60;
const DECLINE_HOLD: u64 = 600;

pub struct Pool {
    first: u32,
    last: u32,
    server: Ipv4Addr,
    leases: HashMap<Ipv4Addr, Lease>,
    file: Option<PathBuf>,
}

impl Pool {
    pub fn new(range: [Ipv4Addr; 2], server: Ipv4Addr, file: Option<PathBuf>) -> Self {
        let mut p = Pool {
            first: range[0].into(),
            last: range[1].into(),
            server,
            leases: HashMap::new(),
            file,
        };
        if let Some(f) = &p.file
            && let Ok(text) = std::fs::read_to_string(f)
            && let Ok(list) = serde_json::from_str::<Vec<Lease>>(&text)
        {
            for l in list {
                if p.in_range(l.ip) && l.state == State::Bound {
                    p.leases.insert(l.ip, l);
                }
            }
        }
        p
    }

    pub fn in_range(&self, ip: Ipv4Addr) -> bool {
        (self.first..=self.last).contains(&u32::from(ip))
    }

    fn usable(&self, ip: Ipv4Addr, mac: &Mac, now: u64) -> bool {
        self.in_range(ip)
            && ip != self.server
            && self
                .leases
                .get(&ip)
                .is_none_or(|l| l.expires <= now || (l.mac == *mac && l.state != State::Declined))
    }

    /// The address this client holds (bound or offered, not expired).
    pub fn current(&self, mac: &Mac, now: u64) -> Option<Ipv4Addr> {
        self.leases
            .values()
            .filter(|l| l.mac == *mac && l.state != State::Declined && l.expires > now)
            .map(|l| l.ip)
            .next()
    }

    /// Picks an address to offer: the client's current one, then the one it
    /// asks for, then the first free one (expired leases are reused last).
    pub fn offer(&mut self, mac: &Mac, wanted: Option<Ipv4Addr>, now: u64) -> Option<Ipv4Addr> {
        let ip = self
            .current(mac, now)
            .or_else(|| wanted.filter(|w| self.usable(*w, mac, now)))
            .or_else(|| {
                (self.first..=self.last)
                    .map(Ipv4Addr::from)
                    .find(|ip| !self.leases.contains_key(ip) && *ip != self.server)
            })
            .or_else(|| {
                (self.first..=self.last)
                    .map(Ipv4Addr::from)
                    .find(|ip| self.usable(*ip, mac, now))
            })?;
        let bound = self
            .leases
            .get(&ip)
            .is_some_and(|l| l.mac == *mac && l.state == State::Bound && l.expires > now);
        if !bound {
            self.leases.insert(
                ip,
                Lease {
                    ip,
                    mac: *mac,
                    state: State::Offered,
                    expires: now + OFFER_HOLD,
                },
            );
        }
        Some(ip)
    }

    /// Confirms `ip` for `mac` if it may have it.
    pub fn bind(&mut self, mac: &Mac, ip: Ipv4Addr, lease_secs: u32, now: u64) -> bool {
        if !self.usable(ip, mac, now) {
            return false;
        }
        // One address per client.
        self.leases.retain(|a, l| l.mac != *mac || *a == ip);
        self.leases.insert(
            ip,
            Lease {
                ip,
                mac: *mac,
                state: State::Bound,
                expires: now + u64::from(lease_secs),
            },
        );
        self.save();
        true
    }

    pub fn release(&mut self, mac: &Mac, ip: Ipv4Addr) {
        if self.leases.get(&ip).is_some_and(|l| l.mac == *mac) {
            self.leases.remove(&ip);
            self.save();
        }
    }

    /// The client chose another server: forget our offer.
    pub fn forget_offer(&mut self, mac: &Mac) {
        self.leases
            .retain(|_, l| !(l.mac == *mac && l.state == State::Offered));
    }

    pub fn decline(&mut self, ip: Ipv4Addr, now: u64) {
        if self.in_range(ip) {
            self.leases.insert(
                ip,
                Lease {
                    ip,
                    mac: [0; 6],
                    state: State::Declined,
                    expires: now + DECLINE_HOLD,
                },
            );
        }
    }

    pub fn leases(&self) -> Vec<Lease> {
        let mut v: Vec<Lease> = self.leases.values().cloned().collect();
        v.sort_by_key(|l| u32::from(l.ip));
        v
    }

    fn save(&self) {
        let Some(f) = &self.file else { return };
        let bound: Vec<Lease> = self
            .leases()
            .into_iter()
            .filter(|l| l.state == State::Bound)
            .collect();
        let tmp = f.with_extension("json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(&bound)
            && std::fs::write(&tmp, text).is_ok()
        {
            let _ = std::fs::rename(&tmp, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Mac = [1, 1, 1, 1, 1, 1];
    const B: Mac = [2, 2, 2, 2, 2, 2];

    fn pool() -> Pool {
        Pool::new(
            [Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 3)],
            Ipv4Addr::new(10, 0, 0, 1),
            None,
        )
    }

    #[test]
    fn offers_skip_server_and_are_stable() {
        let mut p = pool();
        let ip = p.offer(&A, None, 0).unwrap();
        assert_eq!(ip, Ipv4Addr::new(10, 0, 0, 2));
        assert_eq!(p.offer(&A, None, 1), Some(ip));
        assert_eq!(p.offer(&B, None, 1), Some(Ipv4Addr::new(10, 0, 0, 3)));
        // Pool exhausted for a third client.
        assert_eq!(p.offer(&[3; 6], None, 1), None);
    }

    #[test]
    fn bind_and_conflicts() {
        let mut p = pool();
        let ip = p.offer(&A, None, 0).unwrap();
        assert!(p.bind(&A, ip, 3600, 0));
        assert!(!p.bind(&B, ip, 3600, 0));
        // Wanted address honoured when free.
        assert_eq!(
            p.offer(&B, Some(Ipv4Addr::new(10, 0, 0, 3)), 0),
            Some(Ipv4Addr::new(10, 0, 0, 3))
        );
        // Expired leases are reusable.
        assert!(p.bind(&B, ip, 60, 4000));
    }

    #[test]
    fn offers_expire_and_declines_block() {
        let mut p = pool();
        let ip = p.offer(&A, None, 0).unwrap();
        assert_eq!(p.offer(&B, Some(ip), 30), Some(Ipv4Addr::new(10, 0, 0, 3)));
        p.decline(Ipv4Addr::new(10, 0, 0, 3), 30);
        assert!(!p.bind(&B, Ipv4Addr::new(10, 0, 0, 3), 60, 31));
        assert_eq!(p.offer(&B, None, 100), Some(ip)); // A's offer expired
    }

    #[test]
    fn persistence() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("leases.json");
        let range = [Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 3)];
        let server = Ipv4Addr::new(10, 0, 0, 1);
        let mut p = Pool::new(range, server, Some(f.clone()));
        let ip = p.offer(&A, None, 0).unwrap();
        assert!(p.bind(&A, ip, 3600, 0));
        let p2 = Pool::new(range, server, Some(f));
        assert_eq!(p2.current(&A, 10), Some(ip));
    }
}
