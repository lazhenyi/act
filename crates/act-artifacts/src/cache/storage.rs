//! On-disk cache blob storage.
//!
//! Blobs live at `<root>/<id % 0xff as two lowercase hex digits>/<id>`,
//! partial uploads are
//! staged at `<root>/tmp/<id>/<offset as sixteen lowercase hex digits>`, and
//! every access goes through the configured [`Store`] backend, which keeps
//! the local path inside its capability root and routes remote backends
//! through OpenDAL.

use std::path::PathBuf;

use bytes::Bytes;

use crate::error::CacheError;
use crate::storage::{BlobMeta, OpenBlob, StorageConfig, StorageError, Store};

/// Failure while committing a staged cache upload.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CommitError {
    /// Backend failure while assembling the blob.
    #[error("cache storage error: {0}")]
    Storage(#[from] StorageError),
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
    store: Store,
}

impl CacheStorage {
    /// Creates the storage backend if needed.
    pub(crate) fn new(root_dir: PathBuf, config: &StorageConfig) -> Result<Self, CacheError> {
        Ok(Self {
            store: Store::new(config, root_dir)?,
        })
    }

    /// Returns whether the committed blob for `id` exists.
    pub(crate) async fn exist(&self, id: u64) -> Result<bool, StorageError> {
        self.store.exists(&blob_key(id)).await
    }

    /// Writes one uploaded chunk at `offset`, truncating any earlier chunk
    /// staged at the same offset.
    pub(crate) async fn write(
        &self,
        id: u64,
        offset: i64,
        data: Bytes,
    ) -> Result<(), StorageError> {
        self.store.write(&temp_key(id, offset), data).await
    }

    /// Concatenates staged chunks in filename order and validates `size`.
    ///
    /// A negative `size` means the size is unknown (older `actions/cache`
    /// clients) and skips validation; staged chunks are removed whether or not
    /// the commit succeeds.
    pub(crate) async fn commit(&self, id: u64, size: i64) -> Result<i64, CommitError> {
        let result = self.commit_inner(id, size).await;
        let _ = self.store.delete(&temp_dir_key(id)).await;
        result
    }

    async fn commit_inner(&self, id: u64, size: i64) -> Result<i64, CommitError> {
        let prefix = temp_dir_key(id);
        let prefix_slash = format!("{prefix}/");
        let mut names: Vec<String> = self
            .store
            .list_keys(&prefix)
            .await?
            .into_iter()
            .filter_map(|key| {
                let rest = key.strip_prefix(&prefix_slash)?;
                (!rest.contains('/')).then(|| rest.to_owned())
            })
            .collect();
        names.sort();
        let parts: Vec<String> = names
            .into_iter()
            .map(|name| format!("{prefix}/{name}"))
            .collect();
        let written = self.store.compose(&blob_key(id), &parts).await?;
        let written = i64::try_from(written).unwrap_or(i64::MAX);
        if size >= 0 && written != size {
            let _ = self.store.delete(&blob_key(id)).await;
            return Err(CommitError::Broken {
                written,
                expected: size,
            });
        }
        Ok(written)
    }

    /// Returns metadata for the committed blob when it exists.
    pub(crate) async fn stat(&self, id: u64) -> Result<Option<BlobMeta>, StorageError> {
        self.store.stat(&blob_key(id)).await
    }

    /// Opens the committed blob for `id` for streaming.
    pub(crate) async fn open_blob(&self, id: u64) -> Result<Option<OpenBlob>, StorageError> {
        self.store.read(&blob_key(id)).await
    }

    /// Reads an inclusive byte range of the committed blob.
    pub(crate) async fn read_range(
        &self,
        id: u64,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<Bytes>, StorageError> {
        self.store
            .read_range(&blob_key(id), start, end_inclusive)
            .await
    }

    /// Signs a direct download URL for the committed blob.
    pub(crate) async fn presign_get(
        &self,
        id: u64,
        expire: std::time::Duration,
    ) -> Result<Option<String>, StorageError> {
        self.store.presign_get(&blob_key(id), expire).await
    }

    /// Reports whether the backend advertises presigned read URLs.
    pub(crate) fn presign_read(&self) -> bool {
        self.store.presign_read()
    }

    /// Reports whether upload chunks can be staged and composed directly in the
    /// remote backend without local staging.
    pub(crate) fn backend_mediated_upload(&self) -> bool {
        self.store.backend_mediated_upload()
    }

    /// Removes the committed blob and any staged chunks for `id`.
    pub(crate) async fn remove(&self, id: u64) {
        let _ = self.store.delete(&blob_key(id)).await;
        let _ = self.store.delete(&temp_dir_key(id)).await;
    }

    /// Lists every stored key relative to the cache blob root.
    pub(crate) async fn list_keys(&self) -> Result<Vec<String>, StorageError> {
        self.store.list_keys("").await
    }

    /// Removes one key (or prefix) from the backend.
    pub(crate) async fn delete_key(&self, key: &str) {
        let _ = self.store.delete(key).await;
    }
}

pub(crate) fn blob_key(id: u64) -> String {
    format!("{:02x}/{}", id % 0xff, id)
}

fn temp_dir_key(id: u64) -> String {
    format!("tmp/{id}")
}

fn temp_key(id: u64, offset: i64) -> String {
    format!("{}/{:016x}", temp_dir_key(id), offset)
}

/// Parses a stored blob key back to its cache id.
pub(crate) fn blob_key_id(key: &str) -> Option<u64> {
    let mut parts = key.split('/');
    let dir = parts.next()?;
    let file = parts.next()?;
    if parts.next().is_some() || dir.len() != 2 || !dir.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    file.parse::<u64>().ok()
}

/// Parses a staged chunk key back to its cache id.
pub(crate) fn temp_key_id(key: &str) -> Option<u64> {
    let mut parts = key.split('/');
    if parts.next()? != "tmp" {
        return None;
    }
    parts.next()?.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[cfg(windows)]
    fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_dir(original, link)
    }

    #[cfg(not(windows))]
    fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    #[tokio::test]
    async fn presign_get_uses_blob_key_layout_and_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut options = std::collections::BTreeMap::new();
        for (key, value) in [
            ("bucket", "demo"),
            ("region", "us-east-1"),
            ("endpoint", "http://127.0.0.1:9000"),
            ("access_key_id", "access"),
            ("secret_access_key", "secret"),
        ] {
            options.insert(key.to_owned(), value.to_owned());
        }
        let config = StorageConfig {
            backend: crate::storage::StorageBackend::S3,
            prefix: "act/cache".to_owned(),
            mode: crate::storage::TransferMode::Direct,
            options,
        };
        let storage = CacheStorage::new(dir.path().join("cache"), &config).expect("s3 storage");
        assert!(storage.presign_read());
        assert!(storage.backend_mediated_upload());
        let url = storage
            .presign_get(7, std::time::Duration::from_secs(600))
            .await
            .expect("presign")
            .expect("presigned url");
        assert!(url.contains("X-Amz-Signature"), "{url}");
        assert!(url.contains("/demo/act/cache/07/7?"), "{url}");
        assert!(url.contains("X-Amz-Expires=600"), "{url}");
        let local =
            CacheStorage::new(dir.path().join("local"), &StorageConfig::default()).expect("local");
        assert!(!local.presign_read());
        assert!(!local.backend_mediated_upload());
        assert!(
            local
                .presign_get(7, std::time::Duration::from_secs(60))
                .await
                .expect("local presign")
                .is_none()
        );
    }

    #[tokio::test]
    async fn storage_round_trip_and_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let storage =
            CacheStorage::new(root_dir.clone(), &StorageConfig::default()).expect("storage");
        storage
            .write(3, 0, Bytes::from_static(b"hello "))
            .await
            .expect("write 0");
        storage
            .write(3, 6, Bytes::from_static(b"world"))
            .await
            .expect("write 6");
        assert_eq!(storage.commit(3, 11).await.expect("commit"), 11);
        assert!(storage.exist(3).await.expect("exist"));
        // Blob filename: <id % 0xff as 2 hex>/<id>.
        let blob = root_dir.join("03").join("3");
        assert_eq!(std::fs::read(&blob).expect("blob"), b"hello world");
        assert!(!root_dir.join("tmp").join("3").exists());
        let metadata = storage.stat(3).await.expect("stat").expect("metadata");
        assert_eq!(metadata.len, 11);
        let opened = storage.open_blob(3).await.expect("open").expect("blob");
        let body = axum::body::to_bytes(opened.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(body.as_ref(), b"hello world");
        storage.remove(3).await;
        assert!(!storage.exist(3).await.expect("exist after remove"));
    }

    #[tokio::test]
    async fn commit_checks_size_and_removes_broken_blob() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let storage =
            CacheStorage::new(root_dir.clone(), &StorageConfig::default()).expect("storage");
        storage
            .write(5, 0, Bytes::from_static(b"abc"))
            .await
            .expect("write");
        match storage.commit(5, 5).await {
            Err(CommitError::Broken { written, expected }) => {
                assert_eq!(written, 3);
                assert_eq!(expected, 5);
            }
            other => panic!("expected broken commit, got {other:?}"),
        }
        assert!(!storage.exist(5).await.expect("exist"));
        assert!(!root_dir.join("tmp").join("5").exists());
        // Negative size means unknown and skips validation.
        storage
            .write(6, 0, Bytes::from_static(b"abc"))
            .await
            .expect("write");
        assert_eq!(storage.commit(6, -1).await.expect("commit"), 3);
        assert!(storage.exist(6).await.expect("exist"));
    }

    #[tokio::test]
    async fn storage_does_not_follow_symlinks_out_of_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root_dir = dir.path().join("cache");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("7"), "secret").expect("secret");
        let storage =
            CacheStorage::new(root_dir.clone(), &StorageConfig::default()).expect("storage");
        std::fs::create_dir_all(root_dir.join("tmp")).expect("tmp");
        if symlink_dir(&outside, &root_dir.join("07")).is_err() {
            return;
        }
        if symlink_dir(&outside, &root_dir.join("tmp").join("8")).is_err() {
            return;
        }
        let exist = storage.exist(7).await;
        assert!(exist.is_err() || !exist.expect("exist"), "exist must fail");
        let served = storage.open_blob(7).await;
        assert!(
            matches!(served, Ok(None) | Err(_)),
            "must not open outside file"
        );
        assert!(
            storage
                .write(8, 0, Bytes::from_static(b"evil"))
                .await
                .is_err()
        );
        assert!(!outside.join("0000000000000000").exists());
        storage.remove(7).await;
    }
}
