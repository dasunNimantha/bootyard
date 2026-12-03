//! Settings: network, boot menu, Windows and access, edited in the UI and
//! saved to `config.toml` (keeping its comments), applied without a restart.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path as FsPath, PathBuf};

use askama::Template;
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};

use super::views::{AuditRow, Choice, Layout, fmt_time, render};
use super::{Authed, ClientIp, Flash, Shared, auth, field, form_pairs, go, server_error};
use crate::config::{Config, DhcpMode, parse_cidr};
use crate::config_edit::{self, Change};

pub const TABS: [(&str, &str); 5] = [
    ("network", "Network"),
    ("boot", "Boot menu"),
    ("windows", "Windows"),
    ("access", "Access"),
    ("audit", "Audit log"),
];

#[derive(Template)]
#[template(path = "settings.html", whitespace = "minimize")]
pub struct SettingsPage {
    pub l: Layout,
    pub tab: &'static str,
    pub tabs: Vec<(&'static str, &'static str)>,
    /// Settings can be saved (bootyard runs from a config file).
    pub editable: bool,
    pub cfg_path: String,
    // Network
    pub server_ips: Vec<Choice>,
    pub dhcp_mode: &'static str,
    pub range_first: String,
    pub range_last: String,
    pub netmask: String,
    pub netmask_auto: String,
    pub router: String,
    pub dns: String,
    pub domain: String,
    pub lease_secs: u32,
    pub http_port: u16,
    pub nbd_port: u16,
    pub smb_port: u16,
    pub tftp_timeout: u64,
    pub tftp_retries: u32,
    pub tftp_blksize: usize,
    // Boot menu
    pub defaults: Vec<Choice>,
    pub timeout_secs: u32,
    // Windows
    pub bypass_hw: bool,
    pub bypass_nro: bool,
    pub answers: Vec<Choice>,
    pub answer_files: Vec<String>,
    // Access
    pub auth: bool,
    pub has_admin: bool,
    pub session_hours: u32,
    pub allow: String,
    pub my_ip: String,
    pub file_only: Vec<(&'static str, String)>,
    // Audit
    pub audit: Vec<AuditRow>,
}

fn tab_name(t: &str) -> Option<&'static str> {
    TABS.iter().find(|(k, _)| *k == t).map(|(k, _)| *k)
}

pub async fn index() -> Response {
    Redirect::to("/settings/network").into_response()
}

pub async fn page(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path(tab): Path<String>,
) -> Response {
    let Some(tab) = tab_name(&tab) else {
        return Redirect::to("/settings/network").into_response();
    };
    view(&st, &sess, ip, tab).await
}

fn answers_dir(cfg: &Config) -> PathBuf {
    cfg.state_dir.join("answers")
}

fn answer_files(cfg: &Config) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(answers_dir(cfg))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| valid_answer_name(n))
        .collect();
    v.sort();
    v
}

fn valid_answer_name(n: &str) -> bool {
    n.len() <= 64
        && n.to_ascii_lowercase().ends_with(".xml")
        && !n.starts_with('.')
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

async fn view(st: &Shared, sess: &Authed, ip: IpAddr, tab: &'static str) -> Response {
    let cfg = st.boot.cfg();
    let iface = st.boot.iface();
    let cur_server = (cfg.interface.clone(), cfg.address.unwrap_or(iface.addr));
    let mut server_ips: Vec<Choice> = crate::net::ipv4_addresses()
        .into_iter()
        .map(|(n, a, m)| Choice {
            selected: n == cur_server.0 && a == cur_server.1,
            value: format!("{n}|{a}"),
            label: format!("{a} ({n}, /{})", u32::from(m).count_ones()),
        })
        .collect();
    if !server_ips.iter().any(|c| c.selected) {
        server_ips.insert(
            0,
            Choice {
                value: format!("{}|{}", cur_server.0, cur_server.1),
                label: format!("{} ({})", cur_server.1, cur_server.0),
                selected: true,
            },
        );
    }
    let ipstr = |a: Option<Ipv4Addr>| a.map(|a| a.to_string()).unwrap_or_default();
    let items = super::boot::library_items(st).await;
    let mut defaults = vec![Choice {
        value: "local".into(),
        label: "Boot from disk".into(),
        selected: cfg.menu.default == "local",
    }];
    let mut found = cfg.menu.default == "local";
    for it in &items {
        let sel = it.image.rel == cfg.menu.default;
        found |= sel;
        defaults.push(Choice {
            value: it.image.rel.clone(),
            label: it.image.rel.clone(),
            selected: sel,
        });
    }
    if !found {
        defaults.push(Choice {
            value: cfg.menu.default.clone(),
            label: format!("{} (missing)", cfg.menu.default),
            selected: true,
        });
    }
    let files = answer_files(&cfg);
    let adir = answers_dir(&cfg);
    let cur_answer = cfg.windows.unattend.clone();
    let mut answers = vec![Choice {
        value: String::new(),
        label: "None: Setup asks its usual questions".into(),
        selected: cur_answer.is_none(),
    }];
    let mut found = cur_answer.is_none();
    for f in &files {
        let sel = cur_answer.as_deref() == Some(adir.join(f).as_path());
        found |= sel;
        answers.push(Choice {
            value: f.clone(),
            label: f.clone(),
            selected: sel,
        });
    }
    if let (false, Some(p)) = (found, &cur_answer) {
        answers.push(Choice {
            value: "__keep".into(),
            label: format!("{} (set in config.toml)", p.display()),
            selected: true,
        });
    }
    let audit = if tab == "audit" {
        match st.store.recent_audit(200) {
            Ok(rows) => rows
                .into_iter()
                .map(|r| AuditRow {
                    at: fmt_time(r.at),
                    actor: r.actor,
                    action: r.action,
                    target: r.target,
                    ip: r.ip,
                })
                .collect(),
            Err(e) => return server_error(e),
        }
    } else {
        Vec::new()
    };
    let has_admin = st.store.admin_count().map(|n| n > 0).unwrap_or(false);
    render(&SettingsPage {
        l: Layout::new(st, sess, "settings"),
        tab,
        tabs: TABS.to_vec(),
        editable: st.boot.cfg_path.is_some(),
        cfg_path: st
            .boot
            .cfg_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        server_ips,
        dhcp_mode: match cfg.dhcp.mode {
            DhcpMode::Full => "full",
            DhcpMode::Proxy => "proxy",
            DhcpMode::Off => "off",
        },
        range_first: ipstr(cfg.dhcp.range.map(|r| r[0])),
        range_last: ipstr(cfg.dhcp.range.map(|r| r[1])),
        netmask: ipstr(cfg.dhcp.netmask),
        netmask_auto: iface.netmask.to_string(),
        router: ipstr(cfg.dhcp.router),
        dns: cfg
            .dhcp
            .dns
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        domain: cfg.dhcp.domain.clone().unwrap_or_default(),
        lease_secs: cfg.dhcp.lease_secs,
        http_port: cfg.http_port,
        nbd_port: cfg.nbd_port,
        smb_port: cfg.windows.smb_port,
        tftp_timeout: cfg.tftp.timeout_secs,
        tftp_retries: cfg.tftp.retries,
        tftp_blksize: cfg.tftp.max_blksize,
        defaults,
        timeout_secs: cfg.menu.timeout_secs,
        bypass_hw: cfg.windows.hw_bypass(),
        bypass_nro: cfg.windows.nro_bypass(),
        answers,
        answer_files: files,
        auth: cfg.ui.auth,
        has_admin,
        session_hours: cfg.ui.session_hours,
        allow: cfg.ui.allow.join("\n"),
        my_ip: ip.to_string(),
        file_only: vec![
            ("ISO folder (iso_dir)", cfg.iso_dir.display().to_string()),
            (
                "State folder (state_dir)",
                cfg.state_dir.display().to_string(),
            ),
            ("Admin UI address ([ui] listen)", cfg.ui.listen.to_string()),
            (
                "Plain HTTP UI ([ui] insecure_http)",
                if cfg.ui.insecure_http { "on" } else { "off" }.into(),
            ),
        ],
        audit,
    })
}

/// One save at a time: each reads, edits and writes the whole file.
static SAVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Edits config.toml, applies the result to the running services, then
/// writes the file. Nothing changes if any step fails.
pub(crate) async fn save(st: &Shared, changes: &[Change]) -> Result<(), String> {
    let _g = SAVING.lock().await;
    let path = st
        .boot
        .cfg_path
        .clone()
        .ok_or("bootyard isn't running from a config file")?;
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (new_text, cfg) = config_edit::apply(&text, changes)?;
    // Make sure the file can be saved before changing anything.
    let dir = path.parent().unwrap_or(FsPath::new(".")).to_path_buf();
    tokio::task::spawn_blocking(move || {
        let probe = dir.join(".bootyard-write-test");
        std::fs::write(&probe, b"").and_then(|()| std::fs::remove_file(&probe))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| {
        format!(
            "{} can't be saved ({e}): give the bootyard user write access to its folder",
            path.display()
        )
    })?;
    st.boot.apply(cfg).await?;
    let p = path.clone();
    tokio::task::spawn_blocking(move || config_edit::write_atomic(&p, &new_text))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| {
            format!(
                "applied, but saving {} failed ({e}); the change is lost on restart",
                path.display()
            )
        })
}

fn opt_ip(v: &str, what: &str) -> Result<Option<Ipv4Addr>, String> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    v.parse()
        .map(Some)
        .map_err(|_| format!("{what}: {v} is not an IPv4 address"))
}

fn num<T: std::str::FromStr>(v: &str, what: &str) -> Result<T, String> {
    v.trim()
        .parse()
        .map_err(|_| format!("{what}: {:?} is not a number", v.trim()))
}

fn ip_item(a: Option<Ipv4Addr>) -> Option<toml_edit::Item> {
    a.and_then(|a| config_edit::str(&a.to_string()))
}

fn network_changes(p: &[(String, String)]) -> Result<Vec<Change>, String> {
    let server = field(p, "server");
    let (iface, addr) = server.split_once('|').ok_or("Pick the server address")?;
    let addr: Ipv4Addr = addr.parse().map_err(|_| "Pick the server address")?;
    let host = crate::net::ipv4_addresses();
    if !host.iter().any(|(n, a, _)| n == iface && *a == addr) {
        return Err(format!("{addr} is not an address of {iface}"));
    }
    // A fixed address only when the interface has several.
    let several = host.iter().filter(|(n, _, _)| n == iface).count() > 1;
    let mode = match field(p, "mode") {
        m @ ("full" | "proxy" | "off") => m,
        _ => return Err("Pick a DHCP mode".into()),
    };
    let first = opt_ip(field(p, "range_first"), "Pool start")?;
    let last = opt_ip(field(p, "range_last"), "Pool end")?;
    let range = match (first, last) {
        (Some(a), Some(b)) => config_edit::strs(&[a.to_string(), b.to_string()]),
        (None, None) => None,
        _ => return Err("Give both the first and the last pool address".into()),
    };
    let mut dns = Vec::new();
    for d in field(p, "dns")
        .split([',', ' ', '\n'])
        .filter(|d| !d.trim().is_empty())
    {
        let a: Ipv4Addr = d
            .trim()
            .parse()
            .map_err(|_| format!("DNS server: {} is not an IPv4 address", d.trim()))?;
        dns.push(a.to_string());
    }
    let domain = field(p, "domain").trim();
    if !domain
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        || domain.len() > 253
    {
        return Err("Domain: letters, digits, '.' and '-' only".into());
    }
    let int = |k: &str, what: &str| -> Result<Option<toml_edit::Item>, String> {
        Ok(config_edit::int(num::<i64>(field(p, k), what)?))
    };
    Ok(vec![
        ("interface", config_edit::str(iface)),
        (
            "address",
            if several {
                config_edit::str(&addr.to_string())
            } else {
                None
            },
        ),
        ("dhcp.mode", config_edit::str(mode)),
        ("dhcp.range", range),
        (
            "dhcp.netmask",
            ip_item(opt_ip(field(p, "netmask"), "Subnet mask")?),
        ),
        (
            "dhcp.router",
            ip_item(opt_ip(field(p, "router"), "Gateway")?),
        ),
        (
            "dhcp.dns",
            if dns.is_empty() {
                None
            } else {
                config_edit::strs(&dns)
            },
        ),
        (
            "dhcp.domain",
            (!domain.is_empty())
                .then(|| config_edit::str(domain))
                .flatten(),
        ),
        ("dhcp.lease_secs", int("lease_secs", "Lease time")?),
        ("http_port", int("http_port", "HTTP port")?),
        ("nbd_port", int("nbd_port", "NBD port")?),
        ("windows.smb_port", int("smb_port", "SMB port")?),
        ("tftp.timeout_secs", int("tftp_timeout", "TFTP timeout")?),
        ("tftp.retries", int("tftp_retries", "TFTP retries")?),
        ("tftp.max_blksize", int("tftp_blksize", "TFTP block size")?),
    ])
}

pub async fn submit(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(tab): Path<String>,
    body: Bytes,
) -> Response {
    let Some(tab) = tab_name(&tab) else {
        return Redirect::to("/settings/network").into_response();
    };
    let p = form_pairs(&body);
    let back = format!("/settings/{tab}");
    let changes = match tab {
        "network" => network_changes(&p),
        "boot" => boot_changes(&st, &p).await,
        "windows" => windows_changes(&st, &p),
        "access" => match access_changes(&st, &p, ip).await {
            Ok(c) => Ok(c),
            Err(e) => Err(e),
        },
        _ => return Redirect::to(&back).into_response(),
    };
    let result = match changes {
        Ok(c) => save(&st, &c).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => {
            st.audit(&sess.actor(), "settings saved", tab, ip);
            // Turning the login on ends this open-access visit.
            if tab == "access" && st.boot.cfg().ui.auth && sess.session.admin_id == 0 {
                return go(&headers, "/login");
            }
            st.set_flash(&sess, Flash::ok("Saved and applied."));
        }
        Err(e) => st.set_flash(&sess, Flash::bad(e)),
    }
    go(&headers, &back)
}

async fn boot_changes(st: &Shared, p: &[(String, String)]) -> Result<Vec<Change>, String> {
    let default = field(p, "default");
    if default != "local" {
        let root = st.boot.cfg().iso_dir.clone();
        let d = default.to_string();
        let exists = tokio::task::spawn_blocking(move || {
            crate::catalog::find(&crate::catalog::scan(&root), &d).is_some()
        })
        .await
        .unwrap_or(false);
        if !exists && default != st.boot.cfg().menu.default {
            return Err("That image isn't in the library".into());
        }
    }
    let timeout: i64 = num(field(p, "timeout_secs"), "Timeout")?;
    Ok(vec![
        ("menu.default", config_edit::str(default)),
        ("menu.timeout_secs", config_edit::int(timeout)),
    ])
}

fn windows_changes(st: &Shared, p: &[(String, String)]) -> Result<Vec<Change>, String> {
    let cfg = st.boot.cfg();
    let on = |k: &str| field(p, k) == "on";
    let answer = field(p, "answer");
    let unattend = match answer {
        "" => None,
        "__keep" => cfg
            .windows
            .unattend
            .as_ref()
            .and_then(|u| config_edit::str(&u.display().to_string())),
        n if valid_answer_name(n) && answers_dir(&cfg).join(n).is_file() => {
            config_edit::str(&answers_dir(&cfg).join(n).display().to_string())
        }
        _ => return Err("That answer file doesn't exist".into()),
    };
    Ok(vec![
        ("windows.bypass_hw", config_edit::bool(on("bypass_hw"))),
        ("windows.bypass_nro", config_edit::bool(on("bypass_nro"))),
        ("windows.bypass_win11", None),
        ("windows.unattend", unattend),
    ])
}

async fn access_changes(
    st: &Shared,
    p: &[(String, String)],
    ip: IpAddr,
) -> Result<Vec<Change>, String> {
    let auth_on = field(p, "auth") == "on";
    let hours: i64 = num(field(p, "session_hours"), "Session length")?;
    let mut allow = Vec::new();
    for l in field(p, "allow")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        parse_cidr(l)?;
        allow.push(l.to_string());
    }
    // Never lock out the browser making the change.
    let probe = crate::config::Ui {
        allow: allow.clone(),
        ..Default::default()
    };
    if !probe.allows(ip) {
        return Err(format!(
            "The list doesn't include your address ({ip}): you would lock yourself out"
        ));
    }
    if auth_on && st.store.admin_count().map_err(|e| e.to_string())? == 0 {
        // The first admin is created here: whoever can change settings now
        // may set the login up.
        let user = field(p, "username").trim();
        if !super::pages::valid_username(user) {
            return Err("Username: up to 64 letters, digits, '.', '_', '-' or '@'".into());
        }
        if field(p, "password") != field(p, "password2") {
            return Err("The passwords don't match".into());
        }
        let pw = field(p, "password").to_owned();
        let hash = auth::kdf(move || auth::hash_password(&pw))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        st.store
            .create_admin(user, &hash)
            .map_err(|e| e.to_string())?;
    }
    Ok(vec![
        ("ui.auth", config_edit::bool(auth_on)),
        ("ui.session_hours", config_edit::int(hours)),
        (
            "ui.allow",
            if allow.is_empty() {
                None
            } else {
                config_edit::strs(&allow)
            },
        ),
    ])
}

/// Adds (or replaces) an answer file in `<state_dir>/answers/`.
pub async fn answer_upload(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = form_pairs(&body);
    let name = field(&p, "name").trim();
    let text = field(&p, "content");
    let r = (|| {
        if !valid_answer_name(name) {
            return Err("File name: letters, digits, '.', '_' or '-', ending in .xml".to_string());
        }
        if !text.contains("<unattend") {
            return Err(
                "That doesn't look like a Windows answer file (no <unattend> element)".into(),
            );
        }
        let dir = answers_dir(&st.boot.cfg());
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_file(&dir.join(name), text.as_bytes()).map_err(|e| format!("saving {name}: {e}"))
    })();
    match r {
        Ok(()) => {
            st.audit(&sess.actor(), "answer file saved", name, ip);
            st.set_flash(
                &sess,
                Flash::ok(format!("Saved {name}. Pick it below to use it.")),
            );
        }
        Err(e) => st.set_flash(&sess, Flash::bad(e)),
    }
    go(&headers, "/settings/windows")
}

pub async fn answer_delete(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = form_pairs(&body);
    let name = field(&p, "name");
    let cfg = st.boot.cfg();
    let path = answers_dir(&cfg).join(name);
    let r = async {
        if !valid_answer_name(name) || !path.is_file() {
            return Err("No such answer file".to_string());
        }
        if cfg.windows.unattend.as_deref() == Some(path.as_path()) {
            save(&st, &[("windows.unattend", None)]).await?;
        }
        std::fs::remove_file(&path).map_err(|e| e.to_string())
    }
    .await;
    match r {
        Ok(()) => {
            st.audit(&sess.actor(), "answer file deleted", name, ip);
            st.set_flash(&sess, Flash::ok(format!("Deleted {name}.")));
        }
        Err(e) => st.set_flash(&sess, Flash::bad(e)),
    }
    go(&headers, "/settings/windows")
}

fn write_file(path: &FsPath, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Dashboard switch: pause or resume booting.
pub async fn pause(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let p = form_pairs(&body);
    let pause = field(&p, "paused") == "1";
    st.boot.set_paused(pause);
    st.audit(
        &sess.actor(),
        if pause {
            "booting paused"
        } else {
            "booting resumed"
        },
        "boot service",
        ip,
    );
    st.set_flash(
        &sess,
        Flash::ok(if pause {
            "Booting paused: machines boot from their disks until you resume."
        } else {
            "Booting resumed."
        }),
    );
    go(&headers, "/")
}
