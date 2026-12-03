//! What an ISO image is and how to boot it: Linux (which initrds, which
//! family of live/installer system), Windows (WinPE), or other; and which
//! firmware it boots on.

pub mod cfg;

use std::path::Path;

use hadris_fs::sync::FileSystem;
use hadris_fs::{DirCursor, Extent, FileType, MountOptions, Resolve};
use hadris_iso::Platform;
use hadris_iso::sync::IsoFs;
use hadris_storage::host::FileDevice;
use serde::Serialize;

use crate::arch::Arch;
use crate::viso::{SECTOR, VirtualImage, dir_record_extent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Linux,
    Windows,
    Other,
}

/// How a Linux image finds its root file system, which decides the hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    /// Ubuntu, Mint and derivatives (`/casper`).
    Casper,
    /// Debian live and Kali live (`/live`).
    DebianLive,
    /// The Debian installer (`/install.amd`, ...).
    DebianInstaller,
    /// Arch Linux and archiso-based systems: Manjaro, SystemRescue.
    Archiso,
    /// Fedora, RHEL and others built with dracut (`/LiveOS`).
    Dracut,
    Unknown,
}

/// A file inside the image: its data and its directory records (one per
/// directory tree that lists it: primary/Rock Ridge and Joliet).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileRef {
    pub path: String,
    pub offset: u64,
    pub len: u64,
    pub records: Vec<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Analysis {
    pub volume: String,
    pub kind: Kind,
    pub family: Option<Family>,
    /// Boots on BIOS (El Torito x86 entry).
    pub bios: bool,
    /// UEFI architectures with a boot loader (`\EFI\BOOT\BOOT*.EFI`).
    pub efi: Vec<Arch>,
    /// Of those, the ones whose loader has no Authenticode signature: they
    /// can't start while Secure Boot is on.
    pub efi_unsigned: Vec<Arch>,
    /// Linux: initrds to extend (microcode images excluded).
    pub initrds: Vec<FileRef>,
    /// Linux: boot loader configs naming them, with their text (the kernel
    /// command lines get the hook's `rdinit=`).
    #[serde(skip)]
    pub configs: Vec<(FileRef, String)>,
    /// Windows: the files wimboot needs, by name (`bootmgr`, `BCD`,
    /// `boot.sdi`, `boot.wim`), as extents of the ISO.
    #[serde(skip)]
    pub win_files: Vec<(String, Vec<(u64, u64)>)>,
}

impl Analysis {
    /// Whether it can start on a client with Secure Boot on.
    pub fn secure_boot_ok(&self, arch: Arch) -> bool {
        !self.efi_unsigned.contains(&arch)
    }

    pub fn boots_on(&self, arch: Arch) -> bool {
        match arch {
            Arch::Bios => self.bios,
            a => self.efi.contains(&a),
        }
    }

    pub fn summary(&self) -> String {
        let what = match (self.kind, self.family) {
            (Kind::Windows, _) => "Windows".to_string(),
            (Kind::Linux, Some(f)) => format!("Linux ({f:?})"),
            (Kind::Linux, None) => "Linux".to_string(),
            (Kind::Other, _) => "other".to_string(),
        };
        let mut fw = Vec::new();
        if self.bios {
            fw.push("BIOS".to_string());
        }
        for a in &self.efi {
            fw.push(a.to_string());
        }
        format!("{what}; {}", fw.join(", "))
    }
}

type Error = String;

fn mount(path: &Path) -> Result<IsoFs<FileDevice>, Error> {
    IsoFs::mount(
        FileDevice::open(path).map_err(|e| e.to_string())?,
        MountOptions::new(),
    )
    .map_err(|e| format!("not an ISO 9660 image: {e:?}"))
}

fn node_of<F: FileSystem>(fs: &mut F, path: &str) -> Option<(hadris_fs::NodeId, FileType, u64)> {
    let id = fs.resolve(path.as_bytes(), Resolve::Lexical).ok()?;
    let m = fs.stat(id).ok()?;
    Some((id, m.file_type(), m.len()))
}

fn is_file<F: FileSystem>(fs: &mut F, path: &str) -> bool {
    node_of(fs, path).is_some_and(|(_, t, _)| t == FileType::File)
}

fn is_dir<F: FileSystem>(fs: &mut F, path: &str) -> bool {
    node_of(fs, path).is_some_and(|(_, t, _)| t == FileType::Dir)
}

fn read_file<F: FileSystem>(fs: &mut F, path: &str, max: u64) -> Option<Vec<u8>> {
    let (id, t, len) = node_of(fs, path)?;
    if t != FileType::File || len > max {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let mut done = 0;
    while done < buf.len() {
        let n = fs.read(id, done as u64, &mut buf[done..]).ok()?;
        if n == 0 {
            break;
        }
        done += n;
    }
    buf.truncate(done);
    Some(buf)
}

fn list_dir<F: FileSystem>(fs: &mut F, path: &str) -> Vec<String> {
    let Some((id, FileType::Dir, _)) = node_of(fs, path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = DirCursor::START;
    while let Ok(Some(e)) = fs.readdir(id, cur) {
        let name = String::from_utf8_lossy(e.name().as_bytes()).into_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
        cur = e.next_cursor();
        if out.len() > 4096 {
            break;
        }
    }
    out
}

/// The real path of `path`, matching each component without regard to
/// ASCII case.
fn find_ci<F: FileSystem>(fs: &mut F, path: &str) -> Option<String> {
    if node_of(fs, path).is_some() {
        return Some(path.to_string());
    }
    let mut cur = String::new();
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        let dir = if cur.is_empty() {
            "/".to_string()
        } else {
            cur.clone()
        };
        let name = list_dir(fs, &dir)
            .into_iter()
            .find(|n| n.eq_ignore_ascii_case(comp))?;
        cur = format!("{cur}/{name}");
    }
    Some(cur)
}

/// Limits against crafted ISOs: configs read, initrd paths considered, and
/// initrds extended per image.
const MAX_CONFIGS: usize = 64;
const MAX_INITRD_CANDIDATES: usize = 256;
const MAX_INITRDS: usize = 32;

const CONFIGS: &[&str] = &[
    "/boot/grub/grub.cfg",
    "/boot/grub/loopback.cfg",
    "/EFI/BOOT/grub.cfg",
    "/boot/grub2/grub.cfg",
    "/isolinux/isolinux.cfg",
    "/syslinux/syslinux.cfg",
    "/boot/syslinux/syslinux.cfg",
];

const EFI_LOADERS: &[(&str, Arch)] = &[
    ("/EFI/BOOT/BOOTX64.EFI", Arch::X64Efi),
    ("/EFI/BOOT/BOOTAA64.EFI", Arch::Arm64Efi),
    ("/EFI/BOOT/BOOTIA32.EFI", Arch::Ia32Efi),
];

pub fn analyze(path: &Path) -> Result<Analysis, Error> {
    let mut iso = mount(path)?;
    let volume = String::from_utf8_lossy(iso.info().id(hadris_iso::IsoId::Volume))
        .trim()
        .to_string();
    let mut bios = false;
    let mut has_efi_entry = false;
    let mut cat = vec![0u8; 2048];
    if let Ok(Some(c)) = iso.boot_catalog(&mut cat) {
        for e in c.entries() {
            match e.platform() {
                Platform::X86 => bios = true,
                Platform::Efi => has_efi_entry = true,
                _ => {}
            }
        }
    }
    let mut efi = Vec::new();
    let mut efi_unsigned = Vec::new();
    for (p, a) in EFI_LOADERS {
        // Rock Ridge names are case-sensitive and distros differ
        // (BOOTX64.EFI, bootx64.efi, BOOTx64.EFI).
        let data = find_ci(&mut iso, p).and_then(|real| read_file(&mut iso, &real, 64 << 20));
        if let Some(data) = data {
            efi.push(*a);
            if !is_signed_pe(&data) {
                efi_unsigned.push(*a);
            }
        }
    }

    // Windows: the files live in the UDF tree (the ISO 9660 tree has only
    // stubs).
    if let Ok(mut udf) = hadris_udf::sync::UdfFs::mount(
        FileDevice::open(path).map_err(|e| e.to_string())?,
        MountOptions::new(),
    ) && is_file(&mut udf, "/sources/boot.wim")
    {
        for (p, a) in [
            ("/efi/boot/bootx64.efi", Arch::X64Efi),
            ("/efi/boot/bootaa64.efi", Arch::Arm64Efi),
            ("/efi/boot/bootia32.efi", Arch::Ia32Efi),
        ] {
            if let Some(data) = read_file(&mut udf, p, 64 << 20)
                && !efi.contains(&a)
            {
                efi.push(a);
                if !is_signed_pe(&data) {
                    efi_unsigned.push(a);
                }
            }
        }
        let mut win_files = Vec::new();
        for (name, p) in [
            ("bootmgr", "/bootmgr"),
            ("BCD", "/boot/bcd"),
            ("boot.sdi", "/boot/boot.sdi"),
            ("boot.wim", "/sources/boot.wim"),
        ] {
            if let Some(ex) = udf_extents(&mut udf, p) {
                win_files.push((name.to_string(), ex));
            }
        }
        return Ok(Analysis {
            win_files,
            volume,
            kind: Kind::Windows,
            family: None,
            bios: bios && is_file(&mut udf, "/bootmgr"),
            efi,
            efi_unsigned,
            initrds: Vec::new(),
            configs: Vec::new(),
        });
    }
    // An EFI boot image with no loader in the tree: assume x64, the only
    // common case.
    if efi.is_empty() && has_efi_entry {
        efi.push(Arch::X64Efi);
    }

    // Linux: initrds named in the boot configs.
    let mut configs: Vec<String> = CONFIGS.iter().map(|s| s.to_string()).collect();
    for dir in ["/isolinux", "/syslinux", "/boot/syslinux", "/boot/grub"] {
        for name in list_dir(&mut iso, dir) {
            if name.to_ascii_lowercase().ends_with(".cfg") {
                configs.push(format!("{dir}/{name}"));
            }
        }
    }
    let mut seen = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    while let Some(c) = configs.pop() {
        if seen.contains(&c) || seen.len() >= MAX_CONFIGS {
            continue;
        }
        seen.push(c.clone());
        let Some(text) = read_file(&mut iso, &c, 1 << 20) else {
            continue;
        };
        let text = String::from_utf8_lossy(&text);
        let dir = c
            .rsplit_once('/')
            .map_or("/", |(d, _)| if d.is_empty() { "/" } else { d });
        let found = cfg::initrd_paths(&text, dir);
        if !found.is_empty() {
            texts.push((c.clone(), text.to_string()));
        }
        for p in found {
            if paths.len() < MAX_INITRD_CANDIDATES && seen_paths.insert(p.clone()) {
                paths.push(p);
            }
        }
        configs.extend(cfg::includes(&text, dir));
    }
    paths.retain(|p| !cfg::is_microcode(p) && is_file(&mut iso, p));
    // A real ISO has a handful; a crafted one must not make the image (and
    // memory use) grow without bound.
    paths.truncate(MAX_INITRDS);
    texts.truncate(MAX_CONFIGS);
    let family = detect_family(&mut iso);
    if paths.is_empty() {
        return Ok(Analysis {
            volume,
            kind: Kind::Other,
            family: None,
            bios,
            efi,
            efi_unsigned,
            initrds: Vec::new(),
            configs: Vec::new(),
            win_files: Vec::new(),
        });
    }
    let mut initrds = Vec::new();
    for p in paths {
        if let Some(f) = file_ref(path, &mut iso, &p)? {
            initrds.push(f);
        }
    }
    let mut configs = Vec::new();
    for (p, text) in texts {
        if let Some(f) = file_ref(path, &mut iso, &p)? {
            configs.push((f, text));
        }
    }
    Ok(Analysis {
        volume,
        kind: Kind::Linux,
        family: Some(family),
        bios,
        efi,
        efi_unsigned,
        initrds,
        configs,
        win_files: Vec::new(),
    })
}

/// A file's extents (offset, length) in a UDF tree.
fn udf_extents(
    udf: &mut hadris_udf::sync::UdfFs<FileDevice>,
    path: &str,
) -> Option<Vec<(u64, u64)>> {
    let real = find_ci(udf, path)?;
    let (id, t, len) = node_of(udf, &real)?;
    if t != FileType::File {
        return None;
    }
    let mut ex = [Extent::new(0, 0); 64];
    let n = udf.extents(id, 0, &mut ex).ok()?;
    let v: Vec<(u64, u64)> = ex[..n].iter().map(|e| (e.offset(), e.len())).collect();
    (v.iter().map(|e| e.1).sum::<u64>() >= len).then_some(v)
}

/// Whether a PE/COFF image carries an Authenticode signature (a non-empty
/// certificate table, PE data directory 4). Doesn't check who signed it:
/// that is the firmware's job.
pub fn is_signed_pe(d: &[u8]) -> bool {
    let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| {
        d.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if d.get(..2) != Some(b"MZ") {
        return false;
    }
    let Some(pe) = u32_at(0x3c).map(|v| v as usize) else {
        return false;
    };
    if d.get(pe..pe + 4) != Some(b"PE\0\0") {
        return false;
    }
    let opt = pe + 24;
    let dirs = match u16_at(opt) {
        Some(0x20b) => opt + 112, // PE32+
        Some(0x10b) => opt + 96,  // PE32
        _ => return false,
    };
    let (Some(off), Some(size)) = (u32_at(dirs + 32), u32_at(dirs + 36)) else {
        return false;
    };
    size > 8 && (off as usize).saturating_add(size as usize) <= d.len()
}

fn detect_family<F: FileSystem>(fs: &mut F) -> Family {
    if is_dir(fs, "/casper") {
        Family::Casper
    } else if is_dir(fs, "/LiveOS") {
        Family::Dracut
    } else if is_dir(fs, "/live") {
        Family::DebianLive
    } else if is_dir(fs, "/install.amd") || is_dir(fs, "/install.a64") || is_dir(fs, "/install") {
        Family::DebianInstaller
    } else if is_dir(fs, "/arch")
        || is_dir(fs, "/sysresccd")
        || list_dir(fs, "/").iter().any(|d| {
            is_file(fs, &format!("/{d}/x86_64/airootfs.sfs"))
                || is_file(fs, &format!("/{d}/x86_64/rootfs.sfs"))
        })
    {
        Family::Archiso
    } else {
        Family::Unknown
    }
}

/// Where a file's data and directory records are, in every tree. Files in
/// several extents (over 4 GB) are not supported for extension.
fn file_ref(path: &Path, iso: &mut IsoFs<FileDevice>, p: &str) -> Result<Option<FileRef>, Error> {
    let Some((id, _, len)) = node_of(iso, p) else {
        return Ok(None);
    };
    let mut ex = [Extent::new(0, 0); 2];
    let n = iso
        .extents(id, 0, &mut ex)
        .map_err(|e| format!("{p}: {e:?}"))?;
    if n != 1 {
        return Ok(None);
    }
    let mut records = Vec::new();
    for ns in iso.namespaces().iter().collect::<Vec<_>>() {
        let Ok(mut t) = IsoFs::mount_namespace(
            FileDevice::open(path).map_err(|e| e.to_string())?,
            MountOptions::new(),
            ns,
        ) else {
            continue;
        };
        let Some((nid, _, _)) = node_of(&mut t, p) else {
            continue;
        };
        let mut rec = [Extent::new(0, 0); 2];
        if matches!(t.records(nid, &mut rec), Ok(1)) && !records.contains(&rec[0].offset()) {
            records.push(rec[0].offset());
        }
    }
    Ok(Some(FileRef {
        path: p.to_string(),
        offset: ex[0].offset(),
        len,
        records,
    }))
}

/// Builds the image a client boots: each initrd gets `extra` appended (a
/// cpio archive; the kernel unpacks concatenated archives in order). The
/// initrd's data is copied past the end of the ISO followed by `extra`, and
/// its directory records are pointed at the new extent.
pub fn extend_initrds(base_len: u64, a: &Analysis, extra: &[u8]) -> VirtualImage {
    let mut v = VirtualImage::new(base_len);
    if extra.is_empty() {
        return v;
    }
    // One shared copy of the hook, whatever the number of initrds.
    let hook: std::sync::Arc<[u8]> = std::sync::Arc::from(extra);
    for f in &a.initrds {
        // The kernel only takes a following archive at a 4-byte aligned
        // offset (and skips zeros before it): pad the original initrd.
        let pad = (512 - f.len % 512) % 512;
        let parts = [std::sync::Arc::from(vec![0u8; pad as usize]), hook.clone()];
        relocate_parts(&mut v, f, f.len, &parts);
    }
    v
}

/// The kernel parameter that starts the bootyard hook first.
pub const HOOK_PARAM: &str = "rdinit=/bootyard/init";

/// The image a Linux client boots: initrds extended by `hook` and every
/// kernel command line given `rdinit=/bootyard/init`.
pub fn boot_image(base_len: u64, a: &Analysis, hook: &[u8]) -> VirtualImage {
    let mut v = extend_initrds(base_len, a, hook);
    if hook.is_empty() {
        return v;
    }
    for (f, text) in &a.configs {
        let hooked = cfg::add_kernel_param(text, HOOK_PARAM);
        let local = cfg::local_medium(hooked.as_deref().unwrap_or(text), &a.volume);
        if let Some(new) = local.or(hooked) {
            relocate(&mut v, f, 0, new.as_bytes());
        }
    }
    v
}

/// Gives file `f` new contents past the end of the image (its first `keep`
/// bytes, then `extra`) and points its directory records there.
fn relocate(v: &mut VirtualImage, f: &FileRef, keep: u64, extra: &[u8]) {
    relocate_parts(v, f, keep, &[std::sync::Arc::from(extra)]);
}

fn relocate_parts(v: &mut VirtualImage, f: &FileRef, keep: u64, parts: &[std::sync::Arc<[u8]>]) {
    let new_len = keep + parts.iter().map(|p| p.len() as u64).sum::<u64>();
    let Ok(new_len32) = u32::try_from(new_len) else {
        return;
    };
    let at = v.append_parts(f.offset, keep, parts);
    let fields = dir_record_extent((at / SECTOR) as u32, new_len32);
    for r in &f.records {
        v.patch(r + 2, &fields);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use hadris_fs::{Content, Node, Tree};
    use hadris_iso::IsoOptions;

    /// A small Ubuntu-like ISO: grub.cfg, casper/initrd, microcode, kernel.
    pub fn make_iso(dir: &Path) -> std::path::PathBuf {
        let mut t = Tree::new();
        t.insert(
            "boot/grub/grub.cfg",
            Node::file(Content::bytes(
                "menuentry x {\n linux /casper/vmlinuz\n initrd /casper/ucode.img /casper/initrd\n}\n",
            )),
        )
        .unwrap();
        t.insert(
            "casper/initrd",
            Node::file(Content::bytes(vec![0x42u8; 5000])),
        )
        .unwrap();
        t.insert(
            "casper/ucode.img",
            Node::file(Content::bytes(vec![1u8; 100])),
        )
        .unwrap();
        t.insert(
            "casper/vmlinuz",
            Node::file(Content::bytes(vec![7u8; 3000])),
        )
        .unwrap();
        t.insert(
            "EFI/BOOT/BOOTx64.EFI",
            Node::file(Content::bytes(b"MZ".to_vec())),
        )
        .unwrap();
        let out = dir.join("test.iso");
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&out)
            .unwrap();
        let opts = IsoOptions::default().with_joliet().with_rock_ridge();
        hadris_iso::sync::write(FileDevice::new(file).unwrap(), &t, &opts).unwrap();
        out
    }

    /// A minimal PE32+ header, with or without a certificate table.
    pub fn fake_pe(signed: bool) -> Vec<u8> {
        let mut d = vec![0u8; 1024];
        d[..2].copy_from_slice(b"MZ");
        d[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        d[0x80..0x84].copy_from_slice(b"PE\0\0");
        d[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        if signed {
            let dirs = 0x98 + 112;
            d[dirs + 32..dirs + 36].copy_from_slice(&512u32.to_le_bytes());
            d[dirs + 36..dirs + 40].copy_from_slice(&256u32.to_le_bytes());
        }
        d
    }

    #[test]
    fn pe_signatures() {
        assert!(!is_signed_pe(&fake_pe(false)));
        assert!(is_signed_pe(&fake_pe(true)));
        assert!(!is_signed_pe(b"MZ"));
        assert!(!is_signed_pe(&[]));
        // The bundled iPXE shim is signed; undionly is not a PE.
        assert!(is_signed_pe(
            crate::assets::loader(Arch::X64Efi, "shim.efi").unwrap()
        ));
        assert!(!is_signed_pe(
            crate::assets::loader(Arch::Bios, "undionly.kpxe").unwrap()
        ));
    }

    #[test]
    fn analyzes_a_linux_iso() {
        let d = tempfile::tempdir().unwrap();
        let iso = make_iso(d.path());
        let a = analyze(&iso).unwrap();
        assert_eq!(a.kind, Kind::Linux);
        assert_eq!(a.family, Some(Family::Casper));
        assert!(a.efi.contains(&Arch::X64Efi));
        assert!(!a.secure_boot_ok(Arch::X64Efi));
        assert_eq!(a.initrds.len(), 1, "{:?}", a.initrds);
        let f = &a.initrds[0];
        assert_eq!(f.path, "/casper/initrd");
        assert_eq!(f.len, 5000);
        // Primary (shared with Rock Ridge) and Joliet records.
        assert_eq!(f.records.len(), 2, "{:?}", f.records);
    }

    #[test]
    fn extended_initrd_reads_back_in_every_tree() {
        let d = tempfile::tempdir().unwrap();
        let iso = make_iso(d.path());
        let a = analyze(&iso).unwrap();
        let base_len = std::fs::metadata(&iso).unwrap().len();
        let extra = b"070701-bootyard-cpio";
        let v = extend_initrds(base_len, &a, extra);
        let file = std::fs::File::open(&iso).unwrap();
        let bytes = v.materialize(&file).unwrap();
        let out = d.path().join("virtual.iso");
        std::fs::write(&out, &bytes).unwrap();
        let mut want = vec![0x42u8; 5000];
        want.resize(5120, 0); // padded to 512
        want.extend_from_slice(extra);
        let probe = IsoFs::mount(FileDevice::open(&out).unwrap(), MountOptions::new()).unwrap();
        for ns in probe.namespaces().iter().collect::<Vec<_>>() {
            let mut t =
                IsoFs::mount_namespace(FileDevice::open(&out).unwrap(), MountOptions::new(), ns)
                    .unwrap();
            assert_eq!(
                read_file(&mut t, "/casper/initrd", 1 << 20).as_deref(),
                Some(&want[..]),
                "{ns:?}"
            );
            // Other files are untouched.
            assert_eq!(
                read_file(&mut t, "/casper/vmlinuz", 1 << 20),
                Some(vec![7u8; 3000])
            );
        }
        // The original file is unchanged.
        let a2 = analyze(&iso).unwrap();
        assert_eq!(a2.initrds[0].len, 5000);
    }

    #[test]
    fn boot_image_adds_the_hook_param() {
        let d = tempfile::tempdir().unwrap();
        let iso = make_iso(d.path());
        let a = analyze(&iso).unwrap();
        assert_eq!(a.configs.len(), 1);
        let base_len = std::fs::metadata(&iso).unwrap().len();
        let v = boot_image(base_len, &a, b"HOOK");
        let file = std::fs::File::open(&iso).unwrap();
        let out = d.path().join("virtual.iso");
        std::fs::write(&out, v.materialize(&file).unwrap()).unwrap();
        let probe = IsoFs::mount(FileDevice::open(&out).unwrap(), MountOptions::new()).unwrap();
        for ns in probe.namespaces().iter().collect::<Vec<_>>() {
            let mut t =
                IsoFs::mount_namespace(FileDevice::open(&out).unwrap(), MountOptions::new(), ns)
                    .unwrap();
            let cfg = String::from_utf8(read_file(&mut t, "/boot/grub/grub.cfg", 1 << 20).unwrap())
                .unwrap();
            assert!(
                cfg.contains("linux /casper/vmlinuz rdinit=/bootyard/init"),
                "{ns:?}: {cfg}"
            );
            let initrd = read_file(&mut t, "/casper/initrd", 1 << 20).unwrap();
            assert!(initrd.ends_with(b"HOOK"));
        }
    }

    #[test]
    fn not_an_iso() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.iso");
        std::fs::write(&p, vec![0u8; 100_000]).unwrap();
        assert!(analyze(&p).is_err());
    }
}
