//! Interface lookup and UDP sockets that know which interface a packet came
//! in on (IP_PKTINFO), so DHCP works on one interface of a multi-homed host
//! without SO_BINDTODEVICE (which needs CAP_NET_RAW).

use std::io::{self, IoSlice, IoSliceMut};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::AsRawFd;

use nix::sys::socket::{
    self, AddressFamily, ControlMessage, ControlMessageOwned, MsgFlags, SockFlag, SockType,
    SockaddrIn, sockopt,
};
use tokio::io::Interest;
use tokio::net::UdpSocket;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Iface {
    pub index: u32,
    pub addr: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

impl Iface {
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.addr) | !u32::from(self.netmask))
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        let m = u32::from(self.netmask);
        u32::from(ip) & m == u32::from(self.addr) & m
    }
}

/// This host's IPv4 addresses (interface, address, netmask), loopback
/// excluded, in the system's order.
pub fn ipv4_addresses() -> Vec<(String, Ipv4Addr, Ipv4Addr)> {
    let Ok(addrs) = nix::ifaddrs::getifaddrs() else {
        return Vec::new();
    };
    addrs
        .filter_map(|ifa| {
            let a = ifa.address.as_ref()?.as_sockaddr_in()?.ip();
            let m = ifa.netmask.as_ref()?.as_sockaddr_in()?.ip();
            (!a.is_loopback()).then_some((ifa.interface_name, a, m))
        })
        .collect()
}

/// The interface's index and IPv4 address (`want`, or the first one).
pub fn lookup_iface(name: &str, want: Option<Ipv4Addr>) -> io::Result<Iface> {
    let index = nix::net::if_::if_nametoindex(name)
        .map_err(|e| io::Error::other(format!("interface {name}: {e}")))?;
    for ifa in nix::ifaddrs::getifaddrs().map_err(io::Error::other)? {
        if ifa.interface_name != name {
            continue;
        }
        let (Some(a), Some(m)) = (
            ifa.address.as_ref().and_then(|a| a.as_sockaddr_in()),
            ifa.netmask.as_ref().and_then(|a| a.as_sockaddr_in()),
        ) else {
            continue;
        };
        let addr = a.ip();
        if want.is_none_or(|w| w == addr) {
            return Ok(Iface {
                index,
                addr,
                netmask: m.ip(),
            });
        }
    }
    Err(io::Error::other(match want {
        Some(w) => format!("interface {name} has no address {w}"),
        None => format!("interface {name} has no IPv4 address"),
    }))
}

/// A UDP socket with per-packet interface information.
pub struct PktSocket {
    sock: UdpSocket,
}

pub struct Received {
    pub len: usize,
    pub from: SocketAddrV4,
    /// Index of the interface it arrived on (0 if unknown).
    pub ifindex: u32,
}

impl PktSocket {
    /// Binds `addr` with SO_REUSEADDR, SO_BROADCAST and IP_PKTINFO.
    pub fn bind(addr: SocketAddrV4) -> io::Result<Self> {
        let fd = socket::socket(
            AddressFamily::Inet,
            SockType::Datagram,
            SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
            None,
        )?;
        socket::setsockopt(&fd, sockopt::ReuseAddr, &true)?;
        socket::setsockopt(&fd, sockopt::Broadcast, &true)?;
        socket::setsockopt(&fd, sockopt::Ipv4PacketInfo, &true)?;
        socket::bind(fd.as_raw_fd(), &SockaddrIn::from(addr))
            .map_err(|e| io::Error::other(format!("bind {addr}: {e}")))?;
        let std_sock = std::net::UdpSocket::from(fd);
        Ok(PktSocket {
            sock: UdpSocket::from_std(std_sock)?,
        })
    }

    pub async fn recv(&self, buf: &mut [u8]) -> io::Result<Received> {
        loop {
            self.sock.readable().await?;
            let r = self.sock.try_io(Interest::READABLE, || {
                let mut iov = [IoSliceMut::new(buf)];
                let mut cmsg = nix::cmsg_space!(libc::in_pktinfo);
                let msg = socket::recvmsg::<SockaddrIn>(
                    self.sock.as_raw_fd(),
                    &mut iov,
                    Some(&mut cmsg),
                    MsgFlags::empty(),
                )
                .map_err(io::Error::from)?;
                let mut ifindex = 0;
                if let Ok(cmsgs) = msg.cmsgs() {
                    for c in cmsgs {
                        if let ControlMessageOwned::Ipv4PacketInfo(info) = c {
                            ifindex = info.ipi_ifindex as u32;
                        }
                    }
                }
                let from = msg
                    .address
                    .map(|a| SocketAddrV4::new(a.ip(), a.port()))
                    .unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
                Ok(Received {
                    len: msg.bytes,
                    from,
                    ifindex,
                })
            });
            match r {
                Ok(r) => return Ok(r),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Sends out of interface `ifindex` with source address `src`.
    pub async fn send_via(
        &self,
        data: &[u8],
        to: SocketAddrV4,
        ifindex: u32,
        src: Ipv4Addr,
    ) -> io::Result<()> {
        let info = libc::in_pktinfo {
            ipi_ifindex: ifindex as libc::c_int,
            ipi_spec_dst: libc::in_addr {
                s_addr: u32::from(src).to_be(),
            },
            ipi_addr: libc::in_addr { s_addr: 0 },
        };
        loop {
            self.sock.writable().await?;
            let r = self.sock.try_io(Interest::WRITABLE, || {
                let iov = [IoSlice::new(data)];
                let cmsg = [ControlMessage::Ipv4PacketInfo(&info)];
                socket::sendmsg(
                    self.sock.as_raw_fd(),
                    &iov,
                    &cmsg,
                    MsgFlags::empty(),
                    Some(&SockaddrIn::from(to)),
                )
                .map_err(io::Error::from)
            });
            match r {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_and_contains() {
        let i = Iface {
            index: 2,
            addr: Ipv4Addr::new(10, 99, 0, 1),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
        };
        assert_eq!(i.broadcast(), Ipv4Addr::new(10, 99, 0, 255));
        assert!(i.contains(Ipv4Addr::new(10, 99, 0, 200)));
        assert!(!i.contains(Ipv4Addr::new(10, 98, 0, 200)));
    }

    #[test]
    fn loopback_lookup() {
        let i = lookup_iface("lo", None).unwrap();
        assert_eq!(i.addr, Ipv4Addr::LOCALHOST);
    }

    #[tokio::test]
    async fn pktinfo_round_trip() {
        let a = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = a.sock.local_addr().unwrap().port();
        let b = PktSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let lo = lookup_iface("lo", None).unwrap();
        b.send_via(
            b"hi",
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            lo.index,
            Ipv4Addr::LOCALHOST,
        )
        .await
        .unwrap();
        let mut buf = [0u8; 16];
        let r = a.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..r.len], b"hi");
        assert_eq!(r.ifindex, lo.index);
    }
}
