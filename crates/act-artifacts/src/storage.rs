//! Storage backends shared by the artifact and cache services.
//!
//! The local backend keeps the capability-rooted filesystem layout the servers
//! used before remote storage existed. Remote backends route every object
//! operation through Apache OpenDAL and expose presigned URLs when the service
//! supports them. Transfer mode policy decides whether jobs talk to the
//! backend directly or through the in-process gateway.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use bytes::Bytes;
use futures_util::Stream;
use opendal::{EntryMode, Operator, services};

use crate::fsroot::{RootedDir, has_path_traversal};

/// Failure while building or using a storage backend.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The backend configuration is missing required values or is invalid.
    #[error("storage configuration error: {0}")]
    Config(String),
    /// A local filesystem operation failed.
    #[error("storage I/O error: {0}")]
    Io(#[from] io::Error),
    /// The remote backend operation failed.
    #[error("remote storage error: {0}")]
    Remote(String),
}

impl From<opendal::Error> for StorageError {
    fn from(error: opendal::Error) -> Self {
        if error.kind() == opendal::ErrorKind::NotFound {
            return Self::Remote("not found".to_owned());
        }
        Self::Remote(error.to_string())
    }
}

/// Supported storage backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorageBackend {
    /// Local directory, including network filesystems mounted to a path.
    #[default]
    Local,
    /// S3-compatible object storage (AWS S3, MinIO, R2, Ceph RGW, ...).
    S3,
    /// Alibaba Cloud OSS native API.
    Oss,
    /// Azure Blob Storage.
    Azblob,
    /// Google Cloud Storage.
    Gcs,
    /// WebDAV server.
    Webdav,
}

impl StorageBackend {
    /// Returns the lowercase backend name used in configuration.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::S3 => "s3",
            Self::Oss => "oss",
            Self::Azblob => "azblob",
            Self::Gcs => "gcs",
            Self::Webdav => "webdav",
        }
    }

    /// Reports whether the backend can presign read URLs.
    #[must_use]
    pub fn supports_presign(self) -> bool {
        matches!(self, Self::S3 | Self::Oss | Self::Azblob | Self::Gcs)
    }

    /// Reports whether uploads can use a presigned URL directly for the Azure
    /// block-blob protocol used by `actions/upload-artifact` v4.
    #[must_use]
    pub fn supports_direct_v4_upload(self) -> bool {
        matches!(self, Self::Azblob)
    }
}

impl FromStr for StorageBackend {
    type Err = StorageError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "local" | "fs" => Ok(Self::Local),
            "s3" | "minio" | "r2" => Ok(Self::S3),
            "oss" => Ok(Self::Oss),
            "azblob" | "azure" => Ok(Self::Azblob),
            "gcs" => Ok(Self::Gcs),
            "webdav" => Ok(Self::Webdav),
            other => Err(StorageError::Config(format!(
                "unsupported storage backend {other:?}"
            ))),
        }
    }
}

impl fmt::Display for StorageBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Policy for choosing direct presigned transfers or the act gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferMode {
    /// Use direct presigned URLs when both the backend and the client protocol
    /// support them, otherwise relay through the act server.
    #[default]
    Auto,
    /// Require strict direct transfers; startup fails when an enabled route
    /// cannot be served directly by the backend.
    Direct,
    /// Always relay bytes through the act server.
    Gateway,
}

impl TransferMode {
    /// Returns the lowercase mode name used in configuration and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::Gateway => "gateway",
        }
    }
}

impl FromStr for TransferMode {
    type Err = StorageError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "direct" => Ok(Self::Direct),
            "gateway" | "proxy" => Ok(Self::Gateway),
            other => Err(StorageError::Config(format!(
                "unsupported storage transfer mode {other:?}"
            ))),
        }
    }
}

/// Storage selection and backend-specific options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageConfig {
    /// Selected backend; defaults to local storage.
    pub backend: StorageBackend,
    /// Key prefix applied to every object stored by this service.
    pub prefix: String,
    /// Direct-link or gateway policy.
    pub mode: TransferMode,
    /// Backend-specific options such as bucket, endpoint, and credentials.
    pub options: BTreeMap<String, String>,
}

impl StorageConfig {
    /// Returns whether direct presigned downloads may be issued.
    #[must_use]
    pub fn direct_read(&self) -> bool {
        self.mode != TransferMode::Gateway && self.backend.supports_presign()
    }

    /// Returns whether artifact v4 uploads can use presigned URLs directly.
    #[must_use]
    pub fn direct_v4_upload(&self) -> bool {
        self.mode != TransferMode::Gateway && self.backend.supports_direct_v4_upload()
    }
}

/// Metadata for one stored object.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BlobMeta {
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
}

/// An opened object ready to stream into an HTTP response.
pub(crate) enum OpenBlob {
    Local(cap_std::fs::File),
    Remote(Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>),
}

impl OpenBlob {
    pub(crate) fn into_body(self) -> Body {
        match self {
            Self::Local(file) => {
                let std_file = file.into_std();
                let tokio_file = tokio::fs::File::from_std(std_file);
                Body::from_stream(tokio_util::io::ReaderStream::new(tokio_file))
            }
            Self::Remote(stream) => Body::from_stream(stream),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Store {
    inner: Arc<StoreInner>,
}

#[derive(Debug)]
struct StoreInner {
    kind: StoreKind,
    prefix: String,
    presign_read: bool,
    presign_write: bool,
    backend_mediated_upload: bool,
}

enum StoreKind {
    Local { root: RootedDir },
    Remote { operator: Operator },
}

impl fmt::Debug for StoreKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local { .. } => formatter.write_str("Local"),
            Self::Remote { .. } => formatter.write_str("Remote"),
        }
    }
}

impl Store {
    /// Builds a store for `config`.
    ///
    /// `local_root` is the capability root used by the local backend.
    pub(crate) fn new(config: &StorageConfig, local_root: PathBuf) -> Result<Self, StorageError> {
        let prefix = config.prefix.trim_matches('/').to_owned();
        if has_path_traversal(&prefix) {
            return Err(StorageError::Config(
                "storage prefix must not contain traversal segments".to_owned(),
            ));
        }
        let kind = match config.backend {
            StorageBackend::Local => StoreKind::Local {
                root: RootedDir::new(local_root)?,
            },
            backend => StoreKind::Remote {
                operator: build_operator(backend, &config.options)?,
            },
        };
        let (presign_read, presign_write, backend_mediated_upload) = match &kind {
            StoreKind::Local { .. } => (false, false, false),
            StoreKind::Remote { operator } => {
                let capability = operator.info().capability();
                (
                    capability.presign_read(),
                    capability.presign_write(),
                    capability.read()
                        && capability.write()
                        && capability.list()
                        && capability.delete(),
                )
            }
        };
        Ok(Self {
            inner: Arc::new(StoreInner {
                kind,
                prefix,
                presign_read,
                presign_write,
                backend_mediated_upload,
            }),
        })
    }

    /// Reports whether the built backend advertises presigned read URLs.
    pub(crate) fn presign_read(&self) -> bool {
        self.inner.presign_read
    }

    /// Reports whether the built backend advertises presigned write URLs.
    pub(crate) fn presign_write(&self) -> bool {
        self.inner.presign_write
    }

    /// Reports whether the backend can stage upload chunks under its own keys
    /// and compose them server-side (read, write, list, and delete).
    pub(crate) fn backend_mediated_upload(&self) -> bool {
        self.inner.backend_mediated_upload
    }

    fn full_key(&self, key: &str) -> String {
        let key = key.trim_start_matches('/');
        if self.inner.prefix.is_empty() {
            key.to_owned()
        } else if key.is_empty() {
            self.inner.prefix.clone()
        } else {
            format!("{}/{}", self.inner.prefix, key)
        }
    }

    fn local_rel(&self, key: &str) -> PathBuf {
        crate::fsroot::clean_relative(&self.full_key(key))
    }

    fn check_key(key: &str) -> Result<(), StorageError> {
        if has_path_traversal(key) {
            return Err(StorageError::Config(format!(
                "storage key {key:?} contains traversal segments"
            )));
        }
        Ok(())
    }

    pub(crate) async fn write(&self, key: &str, data: Bytes) -> Result<(), StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { root } => {
                use std::io::Write as _;
                let mut file = root.open_writable(&self.local_rel(key))?;
                file.write_all(&data)?;
                file.flush()?;
                Ok(())
            }
            StoreKind::Remote { operator } => {
                operator.write(&self.full_key(key), data).await?;
                Ok(())
            }
        }
    }

    pub(crate) async fn append(&self, key: &str, data: Bytes) -> Result<(), StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { root } => {
                use std::io::Write as _;
                let mut file = root.open_appendable(&self.local_rel(key))?;
                file.write_all(&data)?;
                file.flush()?;
                Ok(())
            }
            StoreKind::Remote { operator } => {
                let full = self.full_key(key);
                let mut combined = match operator.read(&full).await {
                    Ok(buffer) => buffer.to_bytes().to_vec(),
                    Err(error) if error.kind() == opendal::ErrorKind::NotFound => Vec::new(),
                    Err(error) => return Err(error.into()),
                };
                combined.extend_from_slice(&data);
                operator.write(&full, Bytes::from(combined)).await?;
                Ok(())
            }
        }
    }

    pub(crate) async fn read(&self, key: &str) -> Result<Option<OpenBlob>, StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { root } => match root.open_read(&self.local_rel(key)) {
                Ok(file) => Ok(Some(OpenBlob::Local(file))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            },
            StoreKind::Remote { operator } => {
                let full = self.full_key(key);
                match operator.reader(&full).await {
                    Ok(reader) => {
                        let stream = reader.into_bytes_stream(..).await?;
                        Ok(Some(OpenBlob::Remote(Box::pin(stream))))
                    }
                    Err(error) if error.kind() == opendal::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    pub(crate) async fn read_range(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Option<Bytes>, StorageError> {
        Self::check_key(key)?;
        let end = end_inclusive.saturating_add(1);
        match &self.inner.kind {
            StoreKind::Local { root } => {
                use std::io::Read as _;
                let file = match root.open_read(&self.local_rel(key)) {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(error.into()),
                };
                let mut std_file = file.into_std();
                std_file.seek(SeekFrom::Start(start))?;
                let count = usize::try_from(end_inclusive - start + 1).unwrap_or(0);
                let mut buffer = vec![0u8; count];
                std_file.read_exact(&mut buffer)?;
                Ok(Some(Bytes::from(buffer)))
            }
            StoreKind::Remote { operator } => {
                let full = self.full_key(key);
                match operator.read_with(&full).range(start..end).await {
                    Ok(buffer) => Ok(Some(buffer.to_bytes())),
                    Err(error) if error.kind() == opendal::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    pub(crate) async fn exists(&self, key: &str) -> Result<bool, StorageError> {
        Ok(self.stat(key).await?.is_some())
    }

    pub(crate) async fn stat(&self, key: &str) -> Result<Option<BlobMeta>, StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { root } => match root.symlink_metadata(&self.local_rel(key)) {
                Ok(metadata) => Ok(Some(BlobMeta {
                    len: metadata.len(),
                    modified: metadata.modified().ok().map(|time| time.into_std()),
                })),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            },
            StoreKind::Remote { operator } => match operator.stat(&self.full_key(key)).await {
                Ok(metadata) => Ok(Some(BlobMeta {
                    len: metadata.content_length(),
                    modified: metadata.last_modified().map(Into::into),
                })),
                Err(error) if error.kind() == opendal::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            },
        }
    }

    /// Lists every object key below `prefix`, recursively, relative to the
    /// configured store root.
    pub(crate) async fn list_keys(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        Self::check_key(prefix)?;
        match &self.inner.kind {
            StoreKind::Local { root } => {
                let rel = self.local_rel(prefix);
                let walk_root = if rel.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    rel.clone()
                };
                let files = match root.walk_files(&walk_root) {
                    Ok(files) => files,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
                    Err(error) => return Err(error.into()),
                };
                let mut keys = Vec::with_capacity(files.len());
                for file in files {
                    let child = if file == Path::new(".") {
                        self.full_key(prefix)
                    } else if rel.as_os_str().is_empty() {
                        file.to_string_lossy().replace('\\', "/")
                    } else {
                        let joined = rel.join(&file);
                        joined.to_string_lossy().replace('\\', "/")
                    };
                    let key = if self.inner.prefix.is_empty() {
                        child
                    } else {
                        child
                            .strip_prefix(&format!("{}/", self.inner.prefix))
                            .unwrap_or(&child)
                            .to_owned()
                    };
                    keys.push(key);
                }
                keys.sort();
                Ok(keys)
            }
            StoreKind::Remote { operator } => {
                let full_prefix = self.full_key(prefix);
                let mut keys = Vec::new();
                let dir = if full_prefix.is_empty() {
                    "/".to_owned()
                } else {
                    format!("{}/", full_prefix.trim_end_matches('/'))
                };
                let mut pending = vec![dir];
                while let Some(path) = pending.pop() {
                    let entries = match operator.list(&path).await {
                        Ok(entries) => entries,
                        Err(error) if error.kind() == opendal::ErrorKind::NotFound => continue,
                        Err(error) => return Err(error.into()),
                    };
                    for entry in entries {
                        if entry.metadata().mode() == EntryMode::DIR {
                            pending.push(entry.path().to_owned());
                        } else {
                            let key = if self.inner.prefix.is_empty() {
                                entry.path().to_owned()
                            } else {
                                entry
                                    .path()
                                    .strip_prefix(&format!("{}/", self.inner.prefix))
                                    .unwrap_or(entry.path())
                                    .to_owned()
                            };
                            keys.push(key);
                        }
                    }
                }
                keys.sort();
                Ok(keys)
            }
        }
    }

    pub(crate) async fn delete(&self, key: &str) -> Result<(), StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { root } => {
                root.remove_all(&self.local_rel(key))?;
                Ok(())
            }
            StoreKind::Remote { operator } => {
                let full = self.full_key(key);
                if operator.stat(&full).await.is_ok() {
                    operator.delete(&full).await.ok();
                }
                for child in self.list_keys(key).await.unwrap_or_default() {
                    if child != key {
                        operator.delete(&self.full_key(&child)).await.ok();
                    }
                }
                Ok(())
            }
        }
    }

    /// Concatenates `parts` into `key` without buffering the whole object, and
    /// returns the number of bytes written.
    pub(crate) async fn compose(&self, key: &str, parts: &[String]) -> Result<u64, StorageError> {
        Self::check_key(key)?;
        let mut written: u64 = 0;
        match &self.inner.kind {
            StoreKind::Local { root } => {
                use std::io::Write as _;
                let mut target = root.open_writable(&self.local_rel(key))?;
                for part in parts {
                    let mut source = root.open_read(&self.local_rel(part))?;
                    let copied = io::copy(&mut source, &mut target)?;
                    written = written.saturating_add(copied);
                }
                target.flush()?;
            }
            StoreKind::Remote { operator } => {
                let mut writer = operator.writer(&self.full_key(key)).await?;
                for part in parts {
                    let buffer = operator.read(&self.full_key(part)).await?;
                    let len = buffer.len() as u64;
                    writer.write(buffer).await?;
                    written = written.saturating_add(len);
                }
                writer.close().await?;
            }
        }
        Ok(written)
    }

    pub(crate) async fn presign_get(
        &self,
        key: &str,
        expire: Duration,
    ) -> Result<Option<String>, StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { .. } => Ok(None),
            StoreKind::Remote { operator } => {
                let request = operator.presign_read(&self.full_key(key), expire).await?;
                Ok(Some(request.uri().to_string()))
            }
        }
    }

    pub(crate) async fn presign_put(
        &self,
        key: &str,
        expire: Duration,
    ) -> Result<Option<String>, StorageError> {
        Self::check_key(key)?;
        match &self.inner.kind {
            StoreKind::Local { .. } => Ok(None),
            StoreKind::Remote { operator } => {
                let request = operator.presign_write(&self.full_key(key), expire).await?;
                Ok(Some(request.uri().to_string()))
            }
        }
    }
}

fn build_operator(
    backend: StorageBackend,
    options: &BTreeMap<String, String>,
) -> Result<Operator, StorageError> {
    let get = |key: &str| options.get(key).map(String::as_str);
    let required = |key: &str| -> Result<&str, StorageError> {
        get(key)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| StorageError::Config(format!("missing storage option {key:?}")))
    };
    let operator = match backend {
        StorageBackend::Local => return Err(StorageError::Config("local backend".to_owned())),
        StorageBackend::S3 => {
            let bucket = required("bucket")?;
            let region = required("region")?;
            let endpoint = required("endpoint")?;
            let mut builder = services::S3::default()
                .bucket(bucket)
                .region(region)
                .endpoint(endpoint);
            if let Some(value) = get("access_key_id") {
                builder = builder.access_key_id(value);
            }
            if let Some(value) = get("secret_access_key") {
                builder = builder.secret_access_key(value);
            }
            if let Some(value) = get("session_token") {
                builder = builder.session_token(value);
            }
            if let Some(value) = get("root") {
                builder = builder.root(value);
            }
            if get("enable_virtual_host_style").is_some_and(|value| value == "true") {
                builder = builder.enable_virtual_host_style();
            }
            Operator::new(builder)?
        }
        StorageBackend::Oss => {
            let bucket = required("bucket")?;
            let endpoint = required("endpoint")?;
            let mut builder = services::Oss::default().bucket(bucket).endpoint(endpoint);
            if let Some(value) = get("access_key_id") {
                builder = builder.access_key_id(value);
            }
            if let Some(value) = get("access_key_secret") {
                builder = builder.access_key_secret(value);
            }
            if let Some(value) = get("root") {
                builder = builder.root(value);
            }
            Operator::new(builder)?
        }
        StorageBackend::Azblob => {
            let container = required("container")?;
            let endpoint = required("endpoint")?;
            let mut builder = services::Azblob::default()
                .container(container)
                .endpoint(endpoint);
            if let Some(value) = get("account_name") {
                builder = builder.account_name(value);
            }
            if let Some(value) = get("account_key") {
                builder = builder.account_key(value);
            }
            if let Some(value) = get("root") {
                builder = builder.root(value);
            }
            Operator::new(builder)?
        }
        StorageBackend::Gcs => {
            let bucket = required("bucket")?;
            let mut builder = services::Gcs::default().bucket(bucket);
            if let Some(value) = get("credential") {
                builder = builder.credential(value);
            }
            if let Some(value) = get("endpoint") {
                builder = builder.endpoint(value);
            }
            if let Some(value) = get("root") {
                builder = builder.root(value);
            }
            Operator::new(builder)?
        }
        StorageBackend::Webdav => {
            let endpoint = required("endpoint")?;
            let mut builder = services::Webdav::default().endpoint(endpoint);
            if let Some(value) = get("username") {
                builder = builder.username(value);
            }
            if let Some(value) = get("password") {
                builder = builder.password(value);
            }
            if let Some(value) = get("root") {
                builder = builder.root(value);
            }
            Operator::new(builder)?
        }
    };
    Ok(operator)
}

/// Validates that `config` can satisfy strict direct transfer mode.
pub(crate) fn validate_transfer_mode(
    service: &str,
    config: &StorageConfig,
    direct_routes: &[(&str, bool)],
) -> Result<(), StorageError> {
    if config.mode != TransferMode::Direct {
        return Ok(());
    }
    for (route, direct) in direct_routes {
        if !*direct {
            return Err(StorageError::Config(format!(
                "{service} storage backend {:?} cannot satisfy direct-link mode for {route}; use --{service}-server-storage-mode auto or gateway",
                config.backend.as_str()
            )));
        }
    }
    Ok(())
}

/// Lists configured backends in human-readable form for diagnostics.
#[must_use]
pub fn supported_storage_backends() -> &'static [&'static str] {
    &["local", "s3", "oss", "azblob", "gcs", "webdav"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_parsing_and_direct_capabilities() {
        assert_eq!("s3".parse::<StorageBackend>().unwrap(), StorageBackend::S3);
        assert_eq!("".parse::<StorageBackend>().unwrap(), StorageBackend::Local);
        assert!("bogus".parse::<StorageBackend>().is_err());
        assert!(StorageBackend::S3.supports_presign());
        assert!(!StorageBackend::Webdav.supports_presign());
        assert!(StorageBackend::Azblob.supports_direct_v4_upload());
        assert!(!StorageBackend::S3.supports_direct_v4_upload());
    }

    #[test]
    fn transfer_mode_parsing() {
        assert_eq!("auto".parse::<TransferMode>().unwrap(), TransferMode::Auto);
        assert_eq!(
            "direct".parse::<TransferMode>().unwrap(),
            TransferMode::Direct
        );
        assert_eq!(
            "gateway".parse::<TransferMode>().unwrap(),
            TransferMode::Gateway
        );
        assert!("other".parse::<TransferMode>().is_err());
    }

    #[test]
    fn remote_config_requires_backend_options_and_direct_mode_is_checked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = StorageConfig {
            backend: StorageBackend::S3,
            ..StorageConfig::default()
        };
        let error = Store::new(&missing, dir.path().to_path_buf()).expect_err("missing bucket");
        assert!(error.to_string().contains("bucket"), "{error}");
        let local_direct = StorageConfig {
            mode: TransferMode::Direct,
            ..StorageConfig::default()
        };
        assert!(
            validate_transfer_mode(
                "artifact",
                &local_direct,
                &[(
                    "artifact downloads",
                    local_direct.backend.supports_presign()
                )]
            )
            .is_err()
        );
        let local_auto = StorageConfig::default();
        assert!(
            validate_transfer_mode(
                "artifact",
                &local_auto,
                &[("artifact downloads", local_auto.backend.supports_presign())]
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn s3_backend_presigns_direct_read_and_write_urls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut options = BTreeMap::new();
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
            backend: StorageBackend::S3,
            prefix: "act".to_owned(),
            mode: TransferMode::Auto,
            options,
        };
        assert!(config.direct_read());
        let store = Store::new(&config, dir.path().to_path_buf()).expect("s3 store");
        assert!(store.backend_mediated_upload());
        let read_url = store
            .presign_get("7/art/art.zip", Duration::from_secs(60))
            .await
            .expect("presign read")
            .expect("presign read url");
        assert!(read_url.contains("X-Amz-Signature"), "{read_url}");
        assert!(read_url.contains("/act/7/art/art.zip"), "{read_url}");
        let write_url = store
            .presign_put("7/art/art.zip", Duration::from_secs(60))
            .await
            .expect("presign write")
            .expect("presign write url");
        assert!(write_url.contains("X-Amz-Signature"), "{write_url}");
        let webdav = StorageConfig {
            backend: StorageBackend::Webdav,
            ..StorageConfig::default()
        };
        assert!(!webdav.direct_read());
        let local =
            Store::new(&StorageConfig::default(), dir.path().to_path_buf()).expect("local store");
        assert!(!local.backend_mediated_upload());
    }

    #[tokio::test]
    async fn local_store_round_trip_and_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = StorageConfig {
            prefix: "svc".to_owned(),
            ..StorageConfig::default()
        };
        let store = Store::new(&config, dir.path().to_path_buf()).expect("store");
        store
            .write("a/b.txt", Bytes::from_static(b"hello"))
            .await
            .expect("write");
        store
            .append("a/b.txt", Bytes::from_static(b" world"))
            .await
            .expect("append");
        assert!(store.exists("a/b.txt").await.expect("exists"));
        let bytes = store
            .read_range("a/b.txt", 0, 4)
            .await
            .expect("range")
            .unwrap();
        assert_eq!(bytes.as_ref(), b"hello");
        let keys = store.list_keys("a").await.expect("list");
        assert_eq!(keys, vec!["a/b.txt".to_owned()]);
        let blob = store.read("a/b.txt").await.expect("read").unwrap();
        let body = axum::body::to_bytes(blob.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(body.as_ref(), b"hello world");
        assert!(dir.path().join("svc/a/b.txt").exists());
        store.delete("a").await.expect("delete");
        assert!(!store.exists("a/b.txt").await.expect("exists"));
    }
}
