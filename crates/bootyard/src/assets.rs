//! Upstream boot loaders, embedded at build time from `assets/dist/` (run
//! `ci/fetch-assets.sh`; versions and digests are in `assets/manifest.toml`).

use crate::arch::Arch;

/// The version of the bundled iPXE (`${version}` starts with it).
pub const IPXE_VERSION: &str = "2.0.0";

macro_rules! asset {
    ($path:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/dist/",
            $path
        ))
    };
}

static BIOS_UNDIONLY: &[u8] = asset!("ipxe/x86_64/undionly.kpxe");
static IA32_IPXE: &[u8] = asset!("ipxe/i386/snponly.efi");
static X64_SHIM: &[u8] = asset!("ipxe/x86_64-sb/snponly-shim.efi");
static X64_IPXE: &[u8] = asset!("ipxe/x86_64-sb/snponly.efi");
static ARM64_SHIM: &[u8] = asset!("ipxe/arm64-sb/snponly-shim.efi");
static ARM64_IPXE: &[u8] = asset!("ipxe/arm64-sb/snponly.efi");
pub static WIMBOOT_X64: &[u8] = asset!("wimboot");
pub static WIMBOOT_ARM64: &[u8] = asset!("wimboot.arm64");
pub static WIMBOOT_IA32: &[u8] = asset!("wimboot.i386");

/// A loader file for `arch`, by its name under the architecture's directory
/// (`undionly.kpxe`, `shim.efi`, `ipxe.efi`).
pub fn loader(arch: Arch, name: &str) -> Option<&'static [u8]> {
    Some(match (arch, name) {
        (Arch::Bios, "undionly.kpxe") => BIOS_UNDIONLY,
        (Arch::Ia32Efi, "ipxe.efi") => IA32_IPXE,
        (Arch::X64Efi, "shim.efi") => X64_SHIM,
        (Arch::X64Efi, "ipxe.efi") => X64_IPXE,
        (Arch::Arm64Efi, "shim.efi") => ARM64_SHIM,
        (Arch::Arm64Efi, "ipxe.efi") => ARM64_IPXE,
        _ => return None,
    })
}

pub fn wimboot(arch: Arch) -> Option<&'static [u8]> {
    Some(match arch {
        Arch::X64Efi | Arch::Bios => WIMBOOT_X64,
        Arch::Arm64Efi => WIMBOOT_ARM64,
        Arch::Ia32Efi => WIMBOOT_IA32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaders_are_real_binaries() {
        // PE/COFF images start with "MZ".
        for (a, n) in [
            (Arch::X64Efi, "shim.efi"),
            (Arch::X64Efi, "ipxe.efi"),
            (Arch::Arm64Efi, "shim.efi"),
            (Arch::Arm64Efi, "ipxe.efi"),
            (Arch::Ia32Efi, "ipxe.efi"),
        ] {
            assert_eq!(&loader(a, n).unwrap()[..2], b"MZ", "{a:?} {n}");
        }
        assert!(loader(Arch::Bios, "undionly.kpxe").unwrap().len() > 30_000);
        assert!(loader(Arch::Bios, "shim.efi").is_none());
    }
}
