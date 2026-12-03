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

/// An image as the menu shows it.
pub struct MenuItem {
    pub image: Image,
    /// `Ok(description)` if it boots on this client, `Err(reason)` if not.
    pub state: Result<String, String>,
    /// Windows Setup/PE: booted with wimboot instead of sanboot.
    pub windows: bool,
}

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

/// Text safe for an iPXE script line. iPXE expands `${...}` anywhere,
/// splits on spaces and treats `;`, `&&`, `||` and `#` as syntax, so only
/// letters, digits, spaces and plain punctuation pass; anything else
/// becomes `_` (a file named `x ; goto iso3 ;.iso` must not run commands).
fn text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || " ._-+()[],@=~".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub struct MenuInput<'a> {
    pub base: &'a str,
    pub mac: &'a str,
    pub arch: Option<Arch>,
    pub items: &'a [MenuItem],
    pub timeout_secs: u32,
    pub default: &'a str,
    /// An answer file is configured (Windows unattended install).
    pub unattend: bool,
}

/// Small script that restarts the request with the client's details.
pub fn bootstrap(base: &str) -> String {
    format!(
        "#!ipxe\nchain {base}/boot.ipxe?mac=${{net0/mac:hexhyp}}&buildarch=${{buildarch}}&platform=${{platform}}&version=${{version:uristring}}&sb=${{efi/SecureBoot:hex}} || shell\n"
    )
}

/// While booting is paused in the admin UI: back to the firmware, which
/// tries its next boot device.
pub fn paused() -> String {
    "#!ipxe\necho bootyard: the boot service is paused\nsleep 3\nexit\n".into()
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
            "imgfetch --name byt-event {}/event?stage={stage}&mac={}{extra} && imgfree byt-event ||\n",
            m.base, m.mac
        )
    };
    s.push_str(&ev("menu", ""));
    let folders: BTreeSet<&str> = m
        .items
        .iter()
        .flat_map(|i| ancestors(i.image.folder()))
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
        .items
        .iter()
        .position(|i| i.image.rel == m.default && i.state.is_ok())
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
        for (i, it) in m
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.image.folder() == *folder)
        {
            match &it.state {
                Ok(_) => {
                    let _ = writeln!(
                        s,
                        "item iso{i} {}  ({})",
                        text(it.image.name()),
                        size(it.image.size)
                    );
                }
                Err(why) => {
                    let _ = writeln!(s, "item --gap   {}  [{}]", text(it.image.name()), text(why));
                }
            }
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
    for (i, it) in m.items.iter().enumerate() {
        if it.state.is_err() {
            continue;
        }
        let img = &it.image;
        let _ = writeln!(s, ":iso{i}");
        s.push_str(&ev("boot", &format!("&iso={}", url_path(&img.rel))));
        if it.windows {
            // wimboot (Microsoft-signed) with the files it needs, read
            // straight from the ISO, plus bootyard's agent and its settings.
            // Each file is named twice: `--name` for UEFI (wimboot reads the
            // images by name) and the trailing argument for BIOS (iPXE puts
            // that name on the CPIO archive it hands to wimboot).
            let dir = m.arch.unwrap_or(Arch::X64Efi).dir();
            let rel = url_path(&img.rel);
            // On BIOS iPXE hands wimboot every registered image as one CPIO
            // archive; earlier scripts would be in it as raw data.
            let _ = writeln!(s, "imgfree");
            let _ = writeln!(
                s,
                "echo Starting Windows Setup from {}: loading Windows PE (boot.wim is the large one)...",
                text(img.name())
            );
            let _ = writeln!(s, "kernel {}/loader/{dir}/wimboot || goto failed", m.base);
            for name in ["bootmgr", "BCD", "boot.sdi"] {
                let _ = writeln!(
                    s,
                    "initrd --name {name} {}/win/{name}/{rel} {name} ||",
                    m.base
                );
            }
            for name in ["winpeshl.ini", "bootyard.ini"] {
                let _ = writeln!(
                    s,
                    "initrd --name {name} {}/win/{name}/{rel}?mac={} {name} || goto failed",
                    m.base, m.mac
                );
            }
            let _ = writeln!(
                s,
                "initrd --name yard-agent.exe {}/win/yard-agent.exe/{rel} yard-agent.exe || goto failed",
                m.base
            );
            if m.unattend {
                let _ = writeln!(
                    s,
                    "initrd --name autounattend.xml {}/win/autounattend.xml/{rel} autounattend.xml || goto failed",
                    m.base
                );
            }
            let _ = writeln!(
                s,
                "initrd --name boot.wim {}/win/boot.wim/{rel} boot.wim || goto failed",
                m.base
            );
            let _ = writeln!(s, "boot || goto failed");
            continue;
        }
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

    fn imgs() -> Vec<MenuItem> {
        let ok = |rel: &str, size| MenuItem {
            image: Image {
                rel: rel.into(),
                size,
            },
            state: Ok("Linux".into()),
            windows: rel.starts_with("win"),
        };
        vec![
            ok("Linux/Ubuntu/ubuntu 26.04.iso", 6_500_000_000),
            ok("Linux/mint.iso", 3_000_000_000),
            ok("win$11.iso", 5_100_000_000),
            MenuItem {
                image: Image {
                    rel: "arm.iso".into(),
                    size: 1_000_000_000,
                },
                state: Err("ARM64 only".into()),
                windows: false,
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
            items: &images,
            timeout_secs: 5,
            default: "Linux/mint.iso",
            unattend: false,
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
        assert!(s.contains("item iso2 win_11.iso"));
        // Windows images boot through wimboot.
        assert!(s.contains("imgfree\necho Starting Windows Setup from win_11.iso: loading Windows PE"));
        assert!(s.contains("...\nkernel http://10.99.0.1/loader/x64/wimboot"));
        // No answer file configured: not requested (iPXE would print an error).
        assert!(!s.contains("autounattend.xml"));
        // Progress events don't leave images behind.
        assert!(s.contains("imgfetch --name byt-event http://10.99.0.1/event?stage=menu"));
        assert!(s.contains("&& imgfree byt-event ||"));
        assert!(s.contains(
            "initrd --name boot.wim http://10.99.0.1/win/boot.wim/win%2411.iso boot.wim "
        ));
        assert!(s.contains("initrd --name bootyard.ini http://10.99.0.1/win/bootyard.ini/win%2411.iso?mac=bc-24-11-1f-be-79 bootyard.ini "));
        assert!(s.contains(":local\n") && s.contains("\nexit\n"));
        // Images that can't boot here are shown, not selectable.
        assert!(s.contains("item --gap   arm.iso  [ARM64 only]"));
        assert!(!s.contains(":iso3\n"));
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
    fn names_cannot_inject_ipxe_commands() {
        for evil in [
            "x ; goto iso3 ;.iso",
            "a && chain http://evil/x.iso",
            "b || shell.iso",
            "c #x.iso",
            "d ${net0/mac}.iso",
        ] {
            let images = vec![MenuItem {
                image: Image {
                    rel: format!("dir; goto x/{evil}"),
                    size: 1,
                },
                state: Ok("Linux".into()),
                windows: false,
            }];
            let s = render(&MenuInput {
                base: "http://10.99.0.1",
                mac: "m",
                arch: Some(Arch::X64Efi),
                items: &images,
                timeout_secs: 5,
                default: "local",
                unattend: false,
            });
            for line in s
                .lines()
                .filter(|l| l.starts_with("item ") || l.starts_with("menu "))
            {
                for tok in [";", "&&", "||", "#", "$"] {
                    assert!(!line.contains(tok), "{tok:?} in {line:?}");
                }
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
            items: &images,
            timeout_secs: 0,
            default: "nope.iso",
            unattend: false,
        });
        assert!(s.contains("sanboot --no-describe --drive 0x80 || exit"));
        assert!(s.contains("choose --default local target"));
    }
}
