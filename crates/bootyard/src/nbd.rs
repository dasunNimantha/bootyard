//! Read-only NBD server (fixed newstyle handshake), serving the virtual
//! images to Linux live systems as their boot medium.
//!
//! Protocol: https://github.com/NetworkBlockDevice/nbd/blob/master/doc/proto.md
//! Supported: NBD_OPT_EXPORT_NAME, NBD_OPT_GO, NBD_OPT_INFO, NBD_OPT_LIST,
//! NBD_OPT_ABORT; commands READ, FLUSH and DISC. Writes are refused (EPERM).

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::{TcpListener, TcpStream};

use crate::viso::VirtualImage;

const NBDMAGIC: u64 = 0x4e42_444d_4147_4943; // "NBDMAGIC"
const IHAVEOPT: u64 = 0x4948_4156_454f_5054; // "IHAVEOPT"
const REPLY_MAGIC: u64 = 0x0003_e889_0455_65a9;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const SIMPLE_REPLY_MAGIC: u32 = 0x6744_6698;

const FLAG_FIXED_NEWSTYLE: u16 = 1;
const FLAG_NO_ZEROES: u16 = 2;

const OPT_EXPORT_NAME: u32 = 1;
const OPT_ABORT: u32 = 2;
const OPT_LIST: u32 = 3;
const OPT_INFO: u32 = 6;
const OPT_GO: u32 = 7;

const REP_ACK: u32 = 1;
const REP_SERVER: u32 = 2;
const REP_INFO: u32 = 3;
const REP_ERR_UNSUP: u32 = 0x8000_0001;
const REP_ERR_INVALID: u32 = 0x8000_0003;
const REP_ERR_UNKNOWN: u32 = 0x8000_0006;

const INFO_EXPORT: u16 = 0;
const INFO_BLOCK_SIZE: u16 = 3;

// Transmission flags: HAS_FLAGS, READ_ONLY, SEND_FLUSH, CAN_MULTI_CONN.
const TX_FLAGS: u16 = 1 | 2 | 4 | 256;

const CMD_READ: u16 = 0;
const CMD_WRITE: u16 = 1;
const CMD_DISC: u16 = 2;
const CMD_FLUSH: u16 = 3;

const EPERM: u32 = 1;
const EIO: u32 = 5;
const EINVAL: u32 = 22;

const MAX_READ: u32 = 32 << 20;
const MAX_OPTION: u32 = 64 << 10;

/// An image to serve: the base file and its virtual layout.
#[derive(Clone)]
pub struct Export {
    pub file: std::path::PathBuf,
    pub image: Arc<VirtualImage>,
}

/// Finds an export by name, and lists them.
pub trait Exports: Send + Sync + 'static {
    fn get(&self, name: &str) -> Option<Export>;
    fn names(&self) -> Vec<String>;
    /// Called once a client has chosen an export.
    fn attached(&self, _peer: SocketAddr, _name: &str) {}
}

/// At most this many NBD connections at once (each live system uses one).
const MAX_CONNECTIONS: usize = 256;
/// A connection with no request for this long is closed (the kernel client
/// reconnects when needed).
const IDLE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

pub async fn serve(listener: TcpListener, exports: Arc<dyn Exports>) -> std::io::Result<()> {
    let limit = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                // Out of file descriptors and the like: wait, don't exit.
                tracing::warn!("NBD accept: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            tracing::warn!(%peer, "NBD: too many connections, refusing");
            continue;
        };
        let _ = sock.set_nodelay(true);
        let exports = exports.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = connection(sock, peer, exports).await {
                tracing::debug!(%peer, "NBD connection ended: {e}");
            }
        });
    }
}

/// Reads the next request header field, closing idle connections.
async fn idle_read_u32<R: AsyncReadExt + Unpin>(r: &mut R) -> std::io::Result<u32> {
    tokio::time::timeout(IDLE, r.read_u32())
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "idle"))?
}

async fn connection(
    sock: TcpStream,
    peer: SocketAddr,
    exports: Arc<dyn Exports>,
) -> std::io::Result<()> {
    let (r, w) = sock.into_split();
    let mut r = BufReader::new(r);
    let mut w = BufWriter::new(w);
    w.write_u64(NBDMAGIC).await?;
    w.write_u64(IHAVEOPT).await?;
    w.write_u16(FLAG_FIXED_NEWSTYLE | FLAG_NO_ZEROES).await?;
    w.flush().await?;
    let client_flags = r.read_u32().await?;
    let no_zeroes = client_flags & u32::from(FLAG_NO_ZEROES) != 0;

    // Option haggling.
    let (name, export) = loop {
        if r.read_u64().await? != IHAVEOPT {
            return Ok(());
        }
        let opt = r.read_u32().await?;
        let len = r.read_u32().await?;
        if len > MAX_OPTION {
            return Ok(());
        }
        let mut data = vec![0u8; len as usize];
        r.read_exact(&mut data).await?;
        match opt {
            OPT_EXPORT_NAME => {
                let name = String::from_utf8_lossy(&data).into_owned();
                let Some(e) = lookup(&exports, &name).await else {
                    // No error reply exists for this option: hang up.
                    return Ok(());
                };
                w.write_u64(e.image.len()).await?;
                w.write_u16(TX_FLAGS).await?;
                if !no_zeroes {
                    w.write_all(&[0u8; 124]).await?;
                }
                w.flush().await?;
                break (name, e);
            }
            OPT_INFO | OPT_GO => {
                let Some((name, _requests)) = parse_info(&data) else {
                    reply(&mut w, opt, REP_ERR_INVALID, &[]).await?;
                    continue;
                };
                let Some(e) = lookup(&exports, &name).await else {
                    reply(&mut w, opt, REP_ERR_UNKNOWN, b"no such export").await?;
                    continue;
                };
                let mut info = INFO_EXPORT.to_be_bytes().to_vec();
                info.extend_from_slice(&e.image.len().to_be_bytes());
                info.extend_from_slice(&TX_FLAGS.to_be_bytes());
                reply(&mut w, opt, REP_INFO, &info).await?;
                let mut bs = INFO_BLOCK_SIZE.to_be_bytes().to_vec();
                // Images are whole 2048-byte sectors; 512 is the smallest
                // block clients may use.
                bs.extend_from_slice(&512u32.to_be_bytes()); // minimum
                bs.extend_from_slice(&4096u32.to_be_bytes()); // preferred
                bs.extend_from_slice(&MAX_READ.to_be_bytes()); // maximum
                reply(&mut w, opt, REP_INFO, &bs).await?;
                reply(&mut w, opt, REP_ACK, &[]).await?;
                if opt == OPT_GO {
                    break (name, e);
                }
            }
            OPT_LIST => {
                let ex = exports.clone();
                let names = tokio::task::spawn_blocking(move || ex.names())
                    .await
                    .unwrap_or_default();
                for n in names {
                    let mut d = (n.len() as u32).to_be_bytes().to_vec();
                    d.extend_from_slice(n.as_bytes());
                    reply(&mut w, opt, REP_SERVER, &d).await?;
                }
                reply(&mut w, opt, REP_ACK, &[]).await?;
            }
            OPT_ABORT => {
                reply(&mut w, opt, REP_ACK, &[]).await?;
                return Ok(());
            }
            _ => reply(&mut w, opt, REP_ERR_UNSUP, &[]).await?,
        }
    };
    exports.attached(peer, &name);
    let file = Arc::new(crate::library::open_sequential(&export.file)?);

    // Transmission.
    loop {
        if idle_read_u32(&mut r).await? != REQUEST_MAGIC {
            return Ok(());
        }
        let _flags = r.read_u16().await?;
        let cmd = r.read_u16().await?;
        let handle = r.read_u64().await?;
        let offset = r.read_u64().await?;
        let len = r.read_u32().await?;
        match cmd {
            CMD_READ => {
                if len > MAX_READ || offset.saturating_add(u64::from(len)) > export.image.len() {
                    simple(&mut w, EINVAL, handle).await?;
                    w.flush().await?;
                    continue;
                }
                let image = export.image.clone();
                let f = file.clone();
                let data = tokio::task::spawn_blocking(move || {
                    let mut buf = vec![0u8; len as usize];
                    image.read_at(&f, offset, &mut buf).map(|n| (n, buf))
                })
                .await
                .map_err(std::io::Error::other)?;
                match data {
                    Ok((n, buf)) if n == len as usize => {
                        simple(&mut w, 0, handle).await?;
                        w.write_all(&buf).await?;
                    }
                    _ => simple(&mut w, EIO, handle).await?,
                }
                w.flush().await?;
            }
            CMD_WRITE => {
                // Drain the payload, then refuse.
                let mut left = u64::from(len);
                let mut sink = [0u8; 8192];
                while left > 0 {
                    let n = left.min(sink.len() as u64) as usize;
                    r.read_exact(&mut sink[..n]).await?;
                    left -= n as u64;
                }
                simple(&mut w, EPERM, handle).await?;
                w.flush().await?;
            }
            CMD_FLUSH => {
                simple(&mut w, 0, handle).await?;
                w.flush().await?;
            }
            CMD_DISC => return Ok(()),
            _ => {
                simple(&mut w, EINVAL, handle).await?;
                w.flush().await?;
            }
        }
    }
}

/// Export lookups scan the library (blocking file system work).
async fn lookup(exports: &Arc<dyn Exports>, name: &str) -> Option<Export> {
    let ex = exports.clone();
    let name = name.to_string();
    tokio::task::spawn_blocking(move || ex.get(&name))
        .await
        .ok()
        .flatten()
}

fn parse_info(d: &[u8]) -> Option<(String, Vec<u16>)> {
    let n = u32::from_be_bytes(d.get(0..4)?.try_into().ok()?) as usize;
    let name = String::from_utf8_lossy(d.get(4..4 + n)?).into_owned();
    let rest = d.get(4 + n..)?;
    let count = u16::from_be_bytes(rest.get(0..2)?.try_into().ok()?) as usize;
    let reqs = (0..count)
        .map(|i| {
            rest.get(2 + i * 2..4 + i * 2)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((name, reqs))
}

async fn reply<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    opt: u32,
    kind: u32,
    data: &[u8],
) -> std::io::Result<()> {
    w.write_u64(REPLY_MAGIC).await?;
    w.write_u32(opt).await?;
    w.write_u32(kind).await?;
    w.write_u32(data.len() as u32).await?;
    w.write_all(data).await?;
    w.flush().await
}

async fn simple<W: AsyncWriteExt + Unpin>(w: &mut W, err: u32, handle: u64) -> std::io::Result<()> {
    w.write_u32(SIMPLE_REPLY_MAGIC).await?;
    w.write_u32(err).await?;
    w.write_u64(handle).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct One(Export);
    impl Exports for One {
        fn get(&self, name: &str) -> Option<Export> {
            (name == "img").then(|| self.0.clone())
        }
        fn names(&self) -> Vec<String> {
            vec!["img".into()]
        }
    }

    async fn server() -> (SocketAddr, Vec<u8>, tempfile::NamedTempFile) {
        // Sector-aligned, like every real export (ISOs and virtual images).
        let data: Vec<u8> = (0..301_056u32).map(|i| (i % 253) as u8).collect();
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&data).unwrap();
        let mut image = VirtualImage::new(data.len() as u64);
        image.patch(1000, b"PATCHED");
        let mut expect = data.clone();
        expect[1000..1007].copy_from_slice(b"PATCHED");
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let ex = Export {
            file: f.path().to_path_buf(),
            image: Arc::new(image),
        };
        tokio::spawn(serve(l, Arc::new(One(ex))));
        (addr, expect, f)
    }

    async fn handshake(addr: SocketAddr, go: bool, name: &str) -> Option<(TcpStream, u64)> {
        let mut s = TcpStream::connect(addr).await.unwrap();
        assert_eq!(s.read_u64().await.unwrap(), NBDMAGIC);
        assert_eq!(s.read_u64().await.unwrap(), IHAVEOPT);
        let flags = s.read_u16().await.unwrap();
        assert_eq!(flags & FLAG_FIXED_NEWSTYLE, 1);
        s.write_u32(u32::from(FLAG_FIXED_NEWSTYLE | FLAG_NO_ZEROES))
            .await
            .unwrap();
        s.write_u64(IHAVEOPT).await.unwrap();
        if go {
            let mut d = (name.len() as u32).to_be_bytes().to_vec();
            d.extend_from_slice(name.as_bytes());
            d.extend_from_slice(&0u16.to_be_bytes());
            s.write_u32(OPT_GO).await.unwrap();
            s.write_u32(d.len() as u32).await.unwrap();
            s.write_all(&d).await.unwrap();
            let mut size = None;
            loop {
                assert_eq!(s.read_u64().await.unwrap(), REPLY_MAGIC);
                assert_eq!(s.read_u32().await.unwrap(), OPT_GO);
                let kind = s.read_u32().await.unwrap();
                let len = s.read_u32().await.unwrap();
                let mut body = vec![0u8; len as usize];
                s.read_exact(&mut body).await.unwrap();
                match kind {
                    REP_INFO if body[..2] == [0, 0] => {
                        size = Some(u64::from_be_bytes(body[2..10].try_into().unwrap()))
                    }
                    REP_INFO => {}
                    REP_ACK => return Some((s, size.unwrap())),
                    _ => return None,
                }
            }
        } else {
            s.write_u32(OPT_EXPORT_NAME).await.unwrap();
            s.write_u32(name.len() as u32).await.unwrap();
            s.write_all(name.as_bytes()).await.unwrap();
            let size = s.read_u64().await.ok()?;
            assert_eq!(s.read_u16().await.unwrap() & 2, 2, "read-only flag");
            Some((s, size))
        }
    }

    async fn read(s: &mut TcpStream, handle: u64, off: u64, len: u32) -> (u32, Vec<u8>) {
        s.write_u32(REQUEST_MAGIC).await.unwrap();
        s.write_u16(0).await.unwrap();
        s.write_u16(CMD_READ).await.unwrap();
        s.write_u64(handle).await.unwrap();
        s.write_u64(off).await.unwrap();
        s.write_u32(len).await.unwrap();
        assert_eq!(s.read_u32().await.unwrap(), SIMPLE_REPLY_MAGIC);
        let err = s.read_u32().await.unwrap();
        assert_eq!(s.read_u64().await.unwrap(), handle);
        let mut buf = vec![0u8; if err == 0 { len as usize } else { 0 }];
        s.read_exact(&mut buf).await.unwrap();
        (err, buf)
    }

    #[tokio::test]
    async fn go_and_read_with_overlays() {
        let (addr, expect, _f) = server().await;
        let (mut s, size) = handshake(addr, true, "img").await.unwrap();
        assert_eq!(size, expect.len() as u64);
        let (e, b) = read(&mut s, 7, 990, 30).await;
        assert_eq!(e, 0);
        assert_eq!(b, expect[990..1020]);
        let (e, b) = read(&mut s, 8, 0, 301_056).await;
        assert_eq!(e, 0);
        assert_eq!(b, expect);
        // Past the end: EINVAL, connection stays usable.
        assert_eq!(read(&mut s, 9, 301_000, 100).await.0, EINVAL);
        assert_eq!(read(&mut s, 10, 0, 4).await.1, expect[..4]);
    }

    #[tokio::test]
    async fn export_name_and_unknown() {
        let (addr, expect, _f) = server().await;
        let (mut s, size) = handshake(addr, false, "img").await.unwrap();
        assert_eq!(size, expect.len() as u64);
        assert_eq!(read(&mut s, 1, 4096, 512).await.1, expect[4096..4608]);
        assert!(handshake(addr, true, "nope").await.is_none());
        assert!(handshake(addr, false, "nope").await.is_none());
    }

    #[tokio::test]
    async fn writes_are_refused() {
        let (addr, _, _f) = server().await;
        let (mut s, _) = handshake(addr, true, "img").await.unwrap();
        s.write_u32(REQUEST_MAGIC).await.unwrap();
        s.write_u16(0).await.unwrap();
        s.write_u16(CMD_WRITE).await.unwrap();
        s.write_u64(5).await.unwrap();
        s.write_u64(0).await.unwrap();
        s.write_u32(4).await.unwrap();
        s.write_all(b"evil").await.unwrap();
        assert_eq!(s.read_u32().await.unwrap(), SIMPLE_REPLY_MAGIC);
        assert_eq!(s.read_u32().await.unwrap(), EPERM);
    }

    /// qemu's NBD client (strict, modern) reads the export, if installed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn qemu_img_interop() {
        let (addr, expect, _f) = server().await;
        let out_file = std::env::temp_dir().join(format!("byt-nbd-{}.bin", addr.port()));
        let of = out_file.clone();
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("timeout")
                .args(["30", "qemu-img", "convert", "-f", "raw", "-O", "raw"])
                .arg(format!("nbd://{}:{}/img", addr.ip(), addr.port()))
                .arg(&of)
                .output()
        })
        .await
        .unwrap();
        // 127: `timeout` could not find qemu-img.
        let Ok(out) = out.map(|o| (o.status.code() != Some(127)).then_some(o)) else {
            return;
        };
        let Some(out) = out else {
            eprintln!("qemu-img not installed, skipped");
            return;
        };
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let got = std::fs::read(&out_file).unwrap();
        let _ = std::fs::remove_file(&out_file);
        assert_eq!(got, expect);
    }
}
