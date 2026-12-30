use crate::photos::Pixels;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

impl FileStamp {
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
        })
    }
}

struct Entry {
    stamp: FileStamp,
    pixels: Arc<Pixels>,
    last_use: u64,
}

pub struct ImageCache {
    entries: HashMap<PathBuf, Entry>,
    bytes: usize,
    budget: usize,
    clock: u64,
}

impl ImageCache {
    pub fn new(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            budget,
            clock: 0,
        }
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn remove(&mut self, path: &Path) {
        if let Some(entry) = self.entries.remove(path) {
            self.bytes = self.bytes.saturating_sub(entry.pixels.data.len());
        }
    }

    // The caller reads file metadata before taking the cache lock. Only memory
    // lookups and eviction happen here.
    pub fn get(&mut self, path: &Path, stamp: Option<&FileStamp>) -> Option<Arc<Pixels>> {
        let Some(stamp) = stamp else {
            self.remove(path);
            return None;
        };
        let fresh = self
            .entries
            .get(path)
            .is_some_and(|entry| entry.stamp == *stamp);
        if !fresh {
            self.remove(path);
            return None;
        }
        self.clock += 1;
        let entry = self.entries.get_mut(path)?;
        entry.last_use = self.clock;
        Some(entry.pixels.clone())
    }

    pub fn insert(&mut self, path: PathBuf, stamp: FileStamp, pixels: Arc<Pixels>) -> bool {
        let bytes = pixels.data.len();
        if bytes > self.budget {
            return false;
        }
        self.remove(&path);
        while self.bytes + bytes > self.budget {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(path, _)| path.clone())
            else {
                break;
            };
            self.remove(&oldest);
        }
        self.clock += 1;
        self.entries.insert(
            path,
            Entry {
                stamp,
                pixels,
                last_use: self.clock,
            },
        );
        self.bytes += bytes;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        time::{Duration, UNIX_EPOCH},
    };

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "neolinks-cache-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stamp(path: &Path) -> FileStamp {
        FileStamp::of(path).unwrap()
    }

    fn lookup(cache: &mut ImageCache, path: &Path) -> Option<Arc<Pixels>> {
        let stamp = FileStamp::of(path).ok();
        cache.get(path, stamp.as_ref())
    }

    fn pixels(bytes: usize) -> Arc<Pixels> {
        Arc::new(Pixels {
            w: 1,
            h: 1,
            data: vec![0; bytes],
        })
    }

    fn set_modified(path: &Path, seconds: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn evicts_least_recently_used_within_byte_budget() {
        let dir = temp("budget");
        let paths = ["a", "b", "c"].map(|name| {
            let path = dir.join(name);
            fs::write(&path, b"x").unwrap();
            path
        });
        let mut cache = ImageCache::new(8);
        assert!(cache.insert(paths[0].clone(), stamp(&paths[0]), pixels(4)));
        assert!(cache.insert(paths[1].clone(), stamp(&paths[1]), pixels(4)));
        assert_eq!(cache.bytes(), 8);
        assert!(lookup(&mut cache, &paths[0]).is_some());
        assert!(cache.insert(paths[2].clone(), stamp(&paths[2]), pixels(4)));
        assert_eq!(cache.bytes(), 8);
        assert!(lookup(&mut cache, &paths[0]).is_some());
        assert!(lookup(&mut cache, &paths[1]).is_none());
        assert!(lookup(&mut cache, &paths[2]).is_some());
        assert!(!cache.insert(paths[1].clone(), stamp(&paths[1]), pixels(9)));
        assert!(lookup(&mut cache, &paths[1]).is_none());
        assert!(lookup(&mut cache, &paths[0]).is_some());
        assert_eq!(cache.bytes(), 8);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalidates_when_file_changes_or_disappears() {
        let dir = temp("invalidate");
        let path = dir.join("photo.jpg");
        let other = dir.join("other.jpg");
        fs::write(&path, b"one").unwrap();
        fs::write(&other, b"same").unwrap();
        set_modified(&path, 1_600_000_000);
        let mut cache = ImageCache::new(64);
        assert!(cache.insert(path.clone(), stamp(&path), pixels(4)));
        assert!(cache.insert(other.clone(), stamp(&other), pixels(4)));
        assert_eq!(cache.bytes(), 8);

        // Same length, newer modification time.
        {
            let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.write_all(b"two").unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                .unwrap();
        }
        assert!(lookup(&mut cache, &path).is_none());
        assert_eq!(cache.bytes(), 4);

        // Different length.
        assert!(cache.insert(path.clone(), stamp(&path), pixels(4)));
        fs::write(&path, b"longer content").unwrap();
        assert!(lookup(&mut cache, &path).is_none());
        assert_eq!(cache.bytes(), 4);

        // Removed file.
        assert!(cache.insert(path.clone(), stamp(&path), pixels(4)));
        fs::remove_file(&other).unwrap();
        assert!(lookup(&mut cache, &other).is_none());
        assert!(cache.get(&path, None).is_none());
        assert_eq!(cache.bytes(), 0);
        let _ = fs::remove_dir_all(dir);
    }
}
