//! Template structs. askama escapes every `{{ }}` value for HTML.

use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

use super::{Authed, Flash};

pub struct Layout {
    pub title: &'static str,
    pub user: String,
    pub initial: String,
    pub csrf: String,
    pub active: &'static str,
    pub flash: Option<Flash>,
    pub version: &'static str,
    /// Admin login enabled (shows sign-out and password).
    pub auth: bool,
}

impl Layout {
    pub fn new(st: &super::AppState, sess: &Authed, active: &'static str) -> Self {
        Self {
            title: match active {
                "dashboard" => "Home",
                "images" => "Images",
                "machines" => "Machines",
                "events" => "Boot events",
                "settings" => "Settings",
                _ => "bootyard",
            },
            user: sess.session.username.clone(),
            initial: sess
                .session
                .username
                .chars()
                .next()
                .unwrap_or('?')
                .to_string(),
            csrf: sess.session.csrf.clone(),
            active,
            auth: st.boot.cfg().ui.auth,
            flash: st.take_flash(sess),
            version: env!("CARGO_PKG_VERSION"),
        }
    }
}

pub fn render<T: Template>(t: &T) -> Response {
    render_status(StatusCode::OK, t)
}

pub fn render_status<T: Template>(status: StatusCode, t: &T) -> Response {
    match t.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => super::server_error(e),
    }
}

#[derive(Template)]
#[template(path = "setup.html", whitespace = "minimize")]
pub struct SetupPage {
    pub csrf: String,
    pub username: String,
    pub error: Option<String>,
    pub token_path: String,
}

#[derive(Template)]
#[template(path = "login.html", whitespace = "minimize")]
pub struct LoginPage {
    pub csrf: String,
    pub username: String,
    pub error: Option<String>,
}

/// A boot event as shown in tables.
pub struct EventView {
    pub at: String,
    pub ago: String,
    /// The machine's name, or its MAC or address.
    pub who: String,
    /// The MAC, when the client is a known machine (for the link).
    pub mac: Option<String>,
    pub label: String,
    /// Badge class: "ok", "bad", "warn", "blue" or "".
    pub tone: &'static str,
    pub stage: String,
    pub detail: String,
}

#[derive(Template)]
#[template(path = "live.html", whitespace = "minimize")]
pub struct LiveFragment {
    pub events: Vec<EventView>,
    pub page: i64,
    pub pages: i64,
}

#[derive(Template)]
#[template(path = "machines_table.html", whitespace = "minimize")]
pub struct MachinesFragment {
    pub rows: Vec<MachineRow>,
}

#[derive(Template)]
#[template(path = "dashboard.html", whitespace = "minimize")]
pub struct DashboardPage {
    pub l: Layout,
    pub paused: bool,
    // Boot server
    pub server_ip: String,
    pub nic: String,
    pub prefix: u32,
    pub http_port: u16,
    pub nbd_port: u16,
    pub smb_port: u16,
    // DHCP
    pub dhcp_mode: &'static str,
    pub dhcp_note: &'static str,
    pub dhcp_kv: Vec<(&'static str, String)>,
    // Images
    pub ready: usize,
    pub kinds: String,
    pub copying: usize,
    pub failed: usize,
    pub default_image: String,
    pub timeout: String,
    // Machines
    pub machines_today: i64,
    pub machines_total: usize,
    pub machines_active: i64,
    pub last_boot: Option<(String, String)>,
    /// Rendered `MachinesFragment` and `LiveFragment` (also served alone
    /// for polling).
    pub machines_html: String,
    pub live_html: String,
}

pub struct ImageRow {
    pub name: String,
    pub folder: String,
    pub size: String,
    pub kind: String,
    /// The Linux family (how it finds its root), if known.
    pub family: String,
    pub firmware: String,
    /// Why Secure Boot must be off, or "" (fine, or no UEFI).
    pub secure_boot: String,
    pub sb_ok: bool,
    /// "ready", "copying" or "failed".
    pub status: &'static str,
    pub reason: String,
}

#[derive(Template)]
#[template(path = "images.html", whitespace = "minimize")]
pub struct ImagesPage {
    pub l: Layout,
    pub rows: Vec<ImageRow>,
    pub iso_dir: String,
    pub total_size: String,
}

pub struct MachineRow {
    pub mac: String,
    pub name: String,
    pub hostname: String,
    pub arch: String,
    pub ip: String,
    pub last_seen: String,
    pub last_stage: String,
    pub default_image: String,
}

pub struct Choice {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Template)]
#[template(path = "machine.html", whitespace = "minimize")]
pub struct MachinePage {
    pub l: Layout,
    pub mac: String,
    pub name: String,
    pub note: String,
    pub hostname: String,
    pub arch: String,
    pub ip: String,
    pub first_seen: String,
    pub last_seen: String,
    pub last_seen_ago: String,
    pub last_stage: String,
    pub global_default: String,
    pub defaults: Vec<Choice>,
    pub images: Vec<Choice>,
    pub next_boot: Option<String>,
    pub events: Vec<EventView>,
    pub error: Option<String>,
}

#[derive(Template)]
#[template(path = "events.html", whitespace = "minimize")]
pub struct EventsPage {
    pub l: Layout,
    pub events: Vec<EventView>,
    pub clients: Vec<Choice>,
    pub client_enc: String,
    pub quiet: bool,
    pub page: i64,
    pub pages: i64,
    pub total: i64,
}

pub struct AuditRow {
    pub at: String,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub ip: String,
}

/// `YYYY-MM-DD HH:MM:SS UTC`.
pub fn fmt_time(t: i64) -> String {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// "12 s ago", "5 min ago", "3 h ago", "2 d ago".
pub fn ago(t: i64, now: i64) -> String {
    let d = (now - t).max(0);
    match d {
        0..60 => format!("{d} s ago"),
        60..3600 => format!("{} min ago", d / 60),
        3600..86_400 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86_400),
    }
}

/// Sizes in binary units: "4.7 GiB".
pub fn fmt_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

pub fn urlenc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// A readable label for a boot stage, and its badge tone.
pub fn stage_label(stage: &str, detail: &str) -> (String, &'static str) {
    let s = |t: &str| t.to_string();
    match stage {
        "dhcp-offer" | "dhcp-ack" | "pxe-ack" => (s("DHCP"), ""),
        "dhcp-lease" => (s("address lease"), ""),
        "dhcp-nak" => (s("DHCP refused"), "warn"),
        "tftp" => (s("TFTP"), ""),
        "upgrade" => (s("iPXE upgraded"), ""),
        "script" => (s("iPXE menu"), "blue"),
        "menu" => (s("menu shown"), "blue"),
        "boot" if detail.is_empty() => (s("booting"), "blue"),
        "boot" => (format!("booting {detail}"), "blue"),
        "local" => (s("booting from disk"), "blue"),
        "hook-net" => (s("network up"), ""),
        "nbd-attach" => (s("disk connected"), ""),
        "hook-nbd" => (s("ISO attached"), "ok"),
        "hook-nbd-failed" => (s("ISO attach failed"), "bad"),
        "win-boot" => (s("Windows PE"), "blue"),
        "agent-start" => (s("Windows agent started"), ""),
        "agent-waiting-smb" => (s("waiting for the SMB share"), "warn"),
        "agent-smb-failed" => (s("SMB share failed"), "bad"),
        "agent-iso" => (s("ISO mounted"), "ok"),
        "agent-iso-failed" => (s("ISO mount failed"), "bad"),
        "agent-no-setup" => (s("no Windows Setup on the ISO"), "bad"),
        "setup-start" => (s("Windows Setup"), "ok"),
        "setup-exit" => (s("Windows Setup ended"), ""),
        "failed" => (s("boot failed"), "bad"),
        other => (other.to_string(), ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(fmt_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(fmt_time(951_782_405), "2000-02-29 00:00:05 UTC");
        assert_eq!(urlenc("/a b"), "%2Fa%20b");
        assert_eq!(ago(100, 112), "12 s ago");
        assert_eq!(ago(0, 7200), "2 h ago");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(5 * 1024 * 1024 * 1024 + 1), "5.0 GiB");
        assert_eq!(stage_label("boot", "a.iso").0, "booting a.iso");
        assert_eq!(stage_label("hook-nbd", "").0, "ISO attached");
        assert_eq!(stage_label("failed", "").1, "bad");
        assert_eq!(stage_label("new-stage", "").0, "new-stage");
    }
}
