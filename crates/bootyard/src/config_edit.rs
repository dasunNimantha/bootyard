//! Saving settings from the admin UI back into `config.toml`, keeping the
//! file's comments and layout (toml_edit).

use std::io::Write;
use std::path::Path;

use toml_edit::{DocumentMut, Item, Table, value};

use crate::config::Config;

/// One change: a dotted key (`dhcp.mode`) and its new value, or `None` to
/// remove the key (the default applies again).
pub type Change = (&'static str, Option<Item>);

/// Applies `changes` to the file at `path`. The result must be a valid
/// configuration, or the file is left as it was. Returns the new
/// configuration.
pub fn update(path: &Path, changes: &[Change]) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (new_text, cfg) = apply(&text, changes)?;
    write_atomic(path, &new_text).map_err(|e| format!("saving {}: {e}", path.display()))?;
    Ok(cfg)
}

/// The edited text and the configuration it parses to.
pub fn apply(text: &str, changes: &[Change]) -> Result<(String, Config), String> {
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("config.toml: {e}"))?;
    for (key, item) in changes {
        set(&mut doc, key, item.clone())?;
    }
    let out = doc.to_string();
    let cfg = Config::parse(&out)?;
    Ok((out, cfg))
}

fn set(doc: &mut DocumentMut, key: &str, item: Option<Item>) -> Result<(), String> {
    let parts: Vec<&str> = key.split('.').collect();
    let (last, tables) = parts.split_last().ok_or("empty key")?;
    let mut t: &mut Table = doc.as_table_mut();
    for p in tables {
        if !t.contains_key(p) {
            if item.is_none() {
                return Ok(());
            }
            t.insert(p, Item::Table(Table::new()));
        }
        t = t
            .get_mut(p)
            .and_then(Item::as_table_mut)
            .ok_or_else(|| format!("{key}: {p} is not a table"))?;
    }
    match item {
        Some(mut i) => match t.get_mut(last) {
            // Replace in place: the key keeps its comments above, the
            // value its comment on the same line.
            Some(old) => {
                if let (Some(o), Some(n)) = (old.as_value(), i.as_value_mut()) {
                    *n.decor_mut() = o.decor().clone();
                }
                *old = i;
            }
            None => {
                t.insert(last, i);
            }
        },
        None => {
            t.remove(last);
        }
    }
    Ok(())
}

/// Writes next to the file, then renames over it: a crash never leaves a
/// half-written configuration.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml")
    ));
    let mut f = std::fs::File::create(&tmp)?;
    // Keep the original's permissions (group-readable for the service).
    if let Ok(m) = std::fs::metadata(path) {
        let _ = f.set_permissions(m.permissions());
    }
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

pub fn str(v: &str) -> Option<Item> {
    Some(value(v))
}

pub fn int(v: i64) -> Option<Item> {
    Some(value(v))
}

pub fn bool(v: bool) -> Option<Item> {
    Some(value(v))
}

pub fn strs<S: AsRef<str>>(v: &[S]) -> Option<Item> {
    let mut a = toml_edit::Array::new();
    for s in v {
        a.push(s.as_ref());
    }
    Some(value(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "# bootyard configuration\ninterface = \"eth1\"   # the boot network\niso_dir = \"/srv/iso\"\n\n[dhcp]\n# proxy next to the router\nmode = \"proxy\"\n";

    #[test]
    fn keeps_comments_and_validates() {
        let (out, cfg) = apply(
            BASE,
            &[
                ("dhcp.mode", str("full")),
                ("dhcp.range", strs(&["10.0.0.100", "10.0.0.150"])),
                ("menu.timeout_secs", int(30)),
                ("interface", str("eth2")),
            ],
        )
        .unwrap();
        assert!(out.contains("# bootyard configuration"));
        assert!(out.contains("# proxy next to the router"));
        assert!(
            out.contains("interface = \"eth2\"   # the boot network"),
            "{out}"
        );
        assert!(out.contains("[menu]"));
        assert_eq!(cfg.menu.timeout_secs, 30);
        assert_eq!(cfg.interface, "eth2");

        // Invalid: full mode without a range.
        assert!(apply(BASE, &[("dhcp.mode", str("full"))]).is_err());
        // Removing a key brings the default back; removing a missing one is fine.
        let (out, cfg) = apply(&out, &[("menu.timeout_secs", None), ("ui.allow", None)]).unwrap();
        assert_eq!(cfg.menu.timeout_secs, 10);
        assert!(!out.contains("[ui]"));
    }

    #[test]
    fn file_unchanged_when_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, BASE).unwrap();
        assert!(update(&p, &[("http_port", int(0))]).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), BASE);
        let cfg = update(&p, &[("http_port", int(8080))]).unwrap();
        assert_eq!(cfg.http_port, 8080);
        assert!(
            std::fs::read_to_string(&p)
                .unwrap()
                .contains("http_port = 8080")
        );
    }
}
