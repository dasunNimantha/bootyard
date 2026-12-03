//! The Linux boot hook: the cpio archive appended to an image's initrds.
//!
//! It holds a static busybox, `/bootyard/init` (started first through
//! `rdinit=`), the udhcpc script, and a small config naming this server and
//! the image's NBD export. See `hooks/init`.

use crate::cpio::Newc;

static INIT: &[u8] = include_bytes!("../../../hooks/init");
static UDHCPC: &[u8] = include_bytes!("../../../hooks/udhcpc.script");
static BUSYBOX_X86_64: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/dist/busybox.x86_64"
));

pub struct HookConfig<'a> {
    pub server: std::net::Ipv4Addr,
    pub http_port: u16,
    pub nbd_port: u16,
    /// The NBD export name (the image's path in the library).
    pub export: &'a str,
}

/// Quotes a value for a POSIX shell (`'...'`, with `'` as `'\''`).
fn sh_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

fn url_component(v: &str) -> String {
    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// The hook archive for an x86-64 image.
pub fn cpio(c: &HookConfig) -> Vec<u8> {
    let config = format!(
        "SERVER={}\nHTTP_PORT={}\nNBD_PORT={}\nEXPORT={}\nIMAGE={}\n",
        c.server,
        c.http_port,
        c.nbd_port,
        sh_quote(c.export),
        sh_quote(&url_component(c.export)),
    );
    let mut n = Newc::new();
    n.dir("bootyard")
        .dir("bootyard/bin")
        .file("bootyard/busybox", 0o755, BUSYBOX_X86_64)
        .file("bootyard/init", 0o755, INIT)
        .file("bootyard/udhcpc.script", 0o755, UDHCPC)
        .file("bootyard/config", 0o644, config.as_bytes());
    n.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }

    /// The archive extracts with GNU cpio and the config is valid shell
    /// that yields the right values even for awkward names.
    #[test]
    fn archive_and_config() {
        let a = cpio(&HookConfig {
            server: "10.99.0.1".parse().unwrap(),
            http_port: 80,
            nbd_port: 10809,
            export: "Linux/it's here.iso",
        });
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("h.cpio"), &a).unwrap();
        let Ok(out) = std::process::Command::new("cpio")
            .args(["-idm", "--quiet", "-F", "h.cpio"])
            .current_dir(d.path())
            .output()
        else {
            return;
        };
        assert!(out.status.success());
        let bb = std::fs::read(d.path().join("bootyard/busybox")).unwrap();
        assert_eq!(&bb[..4], b"\x7fELF");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(". ./bootyard/config && printf '%s|%s|%s' \"$SERVER\" \"$EXPORT\" \"$IMAGE\"")
            .current_dir(d.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "10.99.0.1|Linux/it's here.iso|Linux%2Fit%27s%20here%2Eiso"
        );
        let init = std::fs::read_to_string(d.path().join("bootyard/init")).unwrap();
        assert!(init.starts_with("#!/bootyard/busybox sh"));
    }
}
