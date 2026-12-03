//! `/etc/bootyard/config.toml`.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_PATH: &str = "/etc/bootyard/config.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Network interface to serve, e.g. "eth1".
    pub interface: String,
    /// The address clients use to reach this server. Default: the
    /// interface's first IPv4 address.
    #[serde(default)]
    pub address: Option<Ipv4Addr>,
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    #[serde(default = "default_nbd_port")]
    pub nbd_port: u16,
    #[serde(default = "default_iso_dir")]
    pub iso_dir: PathBuf,
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    #[serde(default)]
    pub dhcp: Dhcp,
    #[serde(default)]
    pub menu: Menu,
    #[serde(default)]
    pub windows: Windows,
    #[serde(default)]
    pub ui: Ui,
}

/// The admin web UI.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    /// Address and port of the admin UI (HTTPS).
    #[serde(default = "default_ui_listen")]
    pub listen: SocketAddr,
    /// Serve plain HTTP instead of HTTPS: only for tests, or behind a
    /// reverse proxy that does TLS.
    #[serde(default)]
    pub insecure_http: bool,
    /// Require an admin login. Off by default: anyone who can reach the UI
    /// can use it (forms are still protected against cross-site requests).
    #[serde(default)]
    pub auth: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            listen: default_ui_listen(),
            insecure_http: false,
            auth: false,
        }
    }
}

fn default_ui_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 8443))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Windows {
    /// Port of the read-only SMB share Windows PE reads the ISO from.
    #[serde(default = "default_smb_port")]
    pub smb_port: u16,
    /// Skip Windows 11's TPM, Secure Boot and RAM checks and the online
    /// account requirement during Setup. Off unless you turn it on.
    #[serde(default)]
    pub bypass_win11: bool,
    /// An answer file (autounattend.xml) for unattended Windows installs.
    #[serde(default)]
    pub unattend: Option<PathBuf>,
}

impl Default for Windows {
    fn default() -> Self {
        Windows {
            smb_port: default_smb_port(),
            bypass_win11: false,
            unattend: None,
        }
    }
}

fn default_smb_port() -> u16 {
    445
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DhcpMode {
    /// A complete DHCP server for the network (nothing else hands out
    /// addresses there).
    Full,
    /// Only adds boot information next to the network's existing DHCP
    /// server (proxyDHCP).
    #[default]
    Proxy,
    /// No DHCP: the existing server points clients here itself.
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dhcp {
    #[serde(default)]
    pub mode: DhcpMode,
    /// Full mode: first and last address to hand out.
    #[serde(default)]
    pub range: Option<[Ipv4Addr; 2]>,
    /// Full mode: subnet mask (default: the interface's).
    #[serde(default)]
    pub netmask: Option<Ipv4Addr>,
    #[serde(default)]
    pub router: Option<Ipv4Addr>,
    #[serde(default)]
    pub dns: Vec<Ipv4Addr>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default = "default_lease")]
    pub lease_secs: u32,
}

impl Default for Dhcp {
    fn default() -> Self {
        Dhcp {
            mode: DhcpMode::default(),
            range: None,
            netmask: None,
            router: None,
            dns: Vec::new(),
            domain: None,
            lease_secs: default_lease(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Menu {
    /// Seconds before the default entry boots; 0 waits forever.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u32,
    /// "local" (boot from disk) or the path of an ISO under iso_dir.
    #[serde(default = "default_entry")]
    pub default: String,
}

impl Default for Menu {
    fn default() -> Self {
        Menu {
            timeout_secs: default_timeout(),
            default: default_entry(),
        }
    }
}

fn default_http_port() -> u16 {
    80
}
fn default_nbd_port() -> u16 {
    10809
}
fn default_iso_dir() -> PathBuf {
    PathBuf::from("/srv/bootyard/iso")
}
fn default_state_dir() -> PathBuf {
    PathBuf::from("/var/lib/bootyard")
}
fn default_lease() -> u32 {
    3600
}
fn default_timeout() -> u32 {
    10
}
fn default_entry() -> String {
    "local".into()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.validate()?;
        Ok(c)
    }

    fn validate(&self) -> Result<(), String> {
        if self.interface.is_empty() {
            return Err("interface must be set".into());
        }
        if self.dhcp.mode == DhcpMode::Full {
            let Some([a, b]) = self.dhcp.range else {
                return Err("dhcp.mode = \"full\" needs dhcp.range = [\"first\", \"last\"]".into());
            };
            if u32::from(a) > u32::from(b) {
                return Err("dhcp.range: the first address is after the last".into());
            }
            if u32::from(b) - u32::from(a) > 65_535 {
                return Err("dhcp.range: at most 65536 addresses".into());
            }
        }
        if !(60..=7 * 86_400).contains(&self.dhcp.lease_secs) {
            return Err("dhcp.lease_secs must be between 60 and 604800".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_is_proxy() {
        let c = Config::parse("interface = \"eth0\"").unwrap();
        assert_eq!(c.dhcp.mode, DhcpMode::Proxy);
        assert_eq!(c.http_port, 80);
        assert_eq!(c.menu.default, "local");
        assert_eq!(c.ui.listen.to_string(), "0.0.0.0:8443");
        assert!(!c.ui.insecure_http);
        let c = Config::parse(
            "interface = \"eth0\"\n[ui]\nlisten = \"127.0.0.1:9000\"\ninsecure_http = true",
        )
        .unwrap();
        assert_eq!(c.ui.listen.port(), 9000);
        assert!(c.ui.insecure_http);
        assert!(Config::parse("interface = \"eth0\"\n[ui]\nport = 1").is_err());
    }

    #[test]
    fn full_needs_range() {
        assert!(Config::parse("interface = \"eth0\"\n[dhcp]\nmode = \"full\"").is_err());
        let c = Config::parse(
            "interface = \"eth1\"\n[dhcp]\nmode = \"full\"\nrange = [\"10.0.0.100\", \"10.0.0.150\"]\nrouter = \"10.0.0.1\"\ndns = [\"10.0.0.1\"]",
        )
        .unwrap();
        assert_eq!(c.dhcp.range.unwrap()[1], Ipv4Addr::new(10, 0, 0, 150));
        assert!(
            Config::parse("interface = \"eth1\"\n[dhcp]\nmode = \"full\"\nrange = [\"10.0.0.9\", \"10.0.0.1\"]")
                .is_err()
        );
    }

    #[test]
    fn unknown_keys_are_errors() {
        assert!(Config::parse("interface = \"eth0\"\nlisten = 1").is_err());
    }
}
