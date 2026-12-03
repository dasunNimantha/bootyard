//! Writer for "newc" cpio archives (the format Linux initramfs uses).

/// Builds a newc archive. Entries are written in order; call `finish` to
/// add the trailer.
#[derive(Default)]
pub struct Newc {
    buf: Vec<u8>,
    ino: u32,
}

const DIR: u32 = 0o040_000;
const FILE: u32 = 0o100_000;
const LINK: u32 = 0o120_000;

impl Newc {
    pub fn new() -> Self {
        Newc {
            buf: Vec::new(),
            ino: 1,
        }
    }

    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        let name = name.trim_start_matches('/');
        let namesize = name.len() + 1;
        let fields = [
            self.ino,
            mode,
            0, // uid
            0, // gid
            if mode & 0o170_000 == DIR { 2 } else { 1 },
            0, // mtime
            data.len() as u32,
            0,
            0,
            0,
            0,
            namesize as u32,
            0, // check
        ];
        self.ino += 1;
        self.buf.extend_from_slice(b"070701");
        for f in fields {
            self.buf.extend_from_slice(format!("{f:08X}").as_bytes());
        }
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.push(0);
        self.pad4();
        self.buf.extend_from_slice(data);
        self.pad4();
    }

    fn pad4(&mut self) {
        while !self.buf.len().is_multiple_of(4) {
            self.buf.push(0);
        }
    }

    pub fn dir(&mut self, name: &str) -> &mut Self {
        self.entry(name, DIR | 0o755, &[]);
        self
    }

    pub fn file(&mut self, name: &str, perm: u32, data: &[u8]) -> &mut Self {
        self.entry(name, FILE | (perm & 0o7777), data);
        self
    }

    pub fn symlink(&mut self, name: &str, target: &str) -> &mut Self {
        self.entry(name, LINK | 0o777, target.as_bytes());
        self
    }

    /// Adds the trailer and pads to 512 bytes.
    pub fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, &[]);
        self.buf.resize(self.buf.len().div_ceil(512) * 512, 0);
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_archive() {
        let a = Newc::new().finish();
        assert_eq!(a.len(), 512);
        assert_eq!(&a[..6], b"070701");
        assert_eq!(&a[110..120], b"TRAILER!!!");
    }

    /// GNU cpio (if installed) lists and extracts what we write.
    #[test]
    fn gnu_cpio_reads_it() {
        let mut n = Newc::new();
        n.dir("bootyard")
            .file("bootyard/hello", 0o755, b"#!/bin/sh\necho hi\n")
            .symlink("bootyard/link", "hello");
        let a = n.finish();
        let d = tempfile::tempdir().unwrap();
        let ar = d.path().join("a.cpio");
        std::fs::write(&ar, &a).unwrap();
        let Ok(out) = std::process::Command::new("cpio")
            .args(["-idm", "--quiet", "-F"])
            .arg(&ar)
            .current_dir(d.path())
            .output()
        else {
            eprintln!("cpio not installed, skipped");
            return;
        };
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let hello = d.path().join("bootyard/hello");
        assert_eq!(std::fs::read(&hello).unwrap(), b"#!/bin/sh\necho hi\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&hello).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            std::fs::read_link(d.path().join("bootyard/link"))
                .unwrap()
                .to_str(),
            Some("hello")
        );
    }
}
