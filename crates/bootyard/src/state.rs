//! State shared by the DHCP, TFTP and HTTP services: the clients seen and
//! their boot progress. With a [`Store`], machines and events are also kept
//! on disk for the admin UI.

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use arc_swap::ArcSwap;

use serde::Serialize;

use crate::arch::Arch;
use crate::config::Config;
use crate::net::Iface;
use crate::store::Store;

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

/// A request to rebind the boot services with a new configuration; the
/// answer says whether it worked (on failure the old one keeps running).
pub type Reload = (
    Arc<Config>,
    tokio::sync::oneshot::Sender<Result<(), String>>,
);

pub struct Shared {
    cfg: ArcSwap<Config>,
    iface: ArcSwap<Iface>,
    library: ArcSwap<crate::library::Library>,
    /// The file settings are saved to (None in tests and `check`).
    pub cfg_path: Option<PathBuf>,
    /// Persistent machines and events (None in tests and `check`).
    pub store: Option<Arc<Store>>,
    /// Boot service paused from the UI: no boot answers until resumed.
    paused: AtomicBool,
    reload: OnceLock<tokio::sync::mpsc::Sender<Reload>>,
    inner: Mutex<Inner>,
}

/// Whether going from `a` to `b` needs the boot services rebound (new
/// interface, ports, DHCP or TFTP settings, or ISO folder).
pub fn needs_rebind(a: &Config, b: &Config) -> bool {
    a.interface != b.interface
        || a.address != b.address
        || a.http_port != b.http_port
        || a.nbd_port != b.nbd_port
        || a.windows.smb_port != b.windows.smb_port
        || a.dhcp != b.dhcp
        || a.tftp != b.tftp
        || a.iso_dir != b.iso_dir
}

fn new_library(cfg: &Config, iface: Iface) -> crate::library::Library {
    let (server, http_port, nbd_port) = (iface.addr, cfg.http_port, cfg.nbd_port);
    crate::library::Library::new(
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
    )
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Shared {
    pub fn new(cfg: Config, iface: Iface) -> Self {
        let library = Arc::new(new_library(&cfg, iface));
        Shared {
            cfg: ArcSwap::from_pointee(cfg),
            iface: ArcSwap::from_pointee(iface),
            library: ArcSwap::new(library),
            cfg_path: None,
            store: None,
            paused: AtomicBool::new(false),
            reload: OnceLock::new(),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The configuration in use now.
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.load_full()
    }

    /// The boot interface now.
    pub fn iface(&self) -> Iface {
        **self.iface.load()
    }

    /// The image library now (replaced when the address, ports or ISO
    /// folder change, since the images embed them).
    pub fn library(&self) -> Arc<crate::library::Library> {
        self.library.load_full()
    }

    pub fn with_cfg_path(mut self, p: PathBuf) -> Self {
        self.cfg_path = Some(p);
        self
    }

    /// Called by the service supervisor, which handles rebinds.
    pub fn set_reloader(&self, tx: tokio::sync::mpsc::Sender<Reload>) {
        let _ = self.reload.set(tx);
    }

    /// Switches to `cfg` and `iface` (the supervisor, after binding).
    pub fn install(&self, cfg: Arc<Config>, iface: Iface) {
        let old = self.cfg();
        let lib_changed = old.iso_dir != cfg.iso_dir
            || old.http_port != cfg.http_port
            || old.nbd_port != cfg.nbd_port
            || self.iface().addr != iface.addr;
        if lib_changed {
            self.library.store(Arc::new(new_library(&cfg, iface)));
        }
        self.iface.store(Arc::new(iface));
        self.cfg.store(cfg);
    }

    /// Applies a new configuration: rebinds the services when needed (see
    /// [`needs_rebind`]), otherwise switches at once.
    pub async fn apply(&self, cfg: Config) -> Result<(), String> {
        let cfg = Arc::new(cfg);
        if !needs_rebind(&self.cfg(), &cfg) {
            self.cfg.store(cfg);
            return Ok(());
        }
        let tx = self
            .reload
            .get()
            .ok_or("network settings can't be changed while running this way")?;
        let (otx, orx) = tokio::sync::oneshot::channel();
        tx.send((cfg, otx))
            .await
            .map_err(|_| "the boot services are stopping".to_string())?;
        orx.await
            .map_err(|_| "the boot services are stopping".to_string())?
    }

    /// Whether boot requests are answered now.
    pub fn may_boot(&self) -> bool {
        !self.paused()
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Pauses or resumes booting; kept across restarts in the state folder.
    pub fn set_paused(&self, p: bool) {
        self.paused.store(p, Ordering::Relaxed);
        let f = self.cfg().state_dir.join("paused");
        let r = if p {
            std::fs::write(&f, b"paused from the admin UI\n")
        } else {
            std::fs::remove_file(&f).or_else(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(e)
                }
            })
        };
        if let Err(e) = r {
            tracing::warn!("{}: {e}", f.display());
        }
    }

    /// Reads the paused flag left by a previous run.
    pub fn load_paused(&self) {
        let p = self.cfg().state_dir.join("paused").exists();
        self.paused.store(p, Ordering::Relaxed);
        if p {
            tracing::warn!("boot service paused (resume it in the admin UI)");
        }
    }

    /// Also records machines and events in `store`.
    pub fn with_store(mut self, store: Arc<Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// The image this machine boots by default when set in the admin UI.
    pub fn machine_default(&self, mac: &Mac) -> Option<String> {
        let store = self.store.as_ref()?;
        match store.machine_default(&mac_str(mac)) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("reading machine default: {e}");
                None
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a step of a client's boot.
    pub fn event(&self, mac: Option<Mac>, ip: Option<Ipv4Addr>, stage: &str, detail: String) {
        let at = now();
        // Details can come from clients: no line breaks into logs.
        let detail: String = detail
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(300)
            .collect();
        let mut g = self.lock();
        // The client's MAC, when known or found by its address.
        let known = match (mac, ip) {
            (Some(m), _) => Some(mac_str(&m)),
            (None, Some(ip)) => g
                .clients
                .values()
                .find(|c| c.ip == Some(ip))
                .map(|c| c.mac.clone()),
            (None, None) => None,
        };
        let client = match (&known, ip) {
            (Some(m), _) => m.clone(),
            (None, Some(ip)) => ip.to_string(),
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
            client: client.clone(),
            stage: stage.into(),
            detail: detail.clone(),
        });
        while g.events.len() > MAX_EVENTS {
            g.events.pop_front();
        }
        // The database write happens outside the lock.
        drop(g);
        if let Some(store) = &self.store {
            // A failing database must never stop a boot: log and go on.
            let ip = ip.map(|i| i.to_string());
            if let Err(e) = store.record_event(
                at as i64,
                &client,
                known.as_deref(),
                ip.as_deref(),
                stage,
                &detail,
            ) {
                tracing::warn!("recording boot event: {e}");
            }
        }
    }

    pub fn note_client(&self, mac: Mac, arch: Option<Arch>, hostname: Option<String>) {
        if let Some(store) = &self.store
            && let Err(e) = store.note_machine(
                &mac_str(&mac),
                now() as i64,
                arch.map(|a| a.to_string()).as_deref(),
                hostname.as_deref(),
            )
        {
            tracing::warn!("recording machine: {e}");
        }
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

    fn shared() -> Shared {
        Shared::new(
            Config::parse("interface = \"lo\"").unwrap(),
            Iface {
                index: 1,
                addr: Ipv4Addr::new(10, 99, 0, 1),
                netmask: Ipv4Addr::new(255, 255, 255, 0),
            },
        )
    }

    #[test]
    fn events_and_machines_are_persisted() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let s = shared().with_store(store.clone());
        let m = parse_mac("bc:24:11:1f:be:79").unwrap();
        let ip = Ipv4Addr::new(10, 99, 0, 50);
        s.note_client(m, Some(Arch::X64Efi), Some("lab".into()));
        s.event(Some(m), Some(ip), "dhcp-ack", "x".into());
        // Later stages that only know the address are matched to the MAC.
        s.event(None, Some(ip), "nbd-attach", "a.iso".into());
        s.event(None, Some(Ipv4Addr::new(10, 99, 0, 77)), "tftp", "y".into());
        let mac = mac_str(&m);
        let row = store.machine(&mac).unwrap().unwrap();
        assert_eq!(row.arch.as_deref(), Some("UEFI x64"));
        assert_eq!(row.last_ip.as_deref(), Some("10.99.0.50"));
        assert_eq!(row.last_stage, "nbd-attach");
        assert_eq!(store.event_count(Some(&mac)).unwrap(), 2);
        assert_eq!(store.event_count(Some("10.99.0.77")).unwrap(), 1);
        // The in-memory views still work.
        assert_eq!(s.events(10).len(), 3);
        assert_eq!(s.clients()[0].mac, mac);
        assert_eq!(s.machine_default(&m), None);
        store.set_machine_default(&mac, Some("a.iso")).unwrap();
        assert_eq!(s.machine_default(&m).as_deref(), Some("a.iso"));
    }
}
