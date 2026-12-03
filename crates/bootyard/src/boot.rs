//! Which file a TFTP path means.
//!
//! Paths are virtual: `bios/undionly.kpxe`, `x64/shim.efi`, `x64/ipxe.efi`,
//! `arm64/shim.efi`, `arm64/ipxe.efi`, `ia32/ipxe.efi`. The signed shim always
//! asks for `/ipxe.efi` at the TFTP root, so that name is answered by the
//! architecture of the client's previous request (or its DHCP request).

use std::net::Ipv4Addr;
use std::sync::Arc;

use crate::arch::Arch;
use crate::assets;
use crate::state::Shared;

pub fn tftp_file(shared: &Shared, path: &str, ip: Ipv4Addr) -> Option<Arc<[u8]>> {
    if !shared.may_boot() {
        return None;
    }
    let p = path
        .trim_start_matches('/')
        .replace('\\', "/")
        .to_ascii_lowercase();
    let (arch, data): (Arch, &'static [u8]) = match p.split_once('/') {
        Some((dir, name)) => {
            let arch = Arch::from_dir(dir)?;
            (arch, assets::loader(arch, name)?)
        }
        None if p == "ipxe.efi" => {
            let arch = shared
                .ip_arch(ip)
                .filter(|a| a.is_efi())
                .unwrap_or(Arch::X64Efi);
            (arch, assets::loader(arch, "ipxe.efi")?)
        }
        None if p == "autoexec.ipxe" => {
            // iPXE looks for this on the TFTP server it was loaded from
            // before anything else: send it to the menu, whatever the DHCP
            // server put in its options.
            let base = http_base(shared);
            shared.event(None, Some(ip), "tftp", "autoexec.ipxe".into());
            return Some(Arc::from(
                format!("#!ipxe\ndhcp || goto retry\ngoto go\n:retry\nsleep 2\ndhcp || shell\n:go\nchain {base}/boot.ipxe || shell\n")
                    .into_bytes(),
            ));
        }
        None => return None,
    };
    shared.set_ip_arch(ip, arch);
    shared.event(None, Some(ip), "tftp", format!("{p} ({arch})"));
    Some(Arc::from(data))
}

pub fn http_base(shared: &Shared) -> String {
    if shared.cfg().http_port == 80 {
        format!("http://{}", shared.iface().addr)
    } else {
        format!("http://{}:{}", shared.iface().addr, shared.cfg().http_port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::net::Iface;

    fn shared() -> Shared {
        Shared::new(
            Config::parse("interface = \"lo\"").unwrap(),
            Iface {
                index: 1,
                addr: Ipv4Addr::new(10, 99, 0, 1),
                netmask: Ipv4Addr::new(255, 255, 255, 0),
            },
        )
    }

    #[test]
    fn virtual_paths() {
        let s = shared();
        let ip = Ipv4Addr::new(10, 99, 0, 106);
        assert!(tftp_file(&s, "bios/undionly.kpxe", ip).is_some());
        assert!(tftp_file(&s, "/x64/shim.efi", ip).is_some());
        assert!(tftp_file(&s, "x64/../../etc/passwd", ip).is_none());
        assert!(tftp_file(&s, "revocations_sbat.efi", ip).is_none());
        // After arm64/shim.efi, the root ipxe.efi is the arm64 build.
        let arm = Ipv4Addr::new(10, 99, 0, 107);
        tftp_file(&s, "arm64/shim.efi", arm).unwrap();
        let a = tftp_file(&s, "ipxe.efi", arm).unwrap();
        assert_eq!(&*a, assets::loader(Arch::Arm64Efi, "ipxe.efi").unwrap());
        let x = tftp_file(&s, "/ipxe.efi", ip).unwrap();
        assert_eq!(&*x, assets::loader(Arch::X64Efi, "ipxe.efi").unwrap());
        let auto = tftp_file(&s, "autoexec.ipxe", ip).unwrap();
        assert!(String::from_utf8_lossy(&auto).contains("chain http://10.99.0.1/boot.ipxe"));
    }
}
