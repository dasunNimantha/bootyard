//! Read-only TFTP server (RFC 1350) with the option extensions PXE ROMs use:
//! blksize (RFC 2348), timeout and tsize (RFC 2349) and windowsize
//! (RFC 7440).
//!
//! Firmware quirks handled on purpose:
//! - Many PXE ROMs ask for `tsize` first and then abort with an ERROR
//!   after the OACK; that is a size probe and ends quietly.
//! - Duplicate ACKs don't trigger retransmission (the "Sorcerer's
//!   Apprentice" bug); only a timeout or, with windowsize, an ACK for an
//!   earlier block does.
//! - Block numbers roll over from 65535 to 0 for files over 32 MB at 512
//!   bytes per block.
//! - The block size is capped so a block fits a 1500-byte Ethernet frame.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::Semaphore;
use tokio::time::timeout;

const RRQ: u16 = 1;
const WRQ: u16 = 2;
const DATA: u16 = 3;
const ACK: u16 = 4;
const ERROR: u16 = 5;
const OACK: u16 = 6;

const ERR_NOT_FOUND: u16 = 1;
const ERR_ACCESS: u16 = 2;
const ERR_ILLEGAL: u16 = 4;

/// 1500 - IP (20) - UDP (8) - TFTP header (4).
const MAX_WINDOW: u16 = 16;
const MAX_TRANSFERS: usize = 64;

/// The file contents for a requested path, if any.
pub type Resolver = Arc<dyn Fn(&str, Ipv4Addr) -> Option<Arc<[u8]>> + Send + Sync>;

/// Transfers one client address may have running at once.
const MAX_PER_PEER: usize = 4;

pub async fn serve(
    sock: UdpSocket,
    local: Ipv4Addr,
    resolve: Resolver,
    opts: crate::config::Tftp,
) -> std::io::Result<()> {
    let limit = Arc::new(Semaphore::new(MAX_TRANSFERS));
    let per_peer: Arc<std::sync::Mutex<std::collections::HashMap<Ipv4Addr, usize>>> =
        Arc::default();
    let mut buf = vec![0u8; 1500];
    loop {
        let (n, peer) = sock.recv_from(&mut buf).await?;
        let SocketAddr::V4(peer) = peer else { continue };
        let Some(req) = parse_request(&buf[..n]) else {
            continue;
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            tracing::warn!(%peer, "TFTP: too many transfers, dropping request");
            continue;
        };
        {
            let mut g = per_peer.lock().unwrap_or_else(|e| e.into_inner());
            let n = g.entry(*peer.ip()).or_insert(0);
            if *n >= MAX_PER_PEER {
                tracing::warn!(%peer, "TFTP: too many transfers from this address");
                continue;
            }
            *n += 1;
        }
        let resolve = resolve.clone();
        let opts = opts.clone();
        let per_peer = per_peer.clone();
        let ip = *peer.ip();
        tokio::spawn(async move {
            let _permit = permit;
            let _release = PeerSlot(per_peer, ip);
            // Boot loaders are at most a few MB: a transfer that takes this
            // long is stuck or hostile.
            let deadline = Duration::from_secs(300);
            if let Ok(Err(e)) =
                timeout(deadline, transfer(req, peer.into(), local, resolve, opts)).await
            {
                tracing::debug!(%peer, "TFTP transfer ended: {e}");
            }
        });
    }
}

/// Gives a per-address transfer slot back when the transfer ends.
struct PeerSlot(
    Arc<std::sync::Mutex<std::collections::HashMap<Ipv4Addr, usize>>>,
    Ipv4Addr,
);

impl Drop for PeerSlot {
    fn drop(&mut self) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                g.remove(&self.1);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    write: bool,
    path: String,
    blksize: Option<usize>,
    timeout: Option<u64>,
    tsize: bool,
    windowsize: Option<u16>,
}

fn parse_request(b: &[u8]) -> Option<Request> {
    if b.len() < 4 {
        return None;
    }
    let op = u16::from_be_bytes([b[0], b[1]]);
    if op != RRQ && op != WRQ {
        return None;
    }
    let mut fields = b[2..].split(|c| *c == 0);
    let path = String::from_utf8_lossy(fields.next()?).into_owned();
    let _mode = fields.next()?;
    let mut r = Request {
        write: op == WRQ,
        path,
        blksize: None,
        timeout: None,
        tsize: false,
        windowsize: None,
    };
    while let (Some(k), Some(v)) = (fields.next(), fields.next()) {
        let k = String::from_utf8_lossy(k).to_ascii_lowercase();
        let v = String::from_utf8_lossy(v);
        match k.as_str() {
            "blksize" => r.blksize = v.parse().ok().filter(|n| (8..=65464).contains(n)),
            "timeout" => r.timeout = v.parse().ok().filter(|n| (1..=255).contains(n)),
            "tsize" => r.tsize = true,
            "windowsize" => r.windowsize = v.parse().ok().filter(|n| (1..=65535).contains(n)),
            _ => {}
        }
    }
    Some(r)
}

fn error_packet(code: u16, msg: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(5 + msg.len());
    p.extend_from_slice(&ERROR.to_be_bytes());
    p.extend_from_slice(&code.to_be_bytes());
    p.extend_from_slice(msg.as_bytes());
    p.push(0);
    p
}

async fn transfer(
    req: Request,
    peer: SocketAddr,
    local: Ipv4Addr,
    resolve: Resolver,
    opts: crate::config::Tftp,
) -> std::io::Result<()> {
    let sock = UdpSocket::bind((local, 0)).await?;
    sock.connect(peer).await?;
    if req.write {
        sock.send(&error_packet(ERR_ACCESS, "read-only server"))
            .await?;
        return Ok(());
    }
    let SocketAddr::V4(p4) = peer else {
        return Ok(());
    };
    let Some(data) = resolve(&req.path, *p4.ip()) else {
        sock.send(&error_packet(ERR_NOT_FOUND, "file not found"))
            .await?;
        return Ok(());
    };
    let max_blk = opts.max_blksize;
    let blksize = req.blksize.map_or(512, |b| b.min(max_blk));
    // The client may ask for up to 255 s; waiting that long per packet would
    // let a few requests hold every transfer slot.
    let wait = Duration::from_secs(
        req.timeout
            .unwrap_or(opts.timeout_secs)
            .min(opts.timeout_secs.max(5)),
    );
    let window = req.windowsize.map_or(1, |w| w.min(MAX_WINDOW));
    let mut recv = vec![0u8; 1500];

    // Option acknowledgement, if the client asked for options.
    let mut oack = Vec::new();
    if let Some(b) = req.blksize {
        oack.push(("blksize", b.min(max_blk).to_string()));
    }
    if let Some(t) = req.timeout {
        oack.push(("timeout", t.to_string()));
    }
    if req.tsize {
        oack.push(("tsize", data.len().to_string()));
    }
    if req.windowsize.is_some() {
        oack.push(("windowsize", window.to_string()));
    }
    if !oack.is_empty() {
        let mut p = OACK.to_be_bytes().to_vec();
        for (k, v) in &oack {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        let mut tries = 0;
        loop {
            sock.send(&p).await?;
            match timeout(wait, sock.recv(&mut recv)).await {
                Ok(Ok(n)) if n >= 4 => {
                    let op = u16::from_be_bytes([recv[0], recv[1]]);
                    let blk = u16::from_be_bytes([recv[2], recv[3]]);
                    if op == ACK && blk == 0 {
                        break;
                    }
                    if op == ERROR {
                        // tsize probe: the client only wanted the size.
                        return Ok(());
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    tries += 1;
                    if tries >= opts.retries {
                        return Ok(());
                    }
                }
            }
        }
    }

    // Blocks are numbered from 1; `total` includes the final short (possibly
    // empty) block.
    let total = data.len() as u64 / blksize as u64 + 1;
    let block = |n: u64| -> Vec<u8> {
        let start = ((n - 1) as usize).saturating_mul(blksize).min(data.len());
        let end = (start + blksize).min(data.len());
        let mut p = Vec::with_capacity(4 + end - start);
        p.extend_from_slice(&DATA.to_be_bytes());
        p.extend_from_slice(&(n as u16).to_be_bytes());
        p.extend_from_slice(&data[start..end]);
        p
    };
    let mut acked: u64 = 0;
    let mut tries = 0;
    while acked < total {
        let last = (acked + u64::from(window)).min(total);
        for n in acked + 1..=last {
            sock.send(&block(n)).await?;
        }
        // Wait for an ACK inside the window sent.
        loop {
            match timeout(wait, sock.recv(&mut recv)).await {
                Ok(Ok(n)) if n >= 4 => {
                    let op = u16::from_be_bytes([recv[0], recv[1]]);
                    if op == ERROR {
                        return Ok(());
                    }
                    if op != ACK {
                        continue;
                    }
                    let blk = u16::from_be_bytes([recv[2], recv[3]]);
                    // Map the 16-bit number back into the window.
                    let Some(n) = (acked + 1..=last).find(|n| *n as u16 == blk) else {
                        // Duplicate or stale ACK: ignore (no retransmit).
                        continue;
                    };
                    acked = n;
                    tries = 0;
                    break;
                }
                Ok(Ok(_)) => continue,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    tries += 1;
                    if tries >= opts.retries {
                        return Ok(());
                    }
                    break; // resend from acked + 1
                }
            }
        }
    }
    Ok(())
}

/// A TFTP error for requests we refuse outright (used by tests).
#[allow(dead_code)]
fn illegal() -> Vec<u8> {
    error_packet(ERR_ILLEGAL, "illegal operation")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn server(files: Vec<(&'static str, Vec<u8>)>) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let files: Vec<(String, Arc<[u8]>)> = files
            .into_iter()
            .map(|(n, d)| (n.to_string(), Arc::from(d)))
            .collect();
        let resolve: Resolver = Arc::new(move |p: &str, _ip| {
            files.iter().find(|(n, _)| n == p).map(|(_, d)| d.clone())
        });
        tokio::spawn(serve(
            sock,
            Ipv4Addr::LOCALHOST,
            resolve,
            crate::config::Tftp::default(),
        ));
        addr
    }

    fn rrq(path: &str, opts: &[(&str, &str)]) -> Vec<u8> {
        let mut p = RRQ.to_be_bytes().to_vec();
        p.extend_from_slice(path.as_bytes());
        p.push(0);
        p.extend_from_slice(b"octet\0");
        for (k, v) in opts {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        p
    }

    /// A simple client: returns the file, the OACK options and the number
    /// of DATA packets seen.
    async fn get(
        server: SocketAddr,
        path: &str,
        opts: &[(&str, &str)],
        ack_every: u16,
    ) -> Result<(Vec<u8>, Vec<(String, String)>), u16> {
        let c = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        c.send_to(&rrq(path, opts), server).await.unwrap();
        let mut buf = vec![0u8; 70000];
        let mut out = Vec::new();
        let mut oack = Vec::new();
        let mut expect: u16 = 1;
        let mut blksize = 512;
        let mut since_ack = 0u16;
        loop {
            let (n, from) = timeout(Duration::from_secs(5), c.recv_from(&mut buf))
                .await
                .expect("timeout")
                .unwrap();
            let op = u16::from_be_bytes([buf[0], buf[1]]);
            match op {
                OACK => {
                    let mut f = buf[2..n].split(|c| *c == 0);
                    while let (Some(k), Some(v)) = (f.next(), f.next()) {
                        if k.is_empty() {
                            break;
                        }
                        let (k, v) = (
                            String::from_utf8_lossy(k).into_owned(),
                            String::from_utf8_lossy(v).into_owned(),
                        );
                        if k == "blksize" {
                            blksize = v.parse().unwrap();
                        }
                        oack.push((k, v));
                    }
                    c.send_to(&[0, 4, 0, 0], from).await.unwrap();
                }
                DATA => {
                    let blk = u16::from_be_bytes([buf[2], buf[3]]);
                    if blk != expect {
                        continue;
                    }
                    out.extend_from_slice(&buf[4..n]);
                    expect = expect.wrapping_add(1);
                    since_ack += 1;
                    let last = n - 4 < blksize;
                    if since_ack == ack_every || last {
                        let mut a = vec![0, 4];
                        a.extend_from_slice(&blk.to_be_bytes());
                        c.send_to(&a, from).await.unwrap();
                        since_ack = 0;
                    }
                    if last {
                        return Ok((out, oack));
                    }
                }
                ERROR => return Err(u16::from_be_bytes([buf[2], buf[3]])),
                _ => {}
            }
        }
    }

    fn content(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 % 251) as u8).collect()
    }

    #[tokio::test]
    async fn plain_and_options() {
        let s = server(vec![
            ("a", content(5000)),
            ("empty", vec![]),
            ("exact", content(1024)),
        ])
        .await;
        assert_eq!(get(s, "a", &[], 1).await.unwrap().0, content(5000));
        assert_eq!(get(s, "empty", &[], 1).await.unwrap().0, Vec::<u8>::new());
        // A multiple of the block size ends with an empty block.
        assert_eq!(get(s, "exact", &[], 1).await.unwrap().0, content(1024));
        let (d, o) = get(s, "a", &[("blksize", "1432"), ("tsize", "0")], 1)
            .await
            .unwrap();
        assert_eq!(d, content(5000));
        assert!(o.contains(&("blksize".into(), "1432".into())));
        assert!(o.contains(&("tsize".into(), "5000".into())));
        // Too-large block sizes are capped to the Ethernet MTU.
        let (_, o) = get(s, "a", &[("blksize", "65464")], 1).await.unwrap();
        assert!(o.contains(&("blksize".into(), "1468".into())));
        assert_eq!(get(s, "missing", &[], 1).await, Err(ERR_NOT_FOUND));
    }

    #[tokio::test]
    async fn windowsize() {
        let s = server(vec![("w", content(100_000))]).await;
        let (d, o) = get(s, "w", &[("blksize", "1024"), ("windowsize", "8")], 8)
            .await
            .unwrap();
        assert_eq!(d, content(100_000));
        assert!(o.contains(&("windowsize".into(), "8".into())));
    }

    #[tokio::test]
    async fn block_numbers_roll_over() {
        // 70000 blocks of 8 bytes: past 65535.
        let s = server(vec![("big", content(8 * 70_000 + 3))]).await;
        let (d, _) = get(s, "big", &[("blksize", "8")], 1).await.unwrap();
        assert_eq!(d.len(), 8 * 70_000 + 3);
        assert_eq!(d, content(8 * 70_000 + 3));
    }

    #[tokio::test]
    async fn tsize_probe_then_error_is_quiet() {
        let s = server(vec![("a", content(5000))]).await;
        let c = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        c.send_to(&rrq("a", &[("tsize", "0")]), s).await.unwrap();
        let mut buf = [0u8; 600];
        let (n, from) = c.recv_from(&mut buf).await.unwrap();
        assert_eq!(u16::from_be_bytes([buf[0], buf[1]]), OACK);
        assert!(String::from_utf8_lossy(&buf[2..n]).contains("5000"));
        c.send_to(&error_packet(8, "probe"), from).await.unwrap();
        // The server stops: nothing more arrives.
        assert!(
            timeout(Duration::from_millis(1500), c.recv_from(&mut buf))
                .await
                .is_err()
        );
        // And it still serves the real request afterwards.
        assert_eq!(get(s, "a", &[], 1).await.unwrap().0, content(5000));
    }

    #[tokio::test]
    async fn writes_are_refused() {
        let s = server(vec![]).await;
        let c = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut w = rrq("x", &[]);
        w[1] = 2;
        c.send_to(&w, s).await.unwrap();
        let mut buf = [0u8; 100];
        let (_, _) = c.recv_from(&mut buf).await.unwrap();
        assert_eq!(u16::from_be_bytes([buf[0], buf[1]]), ERROR);
        assert_eq!(u16::from_be_bytes([buf[2], buf[3]]), ERR_ACCESS);
    }

    #[test]
    fn parse() {
        let r = parse_request(&rrq(
            "/x64/shim.efi",
            &[("BLKSIZE", "1456"), ("tsize", "0")],
        ))
        .unwrap();
        assert_eq!(r.path, "/x64/shim.efi");
        assert_eq!(r.blksize, Some(1456));
        assert!(r.tsize);
        assert!(
            parse_request(&rrq("a", &[("blksize", "4")]))
                .unwrap()
                .blksize
                .is_none()
        );
        assert!(parse_request(&[0, 3, 0, 1]).is_none());
        let _ = illegal();
    }
}
