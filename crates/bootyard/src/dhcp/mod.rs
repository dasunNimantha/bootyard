//! DHCP service: full server, proxyDHCP (ports 67 and 4011) or off.

pub mod leases;
pub mod logic;
pub mod wire;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};

use dhcproto::v4::MessageType;

use crate::config::DhcpMode;
use crate::net::PktSocket;
use crate::state::{Shared, now};
use leases::Pool;
use logic::{Ctx, Port};
use wire::Request;

/// The DHCP (67) and proxyDHCP (4011) sockets, or None when DHCP is off.
pub type Sockets = Option<(PktSocket, PktSocket)>;

/// Binds the DHCP sockets for the current mode (separately from [`run`], so
/// a port that is taken shows up before anything is switched over).
pub fn bind(shared: &Shared) -> std::io::Result<Sockets> {
    if shared.cfg().dhcp.mode == DhcpMode::Off {
        return Ok(None);
    }
    let dhcp = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 67))?;
    let pxe = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4011))?;
    Ok(Some((dhcp, pxe)))
}

pub async fn run(shared: Arc<Shared>, sockets: Sockets) -> std::io::Result<()> {
    let cfg = shared.cfg();
    let mode = cfg.dhcp.mode;
    let Some((dhcp, pxe)) = sockets else {
        tracing::info!("DHCP off: the network's DHCP server must point PXE clients here");
        return std::future::pending().await;
    };
    let pool = match (mode, cfg.dhcp.range) {
        (DhcpMode::Full, Some(range)) => Some(Arc::new(Mutex::new(Pool::new(
            range,
            shared.iface().addr,
            Some(cfg.state_dir.join("leases.json")),
        )))),
        _ => None,
    };
    tracing::info!(?mode, addr = %shared.iface().addr, "DHCP listening on 67 and 4011");
    let a = serve(shared.clone(), dhcp, Port::Dhcp, pool.clone());
    let b = serve(shared, pxe, Port::Pxe, pool);
    tokio::try_join!(a, b)?;
    Ok(())
}

async fn serve(
    shared: Arc<Shared>,
    sock: PktSocket,
    port: Port,
    pool: Option<Arc<Mutex<Pool>>>,
) -> std::io::Result<()> {
    let mut buf = vec![0u8; 1500];
    loop {
        let rx = match sock.recv(&mut buf).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("DHCP receive: {e}");
                continue;
            }
        };
        if rx.ifindex != 0 && rx.ifindex != shared.iface().index {
            continue;
        }
        let Some(mut req) = Request::parse(&buf[..rx.len]) else {
            continue;
        };
        // Paused: PXE clients are answered like any other DHCP client (an
        // address in full mode, nothing otherwise), so they boot from disk.
        if (req.is_pxe() || req.is_ipxe) && !shared.may_boot() {
            req.vendor_class = None;
            req.is_ipxe = false;
            req.arch = None;
        }
        if req.htype != 1 {
            continue;
        }
        // Relayed requests come from the relay with giaddr set; answer only
        // those whose relay is not on our own subnet with a pool (full mode
        // serves one subnet).
        if !req.giaddr.is_unspecified()
            && shared.cfg().dhcp.mode == DhcpMode::Full
            && !shared.iface().contains(req.giaddr)
        {
            continue;
        }
        // Replies to relayed requests go to giaddr: accept only a unicast
        // relay that sent the request itself or sits on our subnet, so a
        // forged giaddr can't aim our replies at an arbitrary host.
        if !req.giaddr.is_unspecified() && !relay_ok(req.giaddr, *rx.from.ip(), &shared.iface()) {
            continue;
        }
        let ctx = Ctx {
            mode: shared.cfg().dhcp.mode,
            server: shared.iface().addr,
            netmask: shared.iface().netmask,
            dhcp: &shared.cfg().dhcp,
            http_port: shared.cfg().http_port,
        };
        let reply = {
            let mut guard = pool
                .as_ref()
                .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()));
            logic::handle(&req, port, &ctx, guard.as_deref_mut(), now())
        };
        if req.is_pxe() {
            shared.note_client(req.mac, req.arch, req.hostname.clone());
        }
        let Some(reply) = reply else { continue };
        let kind = reply.kind();
        let bytes = reply.encode(req.max_message);
        let dest = if !req.giaddr.is_unspecified() {
            SocketAddrV4::new(req.giaddr, 67)
        } else if port == Port::Pxe {
            rx.from
        } else if !req.ciaddr.is_unspecified() && kind != MessageType::Nak {
            SocketAddrV4::new(req.ciaddr, 68)
        } else {
            SocketAddrV4::new(Ipv4Addr::BROADCAST, 68)
        };
        if let Err(e) = sock
            .send_via(&bytes, dest, shared.iface().index, shared.iface().addr)
            .await
        {
            tracing::warn!(%dest, "DHCP send: {e}");
            continue;
        }
        let ip = (!reply.yiaddr.is_unspecified()).then_some(reply.yiaddr);
        if let (Some(ip), Some(arch)) = (ip, req.arch) {
            shared.set_ip_arch(ip, arch);
        }
        // One event per exchange: the ACK in full mode (its OFFER would only
        // repeat it), the OFFER in proxy mode (there is no ACK from us).
        let record = match (port, kind) {
            (Port::Pxe, _) => true,
            (_, MessageType::Offer) => shared.cfg().dhcp.mode == DhcpMode::Proxy,
            (_, MessageType::Ack | MessageType::Nak) => true,
            _ => false,
        };
        if record {
            let detail = match (reply.boot_file(), req.arch) {
                (None, _) => {
                    let who = req.hostname.clone().or_else(|| req.vendor_class.clone());
                    shared.event(
                        Some(req.mac),
                        ip,
                        "dhcp-lease",
                        who.map(|w| format!("address only ({w})"))
                            .unwrap_or_else(|| "address only".into()),
                    );
                    continue;
                }
                (Some(f), arch) => format!(
                    "{}{}, file {f}",
                    arch.map(|a| a.to_string()).unwrap_or_else(|| "?".into()),
                    if req.is_ipxe { " (iPXE)" } else { "" }
                ),
            };
            let what = match kind {
                MessageType::Nak => "dhcp-nak",
                _ if port == Port::Pxe => "pxe-ack",
                _ => "dhcp-ack",
            };
            shared.event(Some(req.mac), ip, what, detail);
        }
    }
}

fn relay_ok(giaddr: Ipv4Addr, from: Ipv4Addr, iface: &crate::net::Iface) -> bool {
    let unicast = !(giaddr.is_loopback()
        || giaddr.is_multicast()
        || giaddr.is_broadcast()
        || giaddr == iface.broadcast()
        || giaddr == iface.addr);
    unicast && (from == giaddr || iface.contains(from))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relays() {
        let iface = crate::net::Iface {
            index: 2,
            addr: Ipv4Addr::new(10, 0, 0, 5),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
        };
        let relay = Ipv4Addr::new(10, 1, 0, 1);
        // The relay itself, or a relay agent on our subnet.
        assert!(relay_ok(relay, relay, &iface));
        assert!(relay_ok(relay, Ipv4Addr::new(10, 0, 0, 1), &iface));
        // A forged giaddr from somewhere else.
        assert!(!relay_ok(
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(10, 2, 0, 9),
            &iface
        ));
        // Never loopback, multicast, broadcast or ourselves.
        for g in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(10, 0, 0, 255),
            iface.addr,
        ] {
            assert!(!relay_ok(g, Ipv4Addr::new(10, 0, 0, 1), &iface));
        }
    }
}
