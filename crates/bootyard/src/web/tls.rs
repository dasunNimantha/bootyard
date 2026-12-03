//! TLS for the admin UI: a self-signed certificate generated on first start,
//! kept in `<state_dir>/tls/` (replace `cert.pem` and `key.pem` there to use
//! a real one).

use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct AdminCert {
    pub cert: PathBuf,
    pub key: PathBuf,
}

/// Names for the self-signed certificate: localhost, the machine's host
/// name, and the listen address when it is a specific IP.
pub fn subject_names(listen_ip: IpAddr) -> Vec<String> {
    let mut names = vec!["localhost".to_string()];
    if let Ok(h) = fs::read_to_string("/etc/hostname") {
        let h = h.trim();
        let plain = !h.is_empty()
            && h.len() <= 253
            && h.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        if plain && h != "localhost" {
            names.push(h.to_owned());
        }
    }
    if !listen_ip.is_unspecified() {
        names.push(listen_ip.to_string());
    }
    names
}

/// Returns the admin certificate paths, generating a self-signed pair if
/// none exists yet.
pub fn ensure_self_signed(dir: &Path, names: Vec<String>) -> io::Result<AdminCert> {
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    if cert.is_file() && key.is_file() {
        return Ok(AdminCert { cert, key });
    }
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let ck = rcgen::generate_simple_self_signed(names)
        .map_err(|e| io::Error::other(format!("generating self-signed certificate: {e}")))?;
    write_private(&key, ck.signing_key.serialize_pem().as_bytes())?;
    fs::write(&cert, ck.cert.pem())?;
    Ok(AdminCert { cert, key })
}

/// Writes a file readable only by its owner (created with mode 0600, so it
/// is never briefly world-readable).
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_once() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("tls");
        let a = ensure_self_signed(&dir, vec!["localhost".into()]).unwrap();
        let pem = fs::read_to_string(&a.cert).unwrap();
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"));
        let mode = fs::metadata(&a.key).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let b = ensure_self_signed(&dir, vec!["other".into()]).unwrap();
        assert_eq!(fs::read_to_string(&b.cert).unwrap(), pem);
    }

    #[test]
    fn names_include_specific_listen_ip() {
        assert!(
            subject_names("0.0.0.0".parse().unwrap())
                .iter()
                .all(|n| n != "0.0.0.0")
        );
        assert!(
            subject_names("192.168.1.202".parse().unwrap()).contains(&"192.168.1.202".to_string())
        );
    }
}
