//! The iPXE boot menu, generated per client.
//!
//! Text menu only: bootyard never changes the console's graphics mode, so the
//! operating system starts with the firmware's own mode (changing it is what
//! leaves some UEFI machines with a squashed or garbled display).

use std::collections::BTreeSet;
use std::fmt::Write;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::arch::Arch;
use crate::catalog::Image;

/// Characters escaped in URL paths (keep `/`, `-`, `.`, `_`, `~`).
const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub fn url_path(rel: &str) -> String {
    utf8_percent_encode(rel, PATH).to_string()
}

/// Text safe for an iPXE script line: no control characters and no `$`
/// (iPXE expands `${...}` everywhere).
fn text(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && *c != '$').collect()
}

pub struct MenuInput<'a> {
    pub base: &'a str,
    pub mac: &'a str,
    pub arch: Option<Arch>,
    pub images: &'a [Image],
    pub timeout_secs: u32,
    pub default: &'a str,
}

/// Small script that restarts the request with the client's details.
pub fn bootstrap(base: &str) -> String {
    format!(
        "#!ipxe\nchain {base}/boot.ipxe?mac=${{net0/mac:hexhyp}}&buildarch=${{buildarch}}&platform=${{platform}}&version=${{version:uristring}} || shell\n"
    )
}

/// Sent to an iPXE that isn't bootyard's pinned build (for example the
/// old iPXE in a network card's option ROM): load ours first, so every client
/// runs the same, current iPXE (older 32-bit builds truncate HTTP offsets
/// past 4 GB, which breaks large ISOs).
pub fn upgrade(base: &str, arch: Arch) -> String {
    let file = if arch == Arch::Bios {
        "undionly.kpxe"
    } else {
        "ipxe.efi"
    };
    format!(
        "#!ipxe\nimgfetch {base}/event?stage=upgrade&mac=${{net0/mac:hexhyp}} ||\nchain --autofree {base}/loader/{}/{file} || shell\n",
        arch.dir()
    )
}

pub fn render(m: &MenuInput) -> String {
    let mut s = String::from("#!ipxe\n");
    let ev = |stage: &str, extra: &str| {
        format!(
            "imgfetch {}/event?stage={stage}&mac={}{extra} ||\n",
            m.base, m.mac
        )
    };
    s.push_str(&ev("menu", ""));
    let folders: BTreeSet<&str> = m
        .images
        .iter()
        .flat_map(|i| ancestors(i.folder()))
        .filter(|f| !f.is_empty())
        .collect();
    let folders: Vec<&str> = folders.into_iter().collect();
    let folder_label = |f: &str| {
        folders
            .iter()
            .position(|x| *x == f)
            .map(|i| format!("dir{i}"))
    };

    let default_label = m
        .images
        .iter()
        .position(|i| i.rel == m.default)
        .map(|i| format!("iso{i}"))
        .unwrap_or_else(|| "local".into());
    let timeout = if m.timeout_secs == 0 {
        String::new()
    } else {
        format!(" --timeout {}", u64::from(m.timeout_secs) * 1000)
    };

    // One menu per folder; the top level is "top".
    let mut menus: Vec<(&str, String)> = vec![("", "top".into())];
    for f in &folders {
        menus.push((f, folder_label(f).unwrap()));
    }
    for (folder, label) in &menus {
        let _ = writeln!(s, ":{label}");
        let title = if folder.is_empty() {
            "bootyard".to_string()
        } else {
            format!("bootyard / {}", text(folder))
        };
        let arch = m.arch.map(|a| format!(" ({a})")).unwrap_or_default();
        let _ = writeln!(s, "menu {}{arch}", text(&title));
        if !folder.is_empty() {
            let parent = folder.rsplit_once('/').map_or("", |(p, _)| p);
            let up = if parent.is_empty() {
                "top".to_string()
            } else {
                folder_label(parent).unwrap()
            };
            let _ = writeln!(s, "item {up} ..");
        }
        for sub in folders.iter().filter(|x| parent_of(x) == *folder) {
            let name = sub.rsplit('/').next().unwrap_or(sub);
            let _ = writeln!(s, "item {} {}/", folder_label(sub).unwrap(), text(name));
        }
        for (i, img) in m
            .images
            .iter()
            .enumerate()
            .filter(|(_, i)| i.folder() == *folder)
        {
            let _ = writeln!(s, "item iso{i} {}  ({})", text(img.name()), size(img.size));
        }
        let _ = writeln!(s, "item --gap");
        let _ = writeln!(s, "item local Boot from local disk");
        let _ = writeln!(s, "item shell iPXE shell");
        let default = if folder.is_empty() {
            default_label.as_str()
        } else {
            "local"
        };
        let t = if folder.is_empty() {
            timeout.as_str()
        } else {
            ""
        };
        let _ = writeln!(s, "choose --default {default}{t} target || goto local");
        let _ = writeln!(s, "goto ${{target}}");
    }
    for (i, img) in m.images.iter().enumerate() {
        let _ = writeln!(s, ":iso{i}");
        s.push_str(&ev("boot", &format!("&iso={}", url_path(&img.rel))));
        let _ = writeln!(
            s,
            "sanboot --no-describe {}/iso/{} || goto failed",
            m.base,
            url_path(&img.rel)
        );
    }
    s.push_str(":local\n");
    s.push_str(&ev("local", ""));
    if m.arch == Some(Arch::Bios) {
        s.push_str("sanboot --no-describe --drive 0x80 || exit\n");
    } else {
        // Back to the firmware, which tries the next boot option.
        s.push_str("exit\n");
    }
    s.push_str(":shell\nshell\ngoto top\n");
    s.push_str(":failed\n");
    s.push_str(&ev("failed", ""));
    s.push_str("echo Boot failed.\nprompt --timeout 10000 Press any key to return to the menu ||\ngoto top\n");
    s
}

fn parent_of(f: &str) -> &str {
    f.rsplit_once('/').map_or("", |(p, _)| p)
}

fn ancestors(f: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut cur = f;
    while !cur.is_empty() {
        v.push(cur);
        cur = parent_of(cur);
    }
    v
}

fn size(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", b as f64 / 1e6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imgs() -> Vec<Image> {
        vec![
            Image {
                rel: "Linux/Ubuntu/ubuntu 26.04.iso".into(),
                size: 6_500_000_000,
            },
            Image {
                rel: "Linux/mint.iso".into(),
                size: 3_000_000_000,
            },
            Image {
                rel: "win$11.iso".into(),
                size: 5_100_000_000,
            },
        ]
    }

    #[test]
    fn menu_structure() {
        let images = imgs();
        let s = render(&MenuInput {
            base: "http://10.99.0.1",
            mac: "bc-24-11-1f-be-79",
            arch: Some(Arch::X64Efi),
            images: &images,
            timeout_secs: 5,
            default: "Linux/mint.iso",
        });
        assert!(s.starts_with("#!ipxe\n"));
        assert!(s.contains(":top\nmenu bootyard (UEFI x64)\n"));
        assert!(s.contains("item dir0 Linux/"));
        assert!(s.contains("item dir1 Ubuntu/"));
        assert!(s.contains("choose --default iso1 --timeout 5000 target"));
        assert!(s.contains(
            "sanboot --no-describe http://10.99.0.1/iso/Linux/Ubuntu/ubuntu%2026.04.iso"
        ));
        // `$` never reaches the script as text, only percent-encoded.
        assert!(s.contains("item iso2 win11.iso"));
        assert!(s.contains("/iso/win%2411.iso"));
        assert!(s.contains(":local\n") && s.contains("\nexit\n"));
        // No graphics mode changes.
        assert!(!s.contains("console"));
        // Every goto/choose target exists.
        for line in s.lines() {
            if let Some(t) = line.strip_prefix("goto ").or(line.strip_prefix("item "))
                && !t.starts_with('$')
                && !t.starts_with("--")
            {
                let label = t.split_whitespace().next().unwrap();
                assert!(
                    s.contains(&format!("\n:{label}\n")),
                    "missing label {label}"
                );
            }
        }
    }

    #[test]
    fn bios_local_boot_and_default_fallback() {
        let images = imgs();
        let s = render(&MenuInput {
            base: "http://10.99.0.1",
            mac: "x",
            arch: Some(Arch::Bios),
            images: &images,
            timeout_secs: 0,
            default: "nope.iso",
        });
        assert!(s.contains("sanboot --no-describe --drive 0x80 || exit"));
        assert!(s.contains("choose --default local target"));
    }
}
