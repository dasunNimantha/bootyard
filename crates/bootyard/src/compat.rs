//! What `bootyard check --json` reports for each image, used by the ISO
//! compatibility lab (CI): the ISO is analysed the way the server does it and
//! its boot image is built with the Linux hook, so a distribution whose
//! layout bootyard can't handle shows up without booting it.

use std::path::Path;

use serde_json::{Value, json};

use crate::iso;

/// One JSON object per image under `dir`.
pub fn inspect(dir: &Path) -> Vec<Value> {
    crate::catalog::scan(dir)
        .into_iter()
        .map(|img| inspect_one(dir, &img))
        .collect()
}

fn inspect_one(dir: &Path, img: &crate::catalog::Image) -> Value {
    let path = dir.join(&img.rel);
    let mut out = json!({ "image": img.rel, "size": img.size });
    // A parser panic on a strange image must not stop the lab.
    let analysed = std::panic::catch_unwind(|| iso::analyze(&path))
        .unwrap_or_else(|_| Err("the ISO parser panicked".into()));
    let a = match analysed {
        Ok(a) => a,
        Err(e) => {
            out["ok"] = false.into();
            out["problems"] = json!([format!("not usable: {e}")]);
            return out;
        }
    };
    let mut problems: Vec<String> = Vec::new();
    let hook = if a.kind == iso::Kind::Linux {
        crate::hook::cpio(&crate::hook::HookConfig {
            server: std::net::Ipv4Addr::new(10, 0, 0, 1),
            http_port: 80,
            nbd_port: 10809,
            export: &img.rel,
        })
    } else {
        Vec::new()
    };
    let patched = a
        .configs
        .iter()
        .filter(|(_, t)| iso::cfg::add_kernel_param(t, iso::HOOK_PARAM).is_some())
        .count();
    let image = iso::boot_image(img.size, &a, &hook);
    if a.kind == iso::Kind::Linux {
        if a.initrds.is_empty() {
            problems.push("no initrd found".into());
        }
        if a.configs.is_empty() {
            problems.push("no boot loader config found".into());
        } else if patched == 0 {
            problems.push("no kernel command line could be patched".into());
        }
    }
    if a.kind == iso::Kind::Other {
        problems
            .push("not recognised: no initrd found in the boot configs, so no network hook".into());
    }
    if !a.bios && a.efi.is_empty() {
        problems.push("neither BIOS nor UEFI boot loader found".into());
    }
    if a.kind == iso::Kind::Windows && a.win_files.len() < 4 {
        problems.push("a file wimboot needs is missing".into());
    }
    out["ok"] = problems.is_empty().into();
    out["problems"] = problems.into();
    out["kind"] = serde_json::to_value(a.kind).unwrap_or_default();
    out["family"] = serde_json::to_value(a.family).unwrap_or_default();
    out["volume"] = a.volume.clone().into();
    out["bios"] = a.bios.into();
    out["efi"] = serde_json::to_value(&a.efi).unwrap_or_default();
    out["efi_unsigned"] = serde_json::to_value(&a.efi_unsigned).unwrap_or_default();
    out["initrds"] = a.initrds.len().into();
    out["configs"] = a.configs.len().into();
    out["patched_configs"] = patched.into();
    out["boot_image_size"] = image.len().into();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_a_linux_iso_and_a_broken_one() {
        let d = tempfile::tempdir().unwrap();
        let iso_path = crate::iso::tests::make_iso(d.path());
        std::fs::write(d.path().join("broken.iso"), vec![0u8; 100_000]).unwrap();
        // Old enough not to be "still being copied".
        for f in [
            "broken.iso",
            iso_path.file_name().unwrap().to_str().unwrap(),
        ] {
            let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
            std::fs::File::options()
                .write(true)
                .open(d.path().join(f))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let v = inspect(d.path());
        let ok = v.iter().find(|x| x["image"] == "test.iso").unwrap();
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["kind"], "linux");
        assert!(ok["initrds"].as_u64().unwrap() >= 1);
        assert!(ok["patched_configs"].as_u64().unwrap() >= 1);
        assert!(ok["boot_image_size"].as_u64().unwrap() > ok["size"].as_u64().unwrap());
        let bad = v.iter().find(|x| x["image"] == "broken.iso").unwrap();
        assert_eq!(bad["ok"], false);
        assert!(
            bad["problems"][0]
                .as_str()
                .unwrap()
                .starts_with("not usable")
        );
    }
}
