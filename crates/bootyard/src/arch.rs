//! Client firmware types, from DHCP option 93 (RFC 4578 and the IANA
//! "Processor Architecture Types" registry) and the vendor class.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// x86 BIOS (legacy PXE ROM).
    Bios,
    /// 32-bit x86 UEFI.
    Ia32Efi,
    /// x86-64 UEFI.
    X64Efi,
    /// ARM64 UEFI.
    Arm64Efi,
}

impl Arch {
    /// From option 93's first value.
    pub fn from_option93(v: u16) -> Option<Self> {
        Some(match v {
            0x00 => Arch::Bios,
            0x06 | 0x0f => Arch::Ia32Efi,
            0x07 | 0x09 | 0x10 => Arch::X64Efi,
            0x0b | 0x13 => Arch::Arm64Efi,
            _ => return None,
        })
    }

    /// From a PXE vendor class like `PXEClient:Arch:00007:UNDI:003016`.
    pub fn from_vendor_class(vc: &str) -> Option<Self> {
        let rest = vc.split("Arch:").nth(1)?;
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        Self::from_option93(num.parse().ok()?)
    }

    /// From iPXE's `${buildarch}`/`${platform}` pair.
    pub fn from_ipxe(buildarch: &str, platform: &str) -> Option<Self> {
        Some(match (buildarch, platform) {
            (_, "pcbios") => Arch::Bios,
            ("i386", "efi") => Arch::Ia32Efi,
            ("x86_64", "efi") => Arch::X64Efi,
            ("arm64", "efi") => Arch::Arm64Efi,
            _ => return None,
        })
    }

    pub fn is_efi(self) -> bool {
        self != Arch::Bios
    }

    /// The directory name used in TFTP/HTTP paths.
    pub fn dir(self) -> &'static str {
        match self {
            Arch::Bios => "bios",
            Arch::Ia32Efi => "ia32",
            Arch::X64Efi => "x64",
            Arch::Arm64Efi => "arm64",
        }
    }

    pub fn from_dir(d: &str) -> Option<Self> {
        Some(match d {
            "bios" => Arch::Bios,
            "ia32" => Arch::Ia32Efi,
            "x64" => Arch::X64Efi,
            "arm64" => Arch::Arm64Efi,
            _ => return None,
        })
    }

    /// The first file a PXE ROM loads over TFTP.
    pub fn first_stage(self) -> &'static str {
        match self {
            Arch::Bios => "bios/undionly.kpxe",
            // No Microsoft-signed shim exists for 32-bit UEFI.
            Arch::Ia32Efi => "ia32/ipxe.efi",
            Arch::X64Efi => "x64/shim.efi",
            Arch::Arm64Efi => "arm64/shim.efi",
        }
    }
}

impl std::fmt::Display for Arch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Arch::Bios => "BIOS",
            Arch::Ia32Efi => "UEFI ia32",
            Arch::X64Efi => "UEFI x64",
            Arch::Arm64Efi => "UEFI arm64",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option93() {
        assert_eq!(Arch::from_option93(0), Some(Arch::Bios));
        assert_eq!(Arch::from_option93(7), Some(Arch::X64Efi));
        assert_eq!(Arch::from_option93(9), Some(Arch::X64Efi));
        assert_eq!(Arch::from_option93(11), Some(Arch::Arm64Efi));
        assert_eq!(Arch::from_option93(0x19), None);
    }

    #[test]
    fn vendor_class() {
        assert_eq!(
            Arch::from_vendor_class("PXEClient:Arch:00007:UNDI:003016"),
            Some(Arch::X64Efi)
        );
        assert_eq!(
            Arch::from_vendor_class("PXEClient:Arch:00000:UNDI:002001"),
            Some(Arch::Bios)
        );
        assert_eq!(Arch::from_vendor_class("MSFT 5.0"), None);
    }

    #[test]
    fn dirs_round_trip() {
        for a in [Arch::Bios, Arch::Ia32Efi, Arch::X64Efi, Arch::Arm64Efi] {
            assert_eq!(Arch::from_dir(a.dir()), Some(a));
        }
    }
}
