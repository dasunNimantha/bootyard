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

pub async fn run(shared: Arc<Shared>) -> std::io::Result<()> {
    let mode = shared.cfg.dhcp.mode;
    if mode == DhcpMode::Off {
        tracing::info!("DHCP off: the network's DHCP server must point PXE clients here");
        return std::future::pending().await;
    }
    let pool = match (mode, shared.cfg.dhcp.range) {
        (DhcpMode::Full, Some(range)) => Some(Arc::new(Mutex::new(Pool::new(
            range,
            shared.iface.addr,
            Some(shared.cfg.state_dir.join("leases.json")),
        )))),
        _ => None,
    };
    let dhcp = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 67))?;
    let pxe = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4011))?;
    tracing::info!(?mode, addr = %shared.iface.addr, "DHCP listening on 67 and 4011");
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
        if rx.ifindex != 0 && rx.ifindex != shared.iface.index {
            continue;
        }
        let Some(req) = Request::parse(&buf[..rx.len]) else {
            continue;
        };
        if req.htype != 1 {
            continue;
        }
        // Relayed requests come from the relay with giaddr set; answer only
        // those whose relay is not on our own subnet with a pool (full mode
        // serves one subnet).
        if !req.giaddr.is_unspecified()
            && shared.cfg.dhcp.mode == DhcpMode::Full
            && !shared.iface.contains(req.giaddr)
        {
            continue;
        }
        let ctx = Ctx {
            mode: shared.cfg.dhcp.mode,
            server: shared.iface.addr,
            netmask: shared.iface.netmask,
            dhcp: &shared.cfg.dhcp,
            http_port: shared.cfg.http_port,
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
            .send_via(&bytes, dest, shared.iface.index, shared.iface.addr)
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
            (_, MessageType::Offer) => shared.cfg.dhcp.mode == DhcpMode::Proxy,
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
