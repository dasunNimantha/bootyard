//! The ISO library: what's in `iso_dir` right now, with each image's
//! analysis cached until the file changes.
//!
//! The folder is listed again on every menu request, so images added or
//! removed show up on the next boot with nothing to reload. Analysis (a few
//! ms per image) is cached by size, modification time and inode; a
//! background pass every few seconds analyses new files ahead of time.
//! Polling rather than inotify, because ISO folders are often network
//! shares, where inotify sees nothing.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::catalog::{self, Image};
use crate::iso::{self, Analysis};
use crate::viso::VirtualImage;

/// A file that changed this recently may still be being copied.
const SETTLE: Duration = Duration::from_secs(10);
pub const REFRESH: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    size: u64,
    mtime_ns: i128,
    ino: u64,
}

#[derive(Clone)]
pub enum Status {
    Ready(Arc<Ready>),
    /// Still changing (being copied); try again in a moment.
    Copying,
    Failed(String),
}

pub struct Ready {
    pub analysis: Analysis,
    pub image: Arc<VirtualImage>,
    /// The ISO, opened once and shared by all HTTP requests: a new open per
    /// request would reset the kernel's readahead every time.
    file: std::sync::OnceLock<Arc<std::fs::File>>,
}

impl Ready {
    pub fn new(analysis: Analysis, image: Arc<VirtualImage>) -> Self {
        Ready {
            analysis,
            image,
            file: std::sync::OnceLock::new(),
        }
    }

    /// The opened ISO at `path` (opened on first use).
    pub fn file(&self, path: &std::path::Path) -> std::io::Result<Arc<std::fs::File>> {
        if let Some(f) = self.file.get() {
            return Ok(f.clone());
        }
        let f = Arc::new(open_sequential(path)?);
        Ok(self.file.get_or_init(|| f).clone())
    }
}

/// Opens an image for mostly sequential reading (larger kernel readahead).
pub fn open_sequential(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let f = std::fs::File::open(path)?;
    let _ = nix::fcntl::posix_fadvise(
        &f,
        0,
        0,
        nix::fcntl::PosixFadviseAdvice::POSIX_FADV_SEQUENTIAL,
    );
    Ok(f)
}

pub struct Item {
    pub image: Image,
    pub status: Status,
}

/// Builds the cpio appended to a Linux image's initrds, given the image's
/// path relative to the library.
pub type Hook = Arc<dyn Fn(&str, &Analysis) -> Vec<u8> + Send + Sync>;

pub struct Library {
    root: PathBuf,
    scanned: Mutex<Option<(std::time::Instant, Arc<Vec<Image>>)>>,
    /// The cpio appended to every Linux initrd (the boot hook).
    hook: Hook,
    cache: Mutex<HashMap<String, (Stamp, Status)>>,
}

fn stamp(path: &std::path::Path) -> Option<(Stamp, SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m.modified().ok()?;
    let mtime_ns = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
    Some((
        Stamp {
            size: m.len(),
            mtime_ns,
            ino: m.ino(),
        },
        mtime,
    ))
}

impl Library {
    pub fn new(root: PathBuf, hook: Hook) -> Self {
        Library {
            root,
            scanned: Mutex::new(None),
            hook,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Stamp, Status)>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn listing(&self) -> Arc<Vec<Image>> {
        let mut g = self.scanned.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, v)) = g.as_ref()
            && at.elapsed() < Duration::from_secs(2)
        {
            return v.clone();
        }
        let v = Arc::new(catalog::scan(&self.root));
        *g = Some((std::time::Instant::now(), v.clone()));
        v
    }

    /// The images now, analysing any that are new or changed (blocking:
    /// call from a blocking context).
    pub fn items(&self) -> Vec<Item> {
        let images = catalog::scan(&self.root);
        let mut out = Vec::with_capacity(images.len());
        for img in images {
            let status = self.status(&img);
            out.push(Item { image: img, status });
        }
        // Forget removed files.
        let keep: Vec<String> = out.iter().map(|i| i.image.rel.clone()).collect();
        self.lock().retain(|k, _| keep.contains(k));
        out
    }

    /// One image's status (blocking).
    pub fn status(&self, img: &Image) -> Status {
        let path = self.root.join(&img.rel);
        let Some((st, mtime)) = stamp(&path) else {
            return Status::Failed("gone".into());
        };
        if let Some((s, status)) = self.lock().get(&img.rel)
            && *s == st
        {
            return status.clone();
        }
        let recent = SystemTime::now()
            .duration_since(mtime)
            .is_ok_and(|age| age < SETTLE);
        if recent {
            return Status::Copying;
        }
        // A panic in the ISO parsers (a crafted image) marks this image
        // failed instead of taking every boot service down.
        let analysed = std::panic::catch_unwind(|| iso::analyze(&path))
            .unwrap_or_else(|_| Err("the ISO could not be read (parser error)".into()));
        let status = match analysed {
            Ok(a) => {
                let extra = if a.kind == iso::Kind::Linux {
                    (self.hook)(&img.rel, &a)
                } else {
                    Vec::new()
                };
                let image = iso::boot_image(st.size, &a, &extra);
                tracing::info!(image = %img.rel, "{}", a.summary());
                Status::Ready(Arc::new(Ready::new(a, Arc::new(image))))
            }
            Err(e) => {
                tracing::warn!(image = %img.rel, "can't use: {e}");
                Status::Failed(e)
            }
        };
        // A file that changed during analysis is analysed again next time.
        if stamp(&path).map(|(s, _)| s) == Some(st) {
            self.lock().insert(img.rel.clone(), (st, status.clone()));
        }
        status
    }

    /// The ready image at `rel`, if any.
    pub fn ready(&self, rel: &str) -> Option<(PathBuf, Arc<Ready>)> {
        // sanboot reads thousands of ranges: reuse a listing up to 2 s old.
        let images = self.listing();
        let img = catalog::find(&images, rel)?;
        match self.status(img) {
            Status::Ready(r) => Some((self.root.join(&img.rel), r)),
            _ => None,
        }
    }
}

/// Analyses new images in the background.
pub async fn refresh_loop(lib: impl Fn() -> Arc<Library>) {
    loop {
        let l = lib();
        let _ = tokio::task::spawn_blocking(move || l.items()).await;
        tokio::time::sleep(REFRESH).await;
    }
}

/// An empty cpio archive: one more archive for the kernel, unpacking
/// nothing.
pub fn empty_cpio() -> Vec<u8> {
    crate::cpio::Newc::new().finish()
}

impl crate::nbd::Exports for Library {
    fn get(&self, name: &str) -> Option<crate::nbd::Export> {
        let (file, ready) = self.ready(name)?;
        Some(crate::nbd::Export {
            file,
            image: ready.image.clone(),
        })
    }

    fn names(&self) -> Vec<String> {
        self.items()
            .into_iter()
            .filter(|i| matches!(i.status, Status::Ready(_)))
            .map(|i| i.image.rel)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_files_settle_then_get_analysed_and_changes_are_seen() {
        let d = tempfile::tempdir().unwrap();
        let iso = crate::iso::tests::make_iso(d.path());
        let lib = Library::new(
            d.path().to_path_buf(),
            Arc::new(|_: &str, _: &Analysis| empty_cpio()),
        );
        // Just written: still settling.
        let items = lib.items();
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0].status, Status::Copying));
        // Pretend it was written a minute ago.
        let old = SystemTime::now() - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&iso)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let items = lib.items();
        let Status::Ready(r) = &items[0].status else {
            panic!("not ready")
        };
        assert_eq!(r.analysis.kind, crate::iso::Kind::Linux);
        // The image grew by the appended initrd extent.
        assert!(r.image.len() > std::fs::metadata(&iso).unwrap().len());
        // A non-ISO dropped in is reported, not fatal.
        let bad = d.path().join("broken.iso");
        std::fs::write(&bad, vec![0u8; 50_000]).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&bad)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let items = lib.items();
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|i| matches!(i.status, Status::Failed(_))));
        // Removing it removes it.
        std::fs::remove_file(&bad).unwrap();
        assert_eq!(lib.items().len(), 1);
        assert!(lib.ready("test.iso").is_some());
        assert!(lib.ready("broken.iso").is_none());
    }
}
