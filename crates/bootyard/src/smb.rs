//! Read-only SMB 3 share of the ISO folder, for Windows PE: the agent maps
//! it and attaches the ISO file as a virtual DVD (WinPE has no other built-in
//! way to read files over the network; see docs/decisions.md).
//!
//! One user, `bootyard`, with a random password kept in
//! `<state_dir>/smb-password` (mode 600); clients get it in `bootyard.ini`.
//! Signing is required.

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use smb_server::{Access, LocalFsBackend, Share, SmbServer};

pub const USER: &str = "bootyard";
pub const SHARE: &str = "isos";

/// The share password: read from the state directory, or created there.
pub fn password(state_dir: &Path) -> std::io::Result<String> {
    let f = state_dir.join("smb-password");
    if let Ok(p) = std::fs::read_to_string(&f) {
        let p = p.trim().to_string();
        if p.len() >= 16 {
            return Ok(p);
        }
    }
    let mut raw = [0u8; 18];
    getrandom::fill(&mut raw).map_err(std::io::Error::other)?;
    // Letters and digits only: it goes into a batch-safe ini line.
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let p: String = raw
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect();
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&f)?;
    out.write_all(p.as_bytes())?;
    Ok(p)
}

pub async fn serve(iso_dir: &Path, port: u16, password: &str) -> std::io::Result<()> {
    let backend = LocalFsBackend::new(iso_dir)?;
    let server = SmbServer::builder()
        .listen(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
        .user(USER, password)
        .require_signing(true)
        // A client that restarts (WinPE after a reset) reuses its address and
        // first source port; its old connection is still open here and the
        // new one is refused until that goes. Keep-alive probes reach the
        // restarted client, which resets the stale connection within ~10 s.
        .tcp_keepalive(Some(std::time::Duration::from_secs(10)))
        .share(Share::new(SHARE, backend).user(USER, Access::Read))
        .build()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let addr = server.bind().await?;
    tracing::info!(%addr, "SMB share {SHARE} (read-only) for Windows PE");
    server.serve().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn password_is_created_once_and_private() {
        let d = tempfile::tempdir().unwrap();
        let a = password(d.path()).unwrap();
        assert_eq!(a.len(), 18);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(password(d.path()).unwrap(), a);
        let mode = std::fs::metadata(d.path().join("smb-password"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
