use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use log::warn;

use crate::error::CacheError;

const CACHE_DIR_NAME: &str = env!("CARGO_PKG_NAME");

/// Resolve the user home directory, falling back to the platform lookup when
/// `HOME` is unset.
fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().filter(|path| path.is_absolute()))
}

/// Resolve the user-specific cache directory.
fn platform_cache_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home_dir().map(|home| home.join("Library/Caches"))
    } else {
        xdg_cache_home()
    }
}

fn xdg_cache_home() -> Option<PathBuf> {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home_dir().map(|home| home.join(".cache")))
}

fn cache_root() -> PathBuf {
    platform_cache_dir()
        .unwrap_or_else(env::temp_dir)
        .join(CACHE_DIR_NAME)
}

fn create_cache_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Write `bytes` to `tmp_path`, flush it, and atomically rename it onto `dest_path`.
fn write_atomic(tmp_path: &Path, dest_path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(tmp_path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp_path, dest_path)
}

/// A file Cache with an expire time, to store IP source file for a few days.
pub struct Cache {
    name: String,
    expire_time: Duration,
}

impl Cache {
    pub fn new(name: impl AsRef<str>, expire_time: Duration) -> Self {
        Self {
            name: name.as_ref().to_string(),
            expire_time,
        }
    }

    /// Get the path of the cache file
    fn get_path(&self) -> PathBuf {
        cache_root().join(&self.name)
    }

    /// Save file to cache atomically.
    pub fn save<'a>(&self, bytes: &'a [u8]) -> io::Result<&'a [u8]> {
        static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

        let path = self.get_path();
        let dir = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache path has no parent directory",
            )
        })?;
        create_cache_dir(dir)?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("cache");
        let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".{file_name}.{}.{counter}.tmp", std::process::id()));
        if let Err(e) = write_atomic(&tmp_path, &path, bytes) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        Ok(bytes)
    }

    /// Load file from cache, if the file not found or expired, return [`None`]
    pub fn load(&self) -> Result<Option<Vec<u8>>, CacheError> {
        let path = self.get_path();
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(None);
        }
        // A modification time in the future (clock skew) makes `elapsed` fail;
        // treat such entries as expired instead of keeping them forever.
        let fresh = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age < self.expire_time);
        if !fresh {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    pub fn save_str<'a>(&self, s: &'a str) -> Result<&'a str, CacheError> {
        self.save(s.as_bytes())?;
        Ok(s)
    }

    /// Remove the cache file; removing a missing file is a no-op.
    pub fn remove(&self) -> Result<(), CacheError> {
        match fs::remove_file(self.get_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Remove the cache file, logging a warning instead of reporting failure.
    pub(crate) fn discard(&self) {
        if let Err(err) = self.remove() {
            warn!("Failed to remove {} cache: {err}", self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cache(name: &str, expire_time: Duration) -> Cache {
        let cache = Cache::new(format!("{name}-{}", std::process::id()), expire_time);
        let _ = cache.remove();
        cache
    }

    #[test]
    fn test_cache_save_load_remove() {
        let cache = test_cache("test", Duration::from_secs(60));
        let path = cache.get_path();
        assert!(!path.exists());
        cache.save_str("test").unwrap();
        assert!(path.exists());
        assert_eq!(cache.load().unwrap().unwrap(), b"test");
        cache.remove().unwrap();
        assert!(cache.load().unwrap().is_none());
    }

    #[test]
    fn test_cache_save_overwrites() {
        let cache = test_cache("overwrite", Duration::from_secs(60));
        cache.save_str("first").unwrap();
        cache.save_str("second").unwrap();
        assert_eq!(cache.load().unwrap().unwrap(), b"second");
        cache.remove().unwrap();
    }

    #[test]
    fn test_cache_expired_entry_is_miss() {
        let cache = test_cache("expired", Duration::ZERO);
        cache.save_str("test").unwrap();
        assert!(cache.load().unwrap().is_none());
        cache.remove().unwrap();
    }

    #[test]
    fn test_remove_missing_file_is_ok() {
        let cache = test_cache("missing", Duration::from_secs(60));
        cache.remove().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_cache_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = env::temp_dir().join(format!("chnroutes-private-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        create_cache_dir(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_cache_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let cache = test_cache("private", Duration::from_secs(60));
        cache.save_str("test").unwrap();
        let mode = fs::metadata(cache.get_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        cache.remove().unwrap();
    }
}
