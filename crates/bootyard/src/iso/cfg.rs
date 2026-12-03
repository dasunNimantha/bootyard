//! Finding initrd paths in GRUB and syslinux configuration files.

/// Initrd paths named in a GRUB or syslinux config (`cfg_dir` resolves
/// relative syslinux paths). Paths with unexpanded variables are skipped.
pub fn initrd_paths(text: &str, cfg_dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else { continue };
        match first.to_ascii_lowercase().as_str() {
            "initrd" | "initrd16" | "initrdefi" => {
                // GRUB: several space-separated paths. syslinux: comma list.
                for w in words {
                    for p in w.split(',') {
                        push(&mut out, p, cfg_dir);
                    }
                }
            }
            "append" | "linux" | "linuxefi" | "linux16" | "kernel" => {
                for w in words {
                    if let Some(v) = w.strip_prefix("initrd=") {
                        for p in v.split(',') {
                            push(&mut out, p, cfg_dir);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Other config files a config pulls in (syslinux `include`/`config`,
/// GRUB `source`/`configfile`).
pub fn includes(text: &str, cfg_dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut w = line.split_whitespace();
        let (Some(k), Some(v)) = (w.next(), w.next()) else {
            continue;
        };
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "include" | "config" | "source" | "configfile"
        ) {
            push(&mut out, v, cfg_dir);
        }
    }
    out
}

fn push(out: &mut Vec<String>, raw: &str, cfg_dir: &str) {
    let mut p = raw.trim_matches('"').trim();
    // GRUB device prefixes: (cd0)/x, ($root)/x, (loop)/x.
    if p.starts_with('(')
        && let Some(i) = p.find(')')
    {
        p = &p[i + 1..];
    }
    if p.is_empty() || p.contains('$') {
        return;
    }
    let abs = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("{}/{p}", cfg_dir.trim_end_matches('/'))
    };
    let norm = normalize(&abs);
    if !norm.is_empty() && !out.contains(&norm) {
        out.push(norm);
    }
}

/// Resolves `.` and `..` (never above the root).
pub fn normalize(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Microcode images are loaded before the real initrd and must stay as
/// they are.
pub fn is_microcode(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name.contains("ucode") || name.contains("microcode")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grub_configs() {
        let ubuntu = "menuentry \"Try or Install Ubuntu\" {\n\tset gfxpayload=keep\n\tlinux\t/casper/vmlinuz  --- quiet splash\n\tinitrd\t/casper/initrd\n}\n";
        assert_eq!(initrd_paths(ubuntu, "/boot/grub"), ["/casper/initrd"]);
        let manjaro = "  initrd /boot/intel_ucode.img /boot/amd_ucode.img /boot/initramfs-x86_64.img\n  initrd ${isofile}/x.img\n";
        assert_eq!(
            initrd_paths(manjaro, "/boot/grub"),
            [
                "/boot/intel_ucode.img",
                "/boot/amd_ucode.img",
                "/boot/initramfs-x86_64.img"
            ]
        );
        assert_eq!(
            initrd_paths("initrdefi ($root)/live/initrd.img", "/"),
            ["/live/initrd.img"]
        );
    }

    #[test]
    fn syslinux_configs() {
        let sr = "LABEL sysresccd\nLINUX boot/x86_64/vmlinuz\nINITRD boot/intel_ucode.img,boot/amd_ucode.img,boot/x86_64/sysresccd.img\nAPPEND archisobasedir=sysresccd\n";
        assert_eq!(
            initrd_paths(sr, "/sysresccd"),
            [
                "/sysresccd/boot/intel_ucode.img",
                "/sysresccd/boot/amd_ucode.img",
                "/sysresccd/boot/x86_64/sysresccd.img"
            ]
        );
        let deb = "label install\n\tkernel /install.amd/vmlinuz\n\tappend vga=788 initrd=/install.amd/initrd.gz --- quiet\n";
        assert_eq!(initrd_paths(deb, "/isolinux"), ["/install.amd/initrd.gz"]);
        assert_eq!(
            includes("include txt.cfg\nINCLUDE ../menu.cfg\n", "/isolinux"),
            ["/isolinux/txt.cfg", "/menu.cfg"]
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(normalize("/a/./b/../c"), "/a/c");
        assert_eq!(normalize("/../../x"), "/x");
        assert!(is_microcode("/boot/intel_ucode.img"));
        assert!(!is_microcode("/casper/initrd"));
    }
}
