//! Virtual disk images: an ISO file as it is on disk, with byte ranges
//! replaced and extents appended past its end, served without ever writing
//! to the ISO.
//!
//! An image is a sorted list of non-overlapping segments covering
//! `0..len`, each either a range of the base file or bytes in memory.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

pub const SECTOR: u64 = 2048;

#[derive(Clone, Debug)]
enum Source {
    /// The base file, starting at this offset.
    Base(u64),
    /// In-memory bytes, starting at this offset into them.
    Bytes(Arc<[u8]>, usize),
}

#[derive(Clone, Debug)]
struct Segment {
    start: u64,
    len: u64,
    src: Source,
}

#[derive(Clone, Debug)]
pub struct VirtualImage {
    segs: Vec<Segment>,
    len: u64,
}

impl VirtualImage {
    /// The base file of `base_len` bytes, padded with zeros to a whole
    /// sector (block clients stall on a partial last block).
    pub fn new(base_len: u64) -> Self {
        let segs = if base_len == 0 {
            Vec::new()
        } else {
            vec![Segment {
                start: 0,
                len: base_len,
                src: Source::Base(0),
            }]
        };
        let mut v = VirtualImage {
            segs,
            len: base_len,
        };
        let end = base_len.div_ceil(SECTOR) * SECTOR;
        if end > base_len {
            v.push_bytes(Arc::from(vec![0u8; (end - base_len) as usize]));
        }
        v
    }

    /// A file made of extents of the base (offset, length), in order.
    pub fn from_extents(extents: &[(u64, u64)]) -> Self {
        let mut v = VirtualImage {
            segs: Vec::new(),
            len: 0,
        };
        for &(off, len) in extents {
            if len > 0 {
                v.segs.push(Segment {
                    start: v.len,
                    len,
                    src: Source::Base(off),
                });
                v.len += len;
            }
        }
        v
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Splits so that a segment boundary falls at `at`.
    fn split_at(&mut self, at: u64) {
        let Some(i) = self
            .segs
            .iter()
            .position(|s| s.start < at && at < s.start + s.len)
        else {
            return;
        };
        let s = self.segs[i].clone();
        let left = at - s.start;
        let right_src = match &s.src {
            Source::Base(o) => Source::Base(o + left),
            Source::Bytes(b, o) => Source::Bytes(b.clone(), o + left as usize),
        };
        self.segs[i].len = left;
        self.segs.insert(
            i + 1,
            Segment {
                start: at,
                len: s.len - left,
                src: right_src,
            },
        );
    }

    /// Replaces `data.len()` bytes at `offset` (inside the image).
    pub fn patch(&mut self, offset: u64, data: &[u8]) {
        assert!(
            offset + data.len() as u64 <= self.len,
            "patch past the end of the image"
        );
        if data.is_empty() {
            return;
        }
        let end = offset + data.len() as u64;
        self.split_at(offset);
        self.split_at(end);
        self.segs
            .retain(|s| s.start + s.len <= offset || s.start >= end);
        let pos = self.segs.partition_point(|s| s.start < offset);
        self.segs.insert(
            pos,
            Segment {
                start: offset,
                len: data.len() as u64,
                src: Source::Bytes(Arc::from(data), 0),
            },
        );
    }

    /// Appends, at the next sector boundary, a copy of base bytes
    /// `base_off..base_off + base_len` followed by `extra`, zero-padded to
    /// a whole sector. Returns the offset of the new extent.
    pub fn append(&mut self, base_off: u64, base_len: u64, extra: &[u8]) -> u64 {
        let parts: Vec<Arc<[u8]>> = if extra.is_empty() {
            Vec::new()
        } else {
            vec![Arc::from(extra)]
        };
        self.append_parts(base_off, base_len, &parts)
    }

    /// Like `append`, with the appended bytes given as shared buffers (the
    /// same hook archive can follow many initrds without being copied).
    pub fn append_parts(&mut self, base_off: u64, base_len: u64, parts: &[Arc<[u8]>]) -> u64 {
        let start = self.len.div_ceil(SECTOR) * SECTOR;
        if start > self.len {
            self.push_bytes(Arc::from(vec![0u8; (start - self.len) as usize]));
        }
        if base_len > 0 {
            self.segs.push(Segment {
                start: self.len,
                len: base_len,
                src: Source::Base(base_off),
            });
            self.len += base_len;
        }
        for p in parts.iter().filter(|p| !p.is_empty()) {
            self.push_bytes(p.clone());
        }
        let end = self.len.div_ceil(SECTOR) * SECTOR;
        if end > self.len {
            self.push_bytes(Arc::from(vec![0u8; (end - self.len) as usize]));
        }
        start
    }

    fn push_bytes(&mut self, b: Arc<[u8]>) {
        let len = b.len() as u64;
        self.segs.push(Segment {
            start: self.len,
            len,
            src: Source::Bytes(b, 0),
        });
        self.len += len;
    }

    /// Reads `buf.len()` bytes at `offset` (short at the end of the image).
    pub fn read_at(&self, file: &File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let want = buf.len().min((self.len - offset) as usize);
        let mut done = 0;
        let mut i = self.segs.partition_point(|s| s.start + s.len <= offset);
        while done < want {
            let s = &self.segs[i];
            let pos = offset + done as u64;
            let in_seg = pos - s.start;
            let n = ((s.len - in_seg) as usize).min(want - done);
            match &s.src {
                Source::Base(o) => file.read_exact_at(&mut buf[done..done + n], o + in_seg)?,
                Source::Bytes(b, o) => {
                    let from = o + in_seg as usize;
                    buf[done..done + n].copy_from_slice(&b[from..from + n]);
                }
            }
            done += n;
            i += 1;
        }
        Ok(done)
    }

    /// Asks the kernel to read `len` bytes from `offset` on into the page
    /// cache in the background: boot loaders and live systems read the
    /// image sequentially in small requests, and ISOs often sit on spinning
    /// disks, where every cold read costs a seek.
    pub fn prefetch(&self, file: &File, offset: u64, len: u64) {
        use nix::fcntl::{PosixFadviseAdvice, posix_fadvise};
        let end = offset.saturating_add(len).min(self.len);
        let mut pos = offset;
        let mut i = self.segs.partition_point(|s| s.start + s.len <= pos);
        while pos < end && i < self.segs.len() {
            let s = &self.segs[i];
            let in_seg = pos - s.start;
            let n = (s.len - in_seg).min(end - pos);
            if let Source::Base(o) = &s.src {
                let _ = posix_fadvise(
                    file,
                    (o + in_seg) as i64,
                    n as i64,
                    PosixFadviseAdvice::POSIX_FADV_WILLNEED,
                );
            }
            pos += n;
            i += 1;
        }
    }

    /// The image as one buffer (tests and small images).
    pub fn materialize(&self, file: &File) -> std::io::Result<Vec<u8>> {
        let mut v = vec![0u8; self.len as usize];
        self.read_at(file, 0, &mut v)?;
        Ok(v)
    }
}

/// ISO 9660 directory record fields (ECMA-119 §9.1): extent location at
/// bytes 2..10 and data length at 10..18, both-endian 32-bit.
pub fn dir_record_extent(lba: u32, len: u32) -> [u8; 16] {
    let mut f = [0u8; 16];
    f[0..4].copy_from_slice(&lba.to_le_bytes());
    f[4..8].copy_from_slice(&lba.to_be_bytes());
    f[8..12].copy_from_slice(&len.to_le_bytes());
    f[12..16].copy_from_slice(&len.to_be_bytes());
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Write;

    fn base(n: usize) -> (tempfile::NamedTempFile, Vec<u8>) {
        let data: Vec<u8> = (0..n).map(|i| (i * 31 % 251) as u8).collect();
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&data).unwrap();
        (f, data)
    }

    #[test]
    fn unchanged_reads_the_base() {
        let (f, data) = base(10_240);
        let v = VirtualImage::new(10_240);
        assert_eq!(v.materialize(f.as_file()).unwrap(), data);
        let mut b = [0u8; 100];
        assert_eq!(v.read_at(f.as_file(), 10_190, &mut b).unwrap(), 50);
        assert_eq!(v.read_at(f.as_file(), 10_240, &mut b).unwrap(), 0);
        // An odd-sized base is padded to a whole sector.
        let (f, data) = base(10_000);
        let v = VirtualImage::new(10_000);
        assert_eq!(v.len(), 10_240);
        let m = v.materialize(f.as_file()).unwrap();
        assert_eq!(&m[..10_000], &data[..]);
        assert!(m[10_000..].iter().all(|b| *b == 0));
    }

    #[test]
    fn patch_and_append() {
        let (f, mut data) = base(5_000);
        let mut v = VirtualImage::new(5_000);
        v.patch(100, b"hello");
        v.patch(102, b"LL"); // overlapping patch
        data[100..105].copy_from_slice(b"heLLo");
        let at = v.append(1_000, 300, b"tail");
        assert_eq!(at, 3 * SECTOR); // 5000 rounded up to 6144
        assert_eq!(v.len(), 4 * SECTOR);
        let m = v.materialize(f.as_file()).unwrap();
        assert_eq!(&m[..5_000], &data[..]);
        assert!(m[5_000..6_144].iter().all(|b| *b == 0));
        assert_eq!(&m[6_144..6_444], &data[1_000..1_300]);
        assert_eq!(&m[6_444..6_448], b"tail");
        assert!(m[6_448..].iter().all(|b| *b == 0));
    }

    #[test]
    fn record_fields() {
        let f = dir_record_extent(0x1234, 0xabcdef);
        assert_eq!(&f[0..4], &[0x34, 0x12, 0, 0]);
        assert_eq!(&f[4..8], &[0, 0, 0x12, 0x34]);
        assert_eq!(&f[8..12], &[0xef, 0xcd, 0xab, 0]);
        assert_eq!(&f[12..16], &[0, 0xab, 0xcd, 0xef]);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]
        /// Any mix of patches and appends reads back exactly like applying
        /// them to a plain buffer, at any offset and length.
        #[test]
        fn matches_a_plain_buffer(
            patches in prop::collection::vec((0u64..4000, prop::collection::vec(any::<u8>(), 1..300)), 0..12),
            appends in prop::collection::vec((0u64..3000, 0u64..800, prop::collection::vec(any::<u8>(), 0..300)), 0..3),
            reads in prop::collection::vec((0u64..9000, 0usize..3000), 1..20),
        ) {
            let (f, data) = base(4_096);
            let mut v = VirtualImage::new(4_096);
            let mut model = data.clone();
            for (off, bytes) in &patches {
                let off = (*off).min(4_096 - 1);
                let n = bytes.len().min((4_096 - off) as usize);
                v.patch(off, &bytes[..n]);
                model[off as usize..off as usize + n].copy_from_slice(&bytes[..n]);
            }
            for (boff, blen, extra) in &appends {
                let blen = (*blen).min(4_096 - boff);
                let at = v.append(*boff, blen, extra);
                model.resize(at as usize, 0);
                model.extend_from_slice(&data[*boff as usize..(*boff + blen) as usize]);
                model.extend_from_slice(extra);
                let end = (model.len() as u64).div_ceil(SECTOR) * SECTOR;
                model.resize(end as usize, 0);
            }
            prop_assert_eq!(v.len(), model.len() as u64);
            for (off, n) in reads {
                let mut buf = vec![0u8; n];
                let got = v.read_at(f.as_file(), off, &mut buf).unwrap();
                let start = (off as usize).min(model.len());
                let end = (start + n).min(model.len());
                prop_assert_eq!(&buf[..got], &model[start..end]);
            }
        }
    }
}
