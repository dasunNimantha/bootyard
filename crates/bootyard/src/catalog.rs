//! The ISO images under `iso_dir`, with their folder structure.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Path relative to iso_dir, with `/` separators.
    pub rel: String,
    pub size: u64,
}

impl Image {
    pub fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or(&self.rel)
    }

    /// The folder part ("" for the top level).
    pub fn folder(&self) -> &str {
        self.rel.rsplit_once('/').map_or("", |(d, _)| d)
    }
}

const MAX_DEPTH: usize = 4;

/// Scans for `*.iso` files (case-insensitive), skipping hidden entries.
/// Symlinks are followed only if they stay inside `root`.
pub fn scan(root: &Path) -> Vec<Image> {
    let mut out = Vec::new();
    let Ok(canon_root) = root.canonicalize() else {
        return out;
    };
    walk(&canon_root, &canon_root, 0, &mut out);
    out.sort_by_key(|a| a.rel.to_lowercase());
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<Image>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !safe_name(name) {
            if !name.starts_with('.') {
                tracing::warn!(name = ?name, dir = %dir.display(), "skipping a name with control characters or a backslash");
            }
            continue;
        }
        let Ok(path) = e.path().canonicalize() else {
            continue;
        };
        if !path.starts_with(root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if depth < MAX_DEPTH {
                walk(root, &e.path(), depth + 1, out);
            }
        } else if meta.is_file() && name.to_ascii_lowercase().ends_with(".iso") {
            let Ok(rel) = e.path().strip_prefix(root).map(PathBuf::from) else {
                continue;
            };
            let Some(rel) = rel.to_str() else { continue };
            out.push(Image {
                rel: rel.replace('\\', "/"),
                size: meta.len(),
            });
        }
    }
}

/// Names bootyard serves: not hidden, and nothing that could break out of a
/// generated script or settings file (control characters such as line
/// breaks) or of the folder (a backslash, which some clients read as a
/// separator).
pub fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.chars().any(|c| c.is_control() || c == '\\')
}

/// Finds an image by its relative path (the only way HTTP paths map to files,
/// so nothing outside the catalog can be read).
pub fn find<'a>(images: &'a [Image], rel: &str) -> Option<&'a Image> {
    images.iter().find(|i| i.rel == rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_folders_and_skips_others() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        std::fs::write(p.join("b.iso"), b"12").unwrap();
        std::fs::create_dir_all(p.join("Linux/Ubuntu")).unwrap();
        std::fs::write(p.join("Linux/Ubuntu/a.ISO"), b"1234").unwrap();
        std::fs::write(p.join("notes.txt"), b"x").unwrap();
        std::fs::write(p.join(".hidden.iso"), b"x").unwrap();
        // Names that could inject lines or escape the folder are skipped.
        std::fs::write(p.join("w\nserver=10.0.0.66\n.iso"), b"x").unwrap();
        std::fs::create_dir_all(p.join("a\\..\\..\\x")).unwrap();
        std::fs::write(p.join("a\\..\\..\\x/t.iso"), b"x").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("x.iso"), b"x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("x.iso"), p.join("link.iso")).unwrap();
        let v = scan(p);
        let rels: Vec<&str> = v.iter().map(|i| i.rel.as_str()).collect();
        assert_eq!(rels, ["b.iso", "Linux/Ubuntu/a.ISO"]);
        assert_eq!(v[1].folder(), "Linux/Ubuntu");
        assert_eq!(v[1].name(), "a.ISO");
        assert_eq!(v[1].size, 4);
        assert!(find(&v, "../etc/passwd").is_none());
    }
}
