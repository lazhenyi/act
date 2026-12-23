//! On-disk cache blob storage.
//!
//! Mirrors `pkg/artifactcache/storage.go` @9ae6f10: blobs live at
//! `<root>/<id % 0xff as two lowercase hex digits>/<id>`, partial uploads are
//! staged at `<root>/tmp/<id>/<offset as sixteen lowercase hex digits>`, and
//! every access goes through a capability root so a symlink placed in the
//! cache directory cannot redirect a read or write outside it.

use std::io;
use std::path::{Path, PathBuf};

use cap_std::fs::{File, Metadata};

use crate::fsroot::RootedDir;

/// Failure while committing a staged cache upload.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CommitError {
    /// Filesystem failure while assembling the blob.
    #[error("cache storage I/O error: {0}")]
    Io(#[from] io::Error),
    /// The assembled size did not match the reserved size.
    #[error("broken file: {written} != {expected}")]
    Broken {
        /// Number of bytes written from staged parts.
        written: i64,
        /// Expected size recorded at reservation time.
        expected: i64,
    },
}

/// Blob store rooted below a cache directory.
#[derive(Debug, Clone)]
pub(crate) struct CacheStorage {
    root: RootedDir,
}

impl CacheStorage {
    /// Creates the storage directory if needed.
    pub(crate) fn new(root_dir: PathBuf) -> io::Result<Self> {
        Ok(Self {
            root: RootedDir::new(root_dir)?,
        })
    }

    /// Returns whether the committed blob for `id` exists.
    ///
    /// # Errors
    ///
    /// Returns an error when metadata cannot be read, including when a path
    /// component is a symlink escaping the cache root.
    pub(crate) fn exist(&self, id: u64) -> io::Result<bool> {
        match self.root.symlink_metadata(&filename(id)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Writes one uploaded chunk at `offset`, truncating any earlier chunk
    /// staged at the same offset.
    pub(crate) fn write(&self, id: u64, offset: i64, data: &[u8]) -> io::Result<()> {
        let path = temp_name(id, offset);
        let mut file = self.root.open_writable(&path)?;
        use std::io::Write as _;
        file.write_all(data)?;
        file.flush()
    }

    /// Concatenates staged chunks in filename order and validates `size`.
    ///
    /// Mirrors `Storage.Commit` (`pkg/artifactcache/storage.go:70-119
    /// @9ae6f10`): a negative `size` means the size is unknown (old
    /// `actions/cache` clients) and skips validation; staged chunks are
    /// removed whether or not the commit succeeds.
    pub(crate) fn commit(&self, id: u64, size: i64) -> Result<i64, CommitError> {
        let result = self.commit_inner(id, size);
        let _ = self.root.remove_dir_all(&temp_dir(id));
        result
    }

    fn commit_inner(&self, id: u64, size: i64) -> Result<i64, CommitError> {
        let temp_names = self.root.read_dir_regular_files(&temp_dir(id))?;
        let target = filename(id);
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            self.root.create_dir_all(parent)?;
        }
        let written = {
            let mut file = self.root.open_writable(&target)?;
            let mut written: i64 = 0;
            for name in temp_names {
                let part_path = temp_dir(id).join(name);
                let mut part = self.root.open_read(&part_path)?;
                let copied = std::io::copy(&mut part, &mut file)?;
                written = written.saturating_add(i64::try_from(copied).unwrap_or(i64::MAX));
            }
            use std::io::Write as _;
            let _ = file.flush();
            written
        };
        if size >= 0 && written != size {
            let _ = self.root.remove_file(&target);
            return Err(CommitError::Broken {
                written,
                expected: size,
            });
        }
        Ok(written)
    }

    /// Opens the committed blob for `id` when it is a regular file.
    pub(crate) fn open_regular(&self, id: u64) -> io::Result<Option<(File, Metadata)>> {
        let path = filename(id);
        match self.root.open_read_with_metadata(&path) {
            Ok((file, metadata)) => {
                if metadata.is_file() {
                    Ok(Some((file, metadata)))
                } else {
                    Ok(None)
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Removes the committed blob and any staged chunks for `id`.
    pub(crate) fn remove(&self, id: u64) {
        let _ = self.root.remove_file(&filename(id));
        let _ = self.root.remove_dir_all(&temp_dir(id));
    }
}

fn filename(id: u64) -> PathBuf {
    PathBuf::from(format!("{:02x}", id % 0xff)).join(id.to_string())
}

fn temp_dir(id: u64) -> PathBuf {
    Path::new("tmp").join(id.to_string())
}

fn temp_name(id: u64, offset: i64) -> PathBuf {
    temp_dir(id).join(format!("{offset:016x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(original, link)
        }
        #[cfg(not(windows))]
        {
            std::os::unix::fs::symlink(original, link)
        }
    }

    #[test]
    fn storage_round_trip_and_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let storage = CacheStorage::new(root_dir.clone()).expect("storage");
        storage.write(3, 0, b"hello ").expect("write 0");
        storage.write(3, 6, b"world").expect("write 6");
        assert_eq!(storage.commit(3, 11).expect("commit"), 11);
        assert!(storage.exist(3).expect("exist"));
        // Mirrors filename: <id % 0xff as 2 hex>/<id>.
        let blob = root_dir.join("03").join("3");
        assert_eq!(std::fs::read(&blob).expect("blob"), b"hello world");
        assert!(!root_dir.join("tmp").join("3").exists());
        let (mut file, metadata) = storage.open_regular(3).expect("open").expect("regular");
        assert_eq!(metadata.len(), 11);
        let mut content = Vec::new();
        file.read_to_end(&mut content).expect("read");
        assert_eq!(content, b"hello world");
        storage.remove(3);
        assert!(!storage.exist(3).expect("exist after remove"));
    }

    #[test]
    fn commit_checks_size_and_removes_broken_blob() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let storage = CacheStorage::new(root_dir.clone()).expect("storage");
        storage.write(5, 0, b"abc").expect("write");
        match storage.commit(5, 5) {
            Err(CommitError::Broken { written, expected }) => {
                assert_eq!(written, 3);
                assert_eq!(expected, 5);
            }
            other => panic!("expected broken commit, got {other:?}"),
        }
        assert!(!storage.exist(5).expect("exist"));
        assert!(!root_dir.join("tmp").join("5").exists());
        // Negative size means unknown and skips validation.
        storage.write(6, 0, b"abc").expect("write");
        assert_eq!(storage.commit(6, -1).expect("commit"), 3);
        assert!(storage.exist(6).expect("exist"));
    }

    #[test]
    fn storage_does_not_follow_symlinks_out_of_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("7"), "secret").expect("secret");
        let storage = CacheStorage::new(root_dir.clone()).expect("storage");
        std::fs::create_dir_all(root_dir.join("tmp")).expect("tmp");
        if symlink_dir(&outside, &root_dir.join("07")).is_err() {
            return;
        }
        if symlink_dir(&outside, &root_dir.join("tmp").join("8")).is_err() {
            return;
        }
        let exist = storage.exist(7);
        assert!(exist.is_err() || !exist.expect("exist"), "exist must fail");
        let served = storage.open_regular(7);
        assert!(
            matches!(served, Ok(None) | Err(_)),
            "must not open outside file"
        );
        assert!(storage.write(8, 0, b"evil").is_err());
        assert!(!outside.join("0000000000000000").exists());
        storage.remove(7);
        assert!(outside.join("7").exists());
    }
}
