//! DHCPv4 on the wire. Requests are parsed with `dhcproto` (tolerant of
//! odd client packets). Replies are encoded here, laid out the way dnsmasq
//! does it, because some PXE ROMs are picky: Message Type first, options in
//! a fixed order, the packet padded to the 300-byte BOOTP minimum, and no
//! more than the client's maximum message size.

use std::net::Ipv4Addr;

use dhcproto::v4::{DhcpOption, Message, MessageType, Opcode, OptionCode};
use dhcproto::{Decodable, Decoder};

use crate::arch::Arch;

pub const MIN_PACKET: usize = 300;
/// RFC 2131: every client accepts at least 576-byte IP datagrams.
const DEFAULT_MAX_MESSAGE: usize = 576 - 28;

pub mod opt {
    pub const SUBNET_MASK: u8 = 1;
    pub const ROUTER: u8 = 3;
    pub const DNS: u8 = 6;
    pub const DOMAIN: u8 = 15;
    pub const BROADCAST: u8 = 28;
    pub const VENDOR_SPECIFIC: u8 = 43;
    pub const LEASE: u8 = 51;
    pub const MESSAGE_TYPE: u8 = 53;
    pub const SERVER_ID: u8 = 54;
    pub const MESSAGE: u8 = 56;
    pub const RENEWAL: u8 = 58;
    pub const REBINDING: u8 = 59;
    pub const VENDOR_CLASS: u8 = 60;
    pub const BOOTFILE: u8 = 67;
    pub const CLIENT_UUID: u8 = 97;
    pub const END: u8 = 255;
}

/// The parts of a client request we act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub kind: MessageType,
    pub xid: u32,
    pub flags: u16,
    pub ciaddr: Ipv4Addr,
    pub giaddr: Ipv4Addr,
    pub htype: u8,
    pub chaddr: [u8; 16],
    pub mac: [u8; 6],
    pub arch: Option<Arch>,
    pub vendor_class: Option<String>,
    /// Sent by iPXE (user class "iPXE").
    pub is_ipxe: bool,
    pub requested_ip: Option<Ipv4Addr>,
    pub server_id: Option<Ipv4Addr>,
    pub client_uuid: Option<Vec<u8>>,
    pub param_list: Vec<u8>,
    pub max_message: usize,
    pub hostname: Option<String>,
}

impl Request {
    pub fn parse(buf: &[u8]) -> Option<Self> {
        let msg = Message::decode(&mut Decoder::new(buf)).ok()?;
        if msg.opcode() != Opcode::BootRequest {
            return None;
        }
        let opts = msg.opts();
        let kind = opts.msg_type()?;
        let ch = msg.chaddr();
        let mut chaddr = [0u8; 16];
        let n = ch.len().min(16);
        chaddr[..n].copy_from_slice(&ch[..n]);
        let mut mac = [0u8; 6];
        mac.copy_from_slice(&chaddr[..6]);
        let vendor_class = match opts.get(OptionCode::ClassIdentifier) {
            Some(DhcpOption::ClassIdentifier(v)) => Some(String::from_utf8_lossy(v).into_owned()),
            _ => None,
        };
        let is_ipxe = match opts.get(OptionCode::UserClass) {
            Some(DhcpOption::UserClass(v)) => v.windows(4).any(|w| w == b"iPXE"),
            _ => false,
        };
        let arch = match opts.get(OptionCode::ClientSystemArchitecture) {
            Some(DhcpOption::ClientSystemArchitecture(a)) => Arch::from_option93(u16::from(*a)),
            _ => None,
        }
        .or_else(|| vendor_class.as_deref().and_then(Arch::from_vendor_class));
        let ip_opt = |code| match opts.get(code) {
            Some(DhcpOption::RequestedIpAddress(ip)) | Some(DhcpOption::ServerIdentifier(ip)) => {
                Some(*ip)
            }
            _ => None,
        };
        let client_uuid = match opts.get(OptionCode::ClientMachineIdentifier) {
            Some(DhcpOption::ClientMachineIdentifier(v)) => Some(v.clone()),
            _ => None,
        };
        let param_list = match opts.get(OptionCode::ParameterRequestList) {
            Some(DhcpOption::ParameterRequestList(v)) => v.iter().map(|c| u8::from(*c)).collect(),
            _ => Vec::new(),
        };
        let max_message = match opts.get(OptionCode::MaxMessageSize) {
            Some(DhcpOption::MaxMessageSize(n)) => usize::from(*n).saturating_sub(28),
            _ => DEFAULT_MAX_MESSAGE,
        }
        .max(DEFAULT_MAX_MESSAGE);
        let hostname = match opts.get(OptionCode::Hostname) {
            Some(DhcpOption::Hostname(h)) => Some(h.clone()),
            _ => None,
        };
        Some(Request {
            kind,
            xid: msg.xid(),
            flags: msg.flags().into(),
            ciaddr: msg.ciaddr(),
            giaddr: msg.giaddr(),
            htype: u8::from(msg.htype()),
            chaddr,
            mac,
            arch,
            vendor_class,
            is_ipxe,
            requested_ip: ip_opt(OptionCode::RequestedIpAddress),
            server_id: ip_opt(OptionCode::ServerIdentifier),
            client_uuid,
            param_list,
            max_message,
            hostname,
        })
    }

    /// A PXE ROM or iPXE (vendor class "PXEClient...").
    pub fn is_pxe(&self) -> bool {
        self.vendor_class
            .as_deref()
            .is_some_and(|v| v.starts_with("PXEClient"))
    }

    pub fn wants(&self, code: u8) -> bool {
        self.param_list.contains(&code)
    }

    pub fn broadcast_flag(&self) -> bool {
        self.flags & 0x8000 != 0
    }
}

/// A reply under construction. Options are encoded in insertion order.
#[derive(Debug, Clone)]
pub struct Reply {
    pub xid: u32,
    pub flags: u16,
    pub htype: u8,
    pub chaddr: [u8; 16],
    pub ciaddr: Ipv4Addr,
    pub yiaddr: Ipv4Addr,
    pub siaddr: Ipv4Addr,
    pub giaddr: Ipv4Addr,
    pub file: String,
    pub options: Vec<(u8, Vec<u8>)>,
}

impl Reply {
    pub fn to(req: &Request, kind: MessageType, server: Ipv4Addr) -> Self {
        let mut r = Reply {
            xid: req.xid,
            flags: req.flags & 0x8000,
            htype: req.htype,
            chaddr: req.chaddr,
            ciaddr: Ipv4Addr::UNSPECIFIED,
            yiaddr: Ipv4Addr::UNSPECIFIED,
            siaddr: Ipv4Addr::UNSPECIFIED,
            giaddr: req.giaddr,
            file: String::new(),
            options: Vec::new(),
        };
        r.push(opt::MESSAGE_TYPE, vec![u8::from(kind)]);
        r.push(opt::SERVER_ID, server.octets().to_vec());
        r
    }

    pub fn push(&mut self, code: u8, data: Vec<u8>) {
        self.options.push((code, data));
    }

    pub fn push_ip(&mut self, code: u8, ip: Ipv4Addr) {
        self.push(code, ip.octets().to_vec());
    }

    pub fn push_u32(&mut self, code: u8, v: u32) {
        self.push(code, v.to_be_bytes().to_vec());
    }

    pub fn option(&self, code: u8) -> Option<&[u8]> {
        self.options
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, d)| d.as_slice())
    }

    /// The boot file name, from option 67 or the `file` field.
    pub fn boot_file(&self) -> Option<String> {
        if let Some(f) = self.option(opt::BOOTFILE) {
            return Some(String::from_utf8_lossy(f).into_owned());
        }
        (!self.file.is_empty()).then(|| self.file.clone())
    }

    pub fn kind(&self) -> MessageType {
        MessageType::from(self.options[0].1[0])
    }

    /// Encodes the packet, at least 300 bytes and at most `max` bytes.
    /// Options that don't fit are dropped from the end (the important ones
    /// come first), never split across the limit.
    pub fn encode(&self, max: usize) -> Vec<u8> {
        let mut b = Vec::with_capacity(MIN_PACKET.max(576));
        b.push(2); // BOOTREPLY
        b.push(self.htype);
        b.push(if self.htype == 1 { 6 } else { 16 });
        b.push(0); // hops
        b.extend_from_slice(&self.xid.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes()); // secs
        b.extend_from_slice(&self.flags.to_be_bytes());
        for ip in [self.ciaddr, self.yiaddr, self.siaddr, self.giaddr] {
            b.extend_from_slice(&ip.octets());
        }
        b.extend_from_slice(&self.chaddr);
        b.extend_from_slice(&[0u8; 64]); // sname
        let mut file = [0u8; 128];
        let f = self.file.as_bytes();
        let n = f.len().min(127);
        file[..n].copy_from_slice(&f[..n]);
        b.extend_from_slice(&file);
        b.extend_from_slice(&[99, 130, 83, 99]); // magic cookie
        let max = max.max(MIN_PACKET);
        for (code, data) in &self.options {
            let mut enc = Vec::with_capacity(data.len() + 4);
            // RFC 3396: long options are split into consecutive instances.
            if data.is_empty() {
                enc.extend_from_slice(&[*code, 0]);
            }
            for chunk in data.chunks(255) {
                enc.push(*code);
                enc.push(chunk.len() as u8);
                enc.extend_from_slice(chunk);
            }
            if b.len() + enc.len() + 1 > max {
                break;
            }
            b.extend_from_slice(&enc);
        }
        b.push(opt::END);
        if b.len() < MIN_PACKET {
            b.resize(MIN_PACKET, 0);
        }
        b
    }
}

/// PXE vendor options (option 43): discovery control = 8, "download the boot
/// file from the offer's file name, no boot server discovery".
pub fn pxe_vendor_options() -> Vec<u8> {
    vec![6, 1, 8, 255]
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use dhcproto::v4::{self, Encodable, Encoder};

    /// A request like an OVMF PXE ROM sends.
    pub fn request(kind: MessageType, arch: u16, ipxe: bool) -> Vec<u8> {
        let mut m = Message::default();
        m.set_xid(0x1234_5678)
            .set_flags(v4::Flags::default().set_broadcast())
            .set_chaddr(&[0xbc, 0x24, 0x11, 0x1f, 0xbe, 0x79]);
        let o = m.opts_mut();
        o.insert(DhcpOption::MessageType(kind));
        o.insert(DhcpOption::ClassIdentifier(
            format!("PXEClient:Arch:{arch:05}:UNDI:003016").into_bytes(),
        ));
        o.insert(DhcpOption::ClientSystemArchitecture(
            v4::Architecture::from(arch),
        ));
        o.insert(DhcpOption::ClientMachineIdentifier(vec![0; 17]));
        o.insert(DhcpOption::MaxMessageSize(1472));
        o.insert(DhcpOption::ParameterRequestList(vec![
            OptionCode::SubnetMask,
            OptionCode::Router,
            OptionCode::DomainNameServer,
            OptionCode::BootfileName,
        ]));
        if ipxe {
            o.insert(DhcpOption::UserClass(b"iPXE".to_vec()));
        }
        let mut buf = Vec::new();
        m.encode(&mut Encoder::new(&mut buf)).unwrap();
        buf
    }

    #[test]
    fn parses_pxe_request() {
        let r = Request::parse(&request(MessageType::Discover, 7, false)).unwrap();
        assert_eq!(r.kind, MessageType::Discover);
        assert_eq!(r.arch, Some(Arch::X64Efi));
        assert!(r.is_pxe() && !r.is_ipxe);
        assert!(r.broadcast_flag());
        assert_eq!(r.mac, [0xbc, 0x24, 0x11, 0x1f, 0xbe, 0x79]);
        assert_eq!(r.max_message, 1472 - 28);
        assert!(r.wants(opt::BOOTFILE));
        let r = Request::parse(&request(MessageType::Discover, 0, true)).unwrap();
        assert!(r.is_ipxe);
        assert_eq!(r.arch, Some(Arch::Bios));
    }

    #[test]
    fn rejects_garbage_and_replies() {
        assert!(Request::parse(&[0u8; 10]).is_none());
        let mut reply = request(MessageType::Offer, 7, false);
        reply[0] = 2;
        assert!(Request::parse(&reply).is_none());
    }

    #[test]
    fn encoding_is_padded_ordered_and_decodable() {
        let req = Request::parse(&request(MessageType::Discover, 7, false)).unwrap();
        let mut r = Reply::to(&req, MessageType::Offer, Ipv4Addr::new(10, 99, 0, 1));
        r.yiaddr = Ipv4Addr::new(10, 99, 0, 100);
        r.push_u32(opt::LEASE, 3600);
        r.push_ip(opt::SUBNET_MASK, Ipv4Addr::new(255, 255, 255, 0));
        let b = r.encode(req.max_message);
        assert_eq!(b.len(), MIN_PACKET);
        // Message type comes right after the magic cookie.
        assert_eq!(&b[236..243], &[99, 130, 83, 99, 53, 1, 2]);
        let m = Message::decode(&mut Decoder::new(&b)).unwrap();
        assert_eq!(m.yiaddr(), Ipv4Addr::new(10, 99, 0, 100));
        assert_eq!(m.opts().msg_type(), Some(MessageType::Offer));
        assert_eq!(m.xid(), 0x1234_5678);
        assert!(m.flags().broadcast());
    }

    #[test]
    fn long_options_split_and_size_limit_respected() {
        let req = Request::parse(&request(MessageType::Discover, 7, false)).unwrap();
        let mut r = Reply::to(&req, MessageType::Offer, Ipv4Addr::new(10, 99, 0, 1));
        r.push(opt::MESSAGE, vec![b'x'; 300]);
        let b = r.encode(1000);
        let m = Message::decode(&mut Decoder::new(&b)).unwrap();
        match m.opts().get(OptionCode::Message) {
            Some(DhcpOption::Message(s)) => assert_eq!(s.len(), 300),
            o => panic!("{o:?}"),
        }
        // Too big for the limit: dropped, packet still valid.
        let b = r.encode(400);
        assert!(b.len() <= 400);
        let m = Message::decode(&mut Decoder::new(&b)).unwrap();
        assert!(m.opts().get(OptionCode::Message).is_none());
        assert_eq!(m.opts().msg_type(), Some(MessageType::Offer));
    }
}
