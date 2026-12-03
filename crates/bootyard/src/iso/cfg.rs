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
    // syslinux resolves relative paths against its working directory, which
    // a CONFIG line can move (SystemRescue: `CONFIG ... APPEND /sysresccd/`
    // then `boot/syslinux/x.cfg`). Offer the path against the config's
    // folder and each folder above it; the caller keeps those that exist.
    let candidates: Vec<String> = if p.starts_with('/') {
        vec![normalize(p)]
    } else {
        let mut v = Vec::new();
        let mut base = normalize(cfg_dir);
        loop {
            v.push(normalize(&format!("{}/{p}", base.trim_end_matches('/'))));
            if base == "/" {
                break;
            }
            base = match base.rsplit_once('/') {
                Some(("", _)) | None => "/".to_string(),
                Some((parent, _)) => parent.to_string(),
            };
        }
        v
    };
    // Bounded: a crafted config can't make this grow without limit.
    for c in candidates {
        if out.len() >= 1024 {
            break;
        }
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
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

/// Adds `param` to every kernel command line in a GRUB or syslinux config:
/// right after the kernel path on GRUB `linux` lines (before any `--`, which
/// would pass it to init instead), and right after `append` on syslinux
/// lines. Returns `None` if nothing changed.
pub fn add_kernel_param(text: &str, param: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 256);
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let eol = &line[body.len()..];
        let indent_len = body.len() - body.trim_start().len();
        let (indent, rest) = body.split_at(indent_len);
        let mut words = rest.splitn(2, char::is_whitespace);
        let first = words.next().unwrap_or("");
        let tail = words.next().unwrap_or("");
        let kw = first.to_ascii_lowercase();
        let new = match kw.as_str() {
            "linux" | "linuxefi" | "linux16"
                if !tail.trim().is_empty() && !rest.contains(param) =>
            {
                let tail = tail.trim_start();
                let (kernel, args) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
                let args = args.trim_start();
                Some(format!(
                    "{indent}{first} {kernel} {param}{}{}",
                    if args.is_empty() { "" } else { " " },
                    args
                ))
            }
            "append" if !rest.contains(param) => {
                Some(format!("{indent}{first} {param} {}", tail.trim_start()))
            }
            _ => None,
        };
        match new {
            Some(n) => {
                out.push_str(n.trim_end());
                out.push_str(eol);
                changed = true;
            }
            None => out.push_str(line),
        }
    }
    changed.then_some(out)
}

/// Parameters that make archiso fetch its root file system from a network
/// server. bootyard attaches the whole ISO, so the system is booted from
/// it instead: some ISOs are rebuilt for other PXE servers with these baked
/// in (e.g. `archiso_http_srv=http://<old server>/`), and that server may
/// be gone.
const NET_MEDIUM: [&str; 3] = ["archiso_http_srv=", "archiso_nfs_srv=", "archiso_nbd_srv="];

/// Boots from the local medium: removes [`NET_MEDIUM`] parameters (and
/// `sysrescuecfg=` URLs, whose files are on the ISO too) and, where the
/// line then has no way to find the medium, adds `archisolabel=<label>`.
pub fn local_medium(text: &str, label: &str) -> Option<String> {
    let label_ok = !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b));
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let mut l = line.to_string();
        let mut removed_net = false;
        for p in NET_MEDIUM {
            while let Some((a, b)) = find_param(&l, p, false) {
                l.replace_range(a..b, "");
                removed_net = true;
            }
        }
        while let Some((a, b)) = find_param(&l, "sysrescuecfg=", true) {
            l.replace_range(a..b, "");
            changed = true;
        }
        if removed_net {
            changed = true;
            if label_ok && !l.contains("archisolabel=") && !l.contains("archisodevice=") {
                // Insert where the first removed parameter was, i.e. next to
                // the other kernel parameters (also inside quotes).
                let at = l.find("archisobasedir=").map(|i| {
                    i + l[i..]
                        .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                        .unwrap_or(l.len() - i)
                });
                let ins = format!(" archisolabel={label}");
                match at {
                    Some(i) => l.insert_str(i, &ins),
                    None => match l.find("ip=dhcp") {
                        Some(i) => l.insert_str(i, &format!("archisolabel={label} ")),
                        None => {
                            let end = l.trim_end_matches(['\n', '\r', '"', '\'']).len();
                            l.insert_str(end, &ins)
                        }
                    },
                }
            }
        }
        // Tidy the spaces left behind.
        if removed_net || l != line {
            // Collapse doubled spaces after the indentation only.
            let ind = l.len() - l.trim_start().len();
            let (head, mut body) = (l[..ind].to_string(), l[ind..].to_string());
            while body.contains("  ") {
                body = body.replace("  ", " ");
            }
            l = head + &body;
            l = l.replace("=\" ", "=\"").replace(" \"\n", "\"\n");
        }
        out.push_str(&l);
    }
    changed.then_some(out)
}

/// The byte range of a ` name=value` parameter (with the space before it),
/// starting at a word boundary. `url_only`: only values starting with
/// http:// or https://.
fn find_param(l: &str, name: &str, url_only: bool) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(i) = l[from..].find(name).map(|i| i + from) {
        let before = l[..i].chars().last();
        let boundary = before.is_none_or(|c| c.is_whitespace() || c == '"' || c == '\'');
        let vstart = i + name.len();
        let end = l[vstart..]
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .map_or(l.len(), |e| vstart + e);
        let value = &l[vstart..end];
        if boundary && (!url_only || value.starts_with("http://") || value.starts_with("https://"))
        {
            // Take one space before it along, if there is one.
            let start = if before.is_some_and(|c| c == ' ' || c == '\t') {
                i - 1
            } else {
                i
            };
            return Some((start, end));
        }
        from = vstart;
    }
    None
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
        let p = initrd_paths(sr, "/sysresccd/boot/syslinux");
        // Relative to the config's folder and every folder above it.
        assert!(
            p.contains(&"/sysresccd/boot/x86_64/sysresccd.img".to_string()),
            "{p:?}"
        );
        assert!(p.contains(&"/sysresccd/boot/syslinux/boot/x86_64/sysresccd.img".to_string()));
        assert!(p.contains(&"/boot/x86_64/sysresccd.img".to_string()));
        let deb = "label install\n\tkernel /install.amd/vmlinuz\n\tappend vga=788 initrd=/install.amd/initrd.gz --- quiet\n";
        assert_eq!(initrd_paths(deb, "/isolinux"), ["/install.amd/initrd.gz"]);
        assert_eq!(
            includes("include txt.cfg\nINCLUDE ../menu.cfg\n", "/isolinux"),
            ["/isolinux/txt.cfg", "/txt.cfg", "/menu.cfg"]
        );
    }

    #[test]
    fn kernel_params() {
        let g = "menuentry x {\n\tlinux\t/casper/vmlinuz  --- quiet splash\n\tinitrd /casper/initrd\n}\n";
        let n = add_kernel_param(g, "rdinit=/bootyard/init").unwrap();
        assert!(
            n.contains("\tlinux /casper/vmlinuz rdinit=/bootyard/init --- quiet splash\n"),
            "{n}"
        );
        assert!(n.contains("\tinitrd /casper/initrd\n"));
        // Idempotent.
        assert!(add_kernel_param(&n, "rdinit=/bootyard/init").is_none());

        // A SystemRescue rebuilt for another PXE server: boot it from the
        // attached ISO instead (its sysrescue.d has the same YAML files).
        let sr = "if [ -z \"$archiso_param\" ]; then\n\tarchiso_param=\"archisolabel=RESCUE1303\"\nfi\narchiso_param=\"archiso_http_srv=http://10.0.0.20:8080/ ip=dhcp sysrescuecfg=http://10.0.0.20:8080/100-defaults.yaml sysrescuecfg=http://10.0.0.20:8080/200-remote.yaml\"\n\tlinux /sysresccd/boot/x86_64/vmlinuz archisobasedir=sysresccd $archiso_param iomem=relaxed\n";
        let n = local_medium(sr, "RESCUE1303").unwrap();
        assert!(
            n.contains("archiso_param=\"archisolabel=RESCUE1303 ip=dhcp\"\n"),
            "{n}"
        );
        assert!(
            !n.contains("10.0.0.20")
                && n.contains("\tarchiso_param=\"archisolabel=RESCUE1303\"\n")
        );
        assert!(n.contains("archisobasedir=sysresccd $archiso_param iomem=relaxed"));
        // On a kernel line next to archisobasedir; nothing else changes.
        let k = "  APPEND archisobasedir=arch archiso_nfs_srv=10.0.0.1:/srv quiet\n";
        assert_eq!(
            local_medium(k, "ARCH_2026").unwrap(),
            "  APPEND archisobasedir=arch archisolabel=ARCH_2026 quiet\n"
        );
        assert!(local_medium("linux /vmlinuz archisolabel=X quiet\n", "X").is_none());
        assert!(local_medium("x sysrescuecfg=local.yaml\n", "X").is_none());
        let s = "LABEL a\r\n  KERNEL /v\r\n  APPEND initrd=/i quiet\r\n";
        let n = add_kernel_param(s, "rdinit=/bootyard/init").unwrap();
        assert!(
            n.contains("  APPEND rdinit=/bootyard/init initrd=/i quiet\r\n"),
            "{n:?}"
        );
        assert!(add_kernel_param("set timeout=5\n", "x").is_none());
        assert_eq!(
            add_kernel_param("linux /vmlinuz\n", "p").as_deref(),
            Some("linux /vmlinuz p\n")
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
