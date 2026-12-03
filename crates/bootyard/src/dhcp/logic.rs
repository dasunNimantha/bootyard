//! What to answer to a DHCP request, as pure functions of the request, the
//! configuration and the lease pool (no I/O).

use std::net::Ipv4Addr;

use dhcproto::v4::MessageType;

use super::leases::Pool;
use super::wire::{Reply, Request, opt, pxe_vendor_options};
use crate::config::{Dhcp, DhcpMode};

pub struct Ctx<'a> {
    pub mode: DhcpMode,
    pub server: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub dhcp: &'a Dhcp,
    pub http_port: u16,
}

impl Ctx<'_> {
    pub fn script_url(&self) -> String {
        if self.http_port == 80 {
            format!("http://{}/boot.ipxe", self.server)
        } else {
            format!("http://{}:{}/boot.ipxe", self.server, self.http_port)
        }
    }
}

/// Which port a request arrived on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Port {
    Dhcp,
    /// PXE boot server port 4011 (proxyDHCP requests).
    Pxe,
}

/// The boot file for a client, if it is one we boot.
pub fn boot_file(req: &Request, ctx: &Ctx) -> Option<String> {
    if req.is_ipxe {
        return Some(ctx.script_url());
    }
    if !req.is_pxe() {
        return None;
    }
    Some(req.arch?.first_stage().to_string())
}

/// Adds the PXE boot fields: the vendor class, client UUID and PXE vendor
/// options the PXE spec asks for, then the boot file name.
fn add_boot(r: &mut Reply, req: &Request, ctx: &Ctx, file: String) {
    r.siaddr = ctx.server;
    if req.is_pxe() {
        r.push(opt::VENDOR_CLASS, b"PXEClient".to_vec());
    }
    if let Some(uuid) = &req.client_uuid {
        r.push(opt::CLIENT_UUID, uuid.clone());
    }
    if !req.is_ipxe {
        r.push(opt::VENDOR_SPECIFIC, pxe_vendor_options());
    }
    // Option 67 for clients that ask for it, otherwise the `file` field
    // (old BIOS PXE ROMs read only that).
    if req.wants(opt::BOOTFILE) {
        r.push(opt::BOOTFILE, file.into_bytes());
    } else {
        r.file = file;
    }
}

/// Network options for an address lease (full mode): 53, 54, 51, 58, 59, 1,
/// 28, 3, 6, 15 (dnsmasq's order), then for PXE clients the PXE
/// identification (60, 97, 43) and the boot file name (67) last.
///
/// Tested on OVMF with Secure Boot (pve test bed): with option 67 right
/// after 51, as dnsmasq sends it, OVMF accepts our offer but then declines
/// the lease ("Lease is denied upon entering bound"); with 67 last it boots,
/// with or without the PXE identification options in between.
fn add_lease(r: &mut Reply, req: &Request, ctx: &Ctx, file: Option<String>) {
    let lease = ctx.dhcp.lease_secs;
    r.push_u32(opt::LEASE, lease);
    r.push_u32(opt::RENEWAL, lease / 2);
    r.push_u32(opt::REBINDING, lease / 8 * 7);
    add_network(r, req, ctx);
    if let Some(f) = file {
        add_boot(r, req, ctx, f);
    }
}

fn add_network(r: &mut Reply, _req: &Request, ctx: &Ctx) {
    let mask = ctx.dhcp.netmask.unwrap_or(ctx.netmask);
    r.push_ip(opt::SUBNET_MASK, mask);
    let bcast = Ipv4Addr::from(u32::from(ctx.server) | !u32::from(mask));
    r.push_ip(opt::BROADCAST, bcast);
    if let Some(gw) = ctx.dhcp.router {
        r.push_ip(opt::ROUTER, gw);
    }
    if !ctx.dhcp.dns.is_empty() {
        r.push(
            opt::DNS,
            ctx.dhcp.dns.iter().flat_map(|d| d.octets()).collect(),
        );
    }
    if let Some(d) = &ctx.dhcp.domain {
        r.push(opt::DOMAIN, d.clone().into_bytes());
    }
}

fn nak(req: &Request, ctx: &Ctx, why: &str) -> Reply {
    let mut r = Reply::to(req, MessageType::Nak, ctx.server);
    r.push(opt::MESSAGE, why.as_bytes().to_vec());
    r
}

pub fn handle(
    req: &Request,
    port: Port,
    ctx: &Ctx,
    pool: Option<&mut Pool>,
    now: u64,
) -> Option<Reply> {
    match (ctx.mode, port) {
        (DhcpMode::Off, _) => None,
        (DhcpMode::Proxy, Port::Dhcp) => proxy_offer(req, ctx),
        (_, Port::Pxe) => pxe_ack(req, ctx),
        (DhcpMode::Full, Port::Dhcp) => full(req, ctx, pool?, now),
    }
}

/// proxyDHCP: answer PXE DISCOVERs with boot information only (no
/// address); the network's own DHCP server hands out the address.
fn proxy_offer(req: &Request, ctx: &Ctx) -> Option<Reply> {
    if req.kind != MessageType::Discover || !req.is_pxe() {
        return None;
    }
    let file = boot_file(req, ctx)?;
    let mut r = Reply::to(req, MessageType::Offer, ctx.server);
    add_boot(&mut r, req, ctx, file);
    Some(r)
}

/// A REQUEST sent to port 4011 (PXE spec, "boot server request"; also iPXE's
/// ProxyDHCP REQUEST): answer with the boot information.
fn pxe_ack(req: &Request, ctx: &Ctx) -> Option<Reply> {
    if req.kind != MessageType::Request && req.kind != MessageType::Inform {
        return None;
    }
    let file = boot_file(req, ctx)?;
    let mut r = Reply::to(req, MessageType::Ack, ctx.server);
    r.ciaddr = req.ciaddr;
    add_boot(&mut r, req, ctx, file);
    Some(r)
}

fn full(req: &Request, ctx: &Ctx, pool: &mut Pool, now: u64) -> Option<Reply> {
    match req.kind {
        MessageType::Discover => {
            let ip = pool.offer(&req.mac, req.requested_ip, now)?;
            let mut r = Reply::to(req, MessageType::Offer, ctx.server);
            r.yiaddr = ip;
            add_lease(&mut r, req, ctx, boot_file(req, ctx));
            Some(r)
        }
        MessageType::Request => {
            if let Some(sid) = req.server_id
                && sid != ctx.server
            {
                // SELECTING another server's offer.
                pool.forget_offer(&req.mac);
                return None;
            }
            let ip = if req.ciaddr.is_unspecified() {
                req.requested_ip?
            } else {
                req.ciaddr
            };
            if !pool.in_range(ip) || !pool.bind(&req.mac, ip, ctx.dhcp.lease_secs, now) {
                return Some(nak(req, ctx, "address not available"));
            }
            let mut r = Reply::to(req, MessageType::Ack, ctx.server);
            r.ciaddr = req.ciaddr;
            r.yiaddr = ip;
            add_lease(&mut r, req, ctx, boot_file(req, ctx));
            Some(r)
        }
        MessageType::Decline => {
            if let Some(ip) = req.requested_ip {
                pool.decline(ip, now);
            }
            None
        }
        MessageType::Release => {
            pool.release(&req.mac, req.ciaddr);
            None
        }
        MessageType::Inform => {
            let mut r = Reply::to(req, MessageType::Ack, ctx.server);
            r.ciaddr = req.ciaddr;
            add_network(&mut r, req, ctx);
            if let Some(file) = boot_file(req, ctx) {
                add_boot(&mut r, req, ctx, file);
            }
            Some(r)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::tests::request;
    use super::*;
    use crate::config::Config;

    fn cfg(mode: &str) -> Config {
        Config::parse(&format!(
            "interface = \"eth1\"\n[dhcp]\nmode = \"{mode}\"\nrange = [\"10.99.0.100\", \"10.99.0.150\"]\nrouter = \"10.99.0.1\"\ndns = [\"10.99.0.1\"]"
        ))
        .unwrap()
    }

    fn ctx(c: &Config) -> Ctx<'_> {
        Ctx {
            mode: c.dhcp.mode,
            server: Ipv4Addr::new(10, 99, 0, 1),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            dhcp: &c.dhcp,
            http_port: 80,
        }
    }

    fn req(kind: MessageType, arch: u16, ipxe: bool) -> Request {
        Request::parse(&request(kind, arch, ipxe)).unwrap()
    }

    #[test]
    fn proxy_offers_boot_info_only() {
        let c = cfg("proxy");
        let x = ctx(&c);
        let r = handle(
            &req(MessageType::Discover, 7, false),
            Port::Dhcp,
            &x,
            None,
            0,
        )
        .unwrap();
        assert_eq!(r.kind(), MessageType::Offer);
        assert!(r.yiaddr.is_unspecified());
        assert_eq!(r.siaddr, x.server);
        assert_eq!(r.boot_file().as_deref(), Some("x64/shim.efi"));
        assert_eq!(r.option(opt::VENDOR_CLASS), Some(&b"PXEClient"[..]));
        assert_eq!(r.option(opt::VENDOR_SPECIFIC), Some(&[6, 1, 8, 255][..]));
        assert!(r.option(opt::CLIENT_UUID).is_some());
        assert!(r.option(opt::LEASE).is_none());
        // Option 53 then 54 first.
        assert_eq!(r.options[0].0, opt::MESSAGE_TYPE);
        assert_eq!(r.options[1].0, opt::SERVER_ID);
        // REQUESTs on 67 belong to the real DHCP server.
        assert!(
            handle(
                &req(MessageType::Request, 7, false),
                Port::Dhcp,
                &x,
                None,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn ipxe_gets_the_script_and_bios_gets_undionly() {
        let c = cfg("proxy");
        let x = ctx(&c);
        let r = handle(
            &req(MessageType::Discover, 7, true),
            Port::Dhcp,
            &x,
            None,
            0,
        )
        .unwrap();
        assert_eq!(r.boot_file().as_deref(), Some("http://10.99.0.1/boot.ipxe"));
        assert!(r.option(opt::VENDOR_SPECIFIC).is_none());
        let r = handle(
            &req(MessageType::Discover, 0, false),
            Port::Dhcp,
            &x,
            None,
            0,
        )
        .unwrap();
        assert_eq!(r.boot_file().as_deref(), Some("bios/undionly.kpxe"));
        let r = handle(
            &req(MessageType::Discover, 11, false),
            Port::Dhcp,
            &x,
            None,
            0,
        )
        .unwrap();
        assert_eq!(r.boot_file().as_deref(), Some("arm64/shim.efi"));
    }

    #[test]
    fn port_4011_acks() {
        let c = cfg("proxy");
        let x = ctx(&c);
        let r = handle(&req(MessageType::Request, 7, false), Port::Pxe, &x, None, 0).unwrap();
        assert_eq!(r.kind(), MessageType::Ack);
        assert_eq!(r.boot_file().as_deref(), Some("x64/shim.efi"));
    }

    #[test]
    fn off_mode_is_silent() {
        let c = cfg("off");
        let x = ctx(&c);
        assert!(
            handle(
                &req(MessageType::Discover, 7, false),
                Port::Dhcp,
                &x,
                None,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn full_mode_dora() {
        let c = cfg("full");
        let x = ctx(&c);
        let mut pool = Pool::new(c.dhcp.range.unwrap(), x.server, None);
        let offer = handle(
            &req(MessageType::Discover, 7, false),
            Port::Dhcp,
            &x,
            Some(&mut pool),
            0,
        )
        .unwrap();
        assert_eq!(offer.yiaddr, Ipv4Addr::new(10, 99, 0, 100));
        assert_eq!(offer.option(opt::LEASE), Some(&3600u32.to_be_bytes()[..]));
        assert_eq!(offer.option(opt::ROUTER), Some(&[10, 99, 0, 1][..]));
        // Asked for option 67: the name goes there, not in the file field.
        assert_eq!(offer.option(opt::BOOTFILE), Some(&b"x64/shim.efi"[..]));
        assert!(offer.file.is_empty());
        let mut no67 = req(MessageType::Discover, 0, false);
        no67.param_list.retain(|c| *c != opt::BOOTFILE);
        no67.mac = [7; 6];
        let o = handle(&no67, Port::Dhcp, &x, Some(&mut pool), 0).unwrap();
        assert_eq!(o.file, "bios/undionly.kpxe");
        assert!(o.option(opt::BOOTFILE).is_none());
        // dnsmasq's layout: 53, 54, 51, 67, 58, 59, 1, 28, 3, 6; no PXE options.
        let codes: Vec<u8> = offer.options.iter().map(|(c, _)| *c).collect();
        assert_eq!(codes, [53, 54, 51, 58, 59, 1, 28, 3, 6, 60, 97, 43, 67]);
        assert_eq!(offer.siaddr, x.server);

        let mut rq = req(MessageType::Request, 7, false);
        rq.requested_ip = Some(offer.yiaddr);
        rq.server_id = Some(x.server);
        let ack = handle(&rq, Port::Dhcp, &x, Some(&mut pool), 1).unwrap();
        assert_eq!(ack.kind(), MessageType::Ack);
        assert_eq!(ack.yiaddr, offer.yiaddr);

        // Another server's offer chosen: silent.
        rq.server_id = Some(Ipv4Addr::new(10, 99, 0, 2));
        assert!(handle(&rq, Port::Dhcp, &x, Some(&mut pool), 1).is_none());

        // Wrong address: NAK.
        let mut bad = req(MessageType::Request, 7, false);
        bad.mac = [9; 6];
        bad.requested_ip = Some(offer.yiaddr);
        let nak = handle(&bad, Port::Dhcp, &x, Some(&mut pool), 2).unwrap();
        assert_eq!(nak.kind(), MessageType::Nak);
    }

    #[test]
    fn full_mode_serves_non_pxe_clients_without_boot_info() {
        let c = cfg("full");
        let x = ctx(&c);
        let mut pool = Pool::new(c.dhcp.range.unwrap(), x.server, None);
        let mut r = req(MessageType::Discover, 7, false);
        r.vendor_class = Some("MSFT 5.0".into());
        r.arch = None;
        let offer = handle(&r, Port::Dhcp, &x, Some(&mut pool), 0).unwrap();
        assert!(offer.file.is_empty());
        assert!(offer.option(opt::VENDOR_CLASS).is_none());
        assert!(!offer.yiaddr.is_unspecified());
    }
}
