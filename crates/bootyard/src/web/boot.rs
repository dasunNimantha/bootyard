//! Pages about booting: dashboard with live boots, images, machines and the
//! event history.

use std::collections::HashMap;
use std::path::PathBuf;

use askama::Template;
use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use super::views::{
    self, Choice, DashboardPage, EventView, EventsPage, ImageRow, ImagesPage, Layout, LiveFragment,
    MachinePage, MachineRow, MachinesFragment,
};
use super::{Authed, ClientIp, Flash, Shared, field, form_pairs, go, server_error};
use crate::library::{Item, Status};
use crate::state::{mac_str, parse_mac};
use crate::store::{EventRow, Machine};

const LIVE_EVENTS: i64 = 5;
const PAGE_EVENTS: i64 = 25;
const MAX_NAME: usize = 64;
const MAX_NOTE: usize = 500;

pub(super) async fn library_items(st: &Shared) -> Vec<Item> {
    let lib = st.boot.library().clone();
    tokio::task::spawn_blocking(move || lib.items())
        .await
        .unwrap_or_default()
}

/// Names to show for clients: a machine's name, else its host name.
fn names(machines: &[Machine]) -> HashMap<String, String> {
    machines
        .iter()
        .filter_map(|m| {
            let n = if !m.name.is_empty() {
                m.name.clone()
            } else {
                m.hostname.clone().unwrap_or_default()
            };
            (!n.is_empty()).then(|| (m.mac.clone(), n))
        })
        .collect()
}

fn event_views(
    rows: Vec<EventRow>,
    names: &HashMap<String, String>,
    known: &dyn Fn(&str) -> bool,
) -> Vec<EventView> {
    let now = crate::store::now();
    rows.into_iter()
        .map(|e| {
            let (label, tone) = views::stage_label(&e.stage, &e.detail);
            EventView {
                at: views::fmt_time(e.at),
                ago: views::ago(e.at, now),
                who: names.get(&e.client).cloned().unwrap_or(e.client.clone()),
                mac: known(&e.client).then(|| e.client.clone()),
                label,
                tone,
                stage: e.stage,
                detail: e.detail,
            }
        })
        .collect()
}

fn recent_events(
    st: &Shared,
    client: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<EventView>, crate::store::StoreError> {
    recent_events_where(st, client, false, limit, offset)
}

fn recent_events_where(
    st: &Shared,
    client: Option<&str>,
    quiet: bool,
    limit: i64,
    offset: i64,
) -> Result<Vec<EventView>, crate::store::StoreError> {
    let machines = st.store.machines()?;
    let names = names(&machines);
    let macs: std::collections::HashSet<String> = machines.into_iter().map(|m| m.mac).collect();
    let rows = st.store.events_where(client, quiet, limit, offset)?;
    Ok(event_views(rows, &names, &|c| macs.contains(c)))
}

fn default_label(d: &str) -> String {
    if d == "local" {
        "boot from disk".into()
    } else {
        d.to_string()
    }
}

pub async fn dashboard(State(st): State<Shared>, Extension(sess): Extension<Authed>) -> Response {
    let items = library_items(&st).await;
    let count = |f: &dyn Fn(&Status) -> bool| items.iter().filter(|i| f(&i.status)).count();
    let kind =
        |k: crate::iso::Kind| count(&|s| matches!(s, Status::Ready(r) if r.analysis.kind == k));
    let now = crate::store::now();
    let (live, today, active, rows, last) = match (
        live_fragment(&st, 1),
        st.store.machines_seen_since(now - 86_400),
        st.store.machines_seen_since(now - 600),
        machine_rows(&st),
        recent_events(&st, None, 1, 0),
    ) {
        (Ok(e), Ok(t), Ok(a), Ok(m), Ok(l)) => (e, t, a, m, l),
        (Err(e), ..) | (_, Err(e), ..) | (_, _, Err(e), ..) | (.., Err(e), _) | (.., Err(e)) => {
            return server_error(e);
        }
    };
    let cfg = st.boot.cfg();
    let iface = st.boot.iface();
    let kinds: Vec<String> = [
        (kind(crate::iso::Kind::Linux), "Linux"),
        (kind(crate::iso::Kind::Windows), "Windows"),
        (kind(crate::iso::Kind::Other), "other"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, k)| format!("{n} {k}"))
    .collect();
    let ip = |a: Option<std::net::Ipv4Addr>| a.map_or("—".to_string(), |a| a.to_string());
    let (dhcp_mode, dhcp_note, dhcp_kv) = match cfg.dhcp.mode {
        crate::config::DhcpMode::Full => (
            "Full",
            "bootyard hands out addresses",
            vec![
                (
                    "Pool",
                    cfg.dhcp
                        .range
                        .map_or("—".into(), |[a, b]| short_range(a, b)),
                ),
                ("Gateway", ip(cfg.dhcp.router)),
                (
                    "DNS",
                    if cfg.dhcp.dns.is_empty() {
                        "—".into()
                    } else {
                        cfg.dhcp
                            .dns
                            .iter()
                            .map(|d| d.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                ),
            ],
        ),
        crate::config::DhcpMode::Proxy => (
            "Proxy",
            "Your router hands out addresses; bootyard adds the boot details",
            Vec::new(),
        ),
        crate::config::DhcpMode::Off => {
            ("Off", "Your router's DHCP points machines here", Vec::new())
        }
    };
    let total = rows.len();
    views::render(&DashboardPage {
        l: Layout::new(&st, &sess, "dashboard"),
        paused: st.boot.paused(),
        server_ip: iface.addr.to_string(),
        nic: cfg.interface.clone(),
        prefix: u32::from(cfg.dhcp.netmask.unwrap_or(iface.netmask)).count_ones(),
        http_port: cfg.http_port,
        nbd_port: cfg.nbd_port,
        smb_port: cfg.windows.smb_port,
        dhcp_mode,
        dhcp_note,
        dhcp_kv,
        ready: count(&|s| matches!(s, Status::Ready(_))),
        kinds: kinds.join(" · "),
        copying: count(&|s| matches!(s, Status::Copying)),
        failed: count(&|s| matches!(s, Status::Failed(_))),
        default_image: default_label(&cfg.menu.default),
        timeout: match cfg.menu.timeout_secs {
            0 => "waits for a choice".into(),
            n => format!("{n} s"),
        },
        machines_today: today,
        machines_total: total,
        machines_active: active,
        last_boot: last.into_iter().next().map(|e| (e.who, e.ago)),
        machines_html: match (MachinesFragment { rows }).render() {
            Ok(h) => h,
            Err(e) => return server_error(e),
        },
        live_html: match live.render() {
            Ok(h) => h,
            Err(e) => return server_error(e),
        },
    })
}

/// `10.99.0.100 – .150` when both ends share the first three parts.
fn short_range(a: std::net::Ipv4Addr, b: std::net::Ipv4Addr) -> String {
    let (x, y) = (a.octets(), b.octets());
    if x[..3] == y[..3] {
        format!("{a} – .{}", y[3])
    } else {
        format!("{a} – {b}")
    }
}

fn live_fragment(st: &Shared, page: i64) -> Result<LiveFragment, crate::store::StoreError> {
    let total = st.store.event_count(None)?;
    let pages = ((total + LIVE_EVENTS - 1) / LIVE_EVENTS).max(1);
    let page = page.clamp(1, pages);
    Ok(LiveFragment {
        events: recent_events(st, None, LIVE_EVENTS, (page - 1) * LIVE_EVENTS)?,
        page,
        pages,
    })
}

#[derive(serde::Deserialize)]
pub struct PageQuery {
    page: Option<i64>,
}

/// The recent boots panel: page 1 is polled by the dashboard every 2 s.
pub async fn live(State(st): State<Shared>, Query(q): Query<PageQuery>) -> Response {
    match live_fragment(&st, q.page.unwrap_or(1)) {
        Ok(f) => views::render(&f),
        Err(e) => server_error(e),
    }
}

/// The dashboard's machine list (polled every 5 s).
pub async fn live_machines(State(st): State<Shared>) -> Response {
    match machine_rows(&st) {
        Ok(rows) => views::render(&MachinesFragment { rows }),
        Err(e) => server_error(e),
    }
}

fn image_row(it: Item) -> ImageRow {
    let mut row = ImageRow {
        name: it.image.name().to_string(),
        folder: it.image.folder().to_string(),
        size: views::fmt_size(it.image.size),
        kind: String::new(),
        family: String::new(),
        firmware: String::new(),
        secure_boot: String::new(),
        sb_ok: false,
        status: "ready",
        reason: String::new(),
    };
    match &it.status {
        Status::Ready(r) => {
            let a = &r.analysis;
            row.kind = match a.kind {
                crate::iso::Kind::Windows => "Windows",
                crate::iso::Kind::Linux => "Linux",
                crate::iso::Kind::Other => "Other",
            }
            .into();
            if let (crate::iso::Kind::Linux, Some(f)) = (a.kind, a.family)
                && f != crate::iso::Family::Unknown
            {
                row.family = family_name(f).into();
            }
            let mut fw: Vec<String> = Vec::new();
            if a.bios {
                fw.push("BIOS".into());
            }
            fw.extend(a.efi.iter().map(|x| x.to_string()));
            row.firmware = if fw.is_empty() {
                "none found".into()
            } else {
                fw.join(", ")
            };
            if !a.efi.is_empty() {
                if a.efi_unsigned.is_empty() {
                    row.secure_boot = "ok".into();
                    row.sb_ok = true;
                } else {
                    let u: Vec<String> = a.efi_unsigned.iter().map(|x| x.to_string()).collect();
                    row.secure_boot = format!(
                        "Its {} boot loader isn't signed: turn Secure Boot off to boot it on UEFI",
                        u.join(", ")
                    );
                }
            }
        }
        Status::Copying => row.status = "copying",
        Status::Failed(e) => {
            row.status = "failed";
            row.reason = e.clone();
        }
    }
    row
}

fn family_name(f: crate::iso::Family) -> &'static str {
    use crate::iso::Family::*;
    match f {
        Casper => "Ubuntu/casper",
        DebianLive => "Debian live",
        DebianInstaller => "Debian installer",
        Archiso => "archiso",
        Dracut => "dracut",
        Unknown => "unknown",
    }
}

pub async fn images(State(st): State<Shared>, Extension(sess): Extension<Authed>) -> Response {
    let items = library_items(&st).await;
    let total: u64 = items.iter().map(|i| i.image.size).sum();
    let rows: Vec<ImageRow> = items.into_iter().map(image_row).collect();
    views::render(&ImagesPage {
        l: Layout::new(&st, &sess, "images"),
        total_size: views::fmt_size(total),
        rows,
        iso_dir: st.boot.cfg().iso_dir.display().to_string(),
    })
}

fn opt(s: &Option<String>) -> String {
    s.clone().unwrap_or_else(|| "—".into())
}

fn machine_rows(st: &Shared) -> Result<Vec<MachineRow>, crate::store::StoreError> {
    let now = crate::store::now();
    Ok(st
        .store
        .machines()?
        .into_iter()
        .map(|m| MachineRow {
            name: m.name.clone(),
            hostname: m.hostname.clone().unwrap_or_default(),
            arch: opt(&m.arch),
            ip: opt(&m.last_ip),
            last_seen: views::ago(m.last_seen, now),
            last_stage: views::stage_label(&m.last_stage, "").0,
            default_image: m
                .default_image
                .as_deref()
                .map(default_label)
                .unwrap_or_default(),
            mac: m.mac,
        })
        .collect())
}

/// The machine list is on the dashboard now.
pub async fn machines() -> Response {
    axum::response::Redirect::to("/").into_response()
}

/// The canonical MAC from a path segment (either separator).
fn mac_param(s: &str) -> Option<String> {
    parse_mac(s).map(|m| mac_str(&m))
}

/// `<state_dir>/next/<mac-with-dashes>`: the one-shot next boot that
/// `http::boot_script` reads (and removes).
fn next_file(st: &Shared, mac: &str) -> PathBuf {
    st.boot
        .cfg()
        .state_dir
        .join("next")
        .join(mac.replace(':', "-"))
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "No such machine.").into_response()
}

async fn machine_view(st: &Shared, sess: &Authed, mac: &str, error: Option<String>) -> Response {
    let m = match st.store.machine(mac) {
        Ok(Some(m)) => m,
        Ok(None) => return not_found(),
        Err(e) => return server_error(e),
    };
    let events = match recent_events(st, Some(mac), 10, 0) {
        Ok(e) => e,
        Err(e) => return server_error(e),
    };
    let items = library_items(st).await;
    let label = |it: &Item| match &it.status {
        Status::Ready(_) => it.image.rel.clone(),
        Status::Copying => format!("{} (still copying)", it.image.rel),
        Status::Failed(_) => format!("{} (not usable)", it.image.rel),
    };
    let cur = m.default_image.clone().unwrap_or_default();
    let mut defaults = vec![
        Choice {
            value: String::new(),
            label: format!(
                "Global default ({})",
                default_label(&st.boot.cfg().menu.default)
            ),
            selected: cur.is_empty(),
        },
        Choice {
            value: "local".into(),
            label: "Boot from disk".into(),
            selected: cur == "local",
        },
    ];
    let mut found = cur.is_empty() || cur == "local";
    for it in &items {
        let sel = it.image.rel == cur;
        found |= sel;
        defaults.push(Choice {
            value: it.image.rel.clone(),
            label: label(it),
            selected: sel,
        });
    }
    if !found {
        defaults.push(Choice {
            value: cur.clone(),
            label: format!("{cur} (missing)"),
            selected: true,
        });
    }
    let mut images = vec![Choice {
        value: "local".into(),
        label: "Boot from disk".into(),
        selected: false,
    }];
    images.extend(items.iter().map(|it| Choice {
        value: it.image.rel.clone(),
        label: label(it),
        selected: false,
    }));
    let next_boot = std::fs::read_to_string(next_file(st, mac))
        .ok()
        .map(|t| default_label(t.trim()));
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    views::render_status(
        status,
        &MachinePage {
            l: Layout::new(st, sess, "dashboard"),
            name: m.name.clone(),
            note: m.note.clone(),
            hostname: opt(&m.hostname),
            arch: opt(&m.arch),
            ip: opt(&m.last_ip),
            first_seen: views::fmt_time(m.first_seen),
            last_seen: views::fmt_time(m.last_seen),
            last_seen_ago: views::ago(m.last_seen, crate::store::now()),
            last_stage: views::stage_label(&m.last_stage, "").0,
            global_default: default_label(&st.boot.cfg().menu.default),
            defaults,
            images,
            next_boot,
            events,
            error,
            mac: m.mac,
        },
    )
}

pub async fn machine(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Path(mac): Path<String>,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    machine_view(&st, &sess, &mac, None).await
}

fn clean_text(s: &str, max: usize) -> Option<String> {
    let s = s.trim();
    (s.chars().count() <= max && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\r'))
        .then(|| s.to_string())
}

pub async fn machine_info(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(mac): Path<String>,
    body: Bytes,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    let p = form_pairs(&body);
    let name = clean_text(field(&p, "name"), MAX_NAME).filter(|n| !n.contains('\n'));
    let note = clean_text(field(&p, "note"), MAX_NOTE);
    let (Some(name), Some(note)) = (name, note) else {
        return machine_view(
            &st,
            &sess,
            &mac,
            Some(format!(
                "Name: up to {MAX_NAME} characters on one line; note: up to {MAX_NOTE}."
            )),
        )
        .await;
    };
    match st.store.set_machine_info(&mac, &name, &note) {
        Ok(()) => {}
        Err(crate::store::StoreError::NotFound) => return not_found(),
        Err(e) => return server_error(e),
    }
    st.audit(
        &sess.actor(),
        "machine renamed",
        &format!("{mac} {name:?}"),
        ip,
    );
    st.set_flash(&sess, Flash::ok("Saved."));
    go(&headers, &format!("/machines/{mac}"))
}

/// Whether `image` is in the library now ("local" means the disk).
async fn image_exists(st: &Shared, image: &str) -> bool {
    if image == "local" {
        return true;
    }
    let root = st.boot.cfg().iso_dir.clone();
    let image = image.to_string();
    tokio::task::spawn_blocking(move || {
        let images = crate::catalog::scan(&root);
        crate::catalog::find(&images, &image).is_some()
    })
    .await
    .unwrap_or(false)
}

pub async fn machine_default(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(mac): Path<String>,
    body: Bytes,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    let p = form_pairs(&body);
    let image = field(&p, "image");
    let image = (!image.is_empty()).then_some(image);
    if let Some(i) = image
        && !image_exists(&st, i).await
    {
        return machine_view(
            &st,
            &sess,
            &mac,
            Some("That image isn't in the library.".into()),
        )
        .await;
    }
    match st.store.set_machine_default(&mac, image) {
        Ok(()) => {}
        Err(crate::store::StoreError::NotFound) => return not_found(),
        Err(e) => return server_error(e),
    }
    let what = image.unwrap_or("(global default)");
    st.audit(
        &sess.actor(),
        "default image set",
        &format!("{mac} {what}"),
        ip,
    );
    st.set_flash(
        &sess,
        Flash::ok(format!("Default image: {}", default_label(what))),
    );
    go(&headers, &format!("/machines/{mac}"))
}

/// Writes the file atomically, so the boot service never reads half of it.
fn write_next(path: &std::path::Path, image: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{image}\n"))?;
    std::fs::rename(&tmp, path)
}

pub async fn boot_once(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(mac): Path<String>,
    body: Bytes,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    match st.store.machine(&mac) {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(),
        Err(e) => return server_error(e),
    }
    let p = form_pairs(&body);
    let image = field(&p, "image");
    // Only names the library lists are accepted, so nothing like `../`
    // can get into the file.
    if image.is_empty() || !image_exists(&st, image).await {
        return machine_view(
            &st,
            &sess,
            &mac,
            Some("That image isn't in the library.".into()),
        )
        .await;
    }
    if let Err(e) = write_next(&next_file(&st, &mac), image) {
        return server_error(e);
    }
    st.audit(&sess.actor(), "boot once", &format!("{mac} {image}"), ip);
    st.set_flash(
        &sess,
        Flash::ok(format!(
            "Next boot: {} (once, then the default again).",
            default_label(image)
        )),
    );
    go(&headers, &format!("/machines/{mac}"))
}

pub async fn boot_once_cancel(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(mac): Path<String>,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    match std::fs::remove_file(next_file(&st, &mac)) {
        Ok(()) => {
            st.audit(&sess.actor(), "boot once cancelled", &mac, ip);
            st.set_flash(&sess, Flash::ok("The one-time boot choice is cancelled."));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            st.set_flash(&sess, Flash::bad("It was already used or cancelled."));
        }
        Err(e) => return server_error(e),
    }
    go(&headers, &format!("/machines/{mac}"))
}

pub async fn forget(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Path(mac): Path<String>,
) -> Response {
    let Some(mac) = mac_param(&mac) else {
        return not_found();
    };
    match st.store.delete_machine(&mac) {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(e) => return server_error(e),
    }
    let _ = std::fs::remove_file(next_file(&st, &mac));
    st.audit(&sess.actor(), "machine forgotten", &mac, ip);
    st.set_flash(&sess, Flash::ok(format!("Forgot {mac}.")));
    go(&headers, "/")
}

#[derive(serde::Deserialize)]
pub struct EventsQuery {
    #[serde(default)]
    client: String,
    #[serde(default)]
    page: Option<i64>,
    /// "1": leave out address-only leases.
    #[serde(default)]
    quiet: String,
}

pub async fn events(
    State(st): State<Shared>,
    Extension(sess): Extension<Authed>,
    Query(q): Query<EventsQuery>,
) -> Response {
    let client: String = q.client.trim().chars().take(64).collect();
    let client = mac_param(&client).unwrap_or(client);
    let filter = (!client.is_empty()).then_some(client.as_str());
    let quiet = q.quiet == "1";
    let total = match st.store.event_count_where(filter, quiet) {
        Ok(n) => n,
        Err(e) => return server_error(e),
    };
    let pages = ((total + PAGE_EVENTS - 1) / PAGE_EVENTS).max(1);
    let page = q.page.unwrap_or(1).clamp(1, pages);
    let events =
        match recent_events_where(&st, filter, quiet, PAGE_EVENTS, (page - 1) * PAGE_EVENTS) {
            Ok(e) => e,
            Err(e) => return server_error(e),
        };
    let machines = match st.store.machines() {
        Ok(m) => m,
        Err(e) => return server_error(e),
    };
    let names = names(&machines);
    let mut clients = vec![Choice {
        value: String::new(),
        label: "All machines".into(),
        selected: filter.is_none(),
    }];
    clients.extend(machines.iter().map(|m| Choice {
        value: m.mac.clone(),
        label: match names.get(&m.mac) {
            Some(n) => format!("{n} ({})", m.mac),
            None => m.mac.clone(),
        },
        selected: m.mac == client,
    }));
    if filter.is_some() && !clients.iter().any(|c| c.selected) {
        clients.push(Choice {
            value: client.clone(),
            label: client.clone(),
            selected: true,
        });
    }
    views::render(&EventsPage {
        l: Layout::new(&st, &sess, "events"),
        events,
        clients,
        client_enc: views::urlenc(&client),
        quiet,
        page,
        pages,
        total,
    })
}
