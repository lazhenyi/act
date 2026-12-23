//! Capability-rooted filesystem helpers shared by artifacts and cache storage.
//!
//! Mirrors the `os.Root` based `readWriteFSImpl` in `pkg/artifacts/server.go`
//! and `Storage` in `pkg/artifactcache/storage.go` @9ae6f10: every operation
//! opens the configured base directory as a capability root, so a symlink
//! inside it cannot redirect a read, write, or removal outside the root.

use std::io;
use std::path::{Component, Path, PathBuf};

use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, Metadata, OpenOptions};

/// A directory whose descendants are the only reachable paths.
#[derive(Debug, Clone)]
pub(crate) struct RootedDir {
    base: PathBuf,
}

impl RootedDir {
    /// Creates (if needed) and wraps `base`.
    pub(crate) fn new(base: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(&base)?;
        Ok(Self { base })
    }

    fn open(&self) -> io::Result<Dir> {
        std::fs::create_dir_all(&self.base)?;
        Dir::open_ambient_dir(&self.base, ambient_authority())
    }

    /// Opens `rel` for reading.
    pub(crate) fn open_read(&self, rel: &Path) -> io::Result<File> {
        let dir = self.open()?;
        dir.open(rel)
    }

    /// Opens `rel` for reading and returns its metadata.
    pub(crate) fn open_read_with_metadata(&self, rel: &Path) -> io::Result<(File, Metadata)> {
        let dir = self.open()?;
        let file = dir.open(rel)?;
        let metadata = file.metadata()?;
        Ok((file, metadata))
    }

    /// Truncates or creates `rel`, creating parent directories inside the root.
    pub(crate) fn open_writable(&self, rel: &Path) -> io::Result<File> {
        self.open_with(rel, false)
    }

    /// Opens `rel` for appending (creating it and its parents if missing).
    pub(crate) fn open_appendable(&self, rel: &Path) -> io::Result<File> {
        self.open_with(rel, true)
    }

    fn open_with(&self, rel: &Path, append: bool) -> io::Result<File> {
        let dir = self.open()?;
        if let Some(parent) = rel.parent()
            && !parent.as_os_str().is_empty()
        {
            dir.create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true).read(true);
        if append {
            options.append(true);
        } else {
            options.truncate(true);
        }
        dir.open_with(rel, &options)
    }

    /// Returns metadata for `rel` without following a final symlink.
    pub(crate) fn symlink_metadata(&self, rel: &Path) -> io::Result<Metadata> {
        let dir = self.open()?;
        dir.symlink_metadata(rel)
    }

    /// Lists directory entry names below `rel` in sorted order.
    pub(crate) fn read_dir_sorted(&self, rel: &Path) -> io::Result<Vec<(String, Metadata)>> {
        let dir = self.open()?;
        let mut entries = Vec::new();
        for entry in dir.read_dir(rel)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let metadata = entry.metadata()?;
            entries.push((name, metadata));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }

    /// Recursively walks `rel`, returning files relative to `rel` in walk order.
    ///
    /// Mirrors `fs.WalkDir` usage in `pkg/artifacts/server.go:351-375
    /// @9ae6f10`: symlinks are reported as non-directory entries and never
    /// followed, so walking cannot leave the capability root.
    pub(crate) fn walk_files(&self, rel: &Path) -> io::Result<Vec<PathBuf>> {
        let dir = self.open()?;
        let metadata = dir.symlink_metadata(rel)?;
        let mut files = Vec::new();
        if metadata.is_dir() {
            walk_dir_recursive(&dir, rel, Path::new(""), &mut files)?;
        } else {
            files.push(PathBuf::from("."));
        }
        Ok(files)
    }

    /// Lists regular file names below `rel` in sorted order.
    ///
    /// Mirrors `tempNames` in `pkg/artifactcache/storage.go:164-177
    /// @9ae6f10`, which only combines regular files (`Type().IsRegular()`).
    pub(crate) fn read_dir_regular_files(&self, rel: &Path) -> io::Result<Vec<String>> {
        let dir = self.open()?;
        let mut names = Vec::new();
        for entry in dir.read_dir(rel)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Removes `rel` and anything beneath it, ignoring a missing path.
    ///
    /// Mirrors `os.Root.RemoveAll`: a symlink is unlinked itself rather than
    /// its target, and a missing path is not an error.
    pub(crate) fn remove_all(&self, rel: &Path) -> io::Result<()> {
        if rel.as_os_str().is_empty() {
            return Ok(());
        }
        let dir = self.open()?;
        let metadata = match dir.symlink_metadata(rel) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if metadata.is_dir() {
            match dir.remove_dir_all(rel) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        } else {
            match dir.remove_file(rel) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    /// Removes a single file, ignoring a missing path.
    pub(crate) fn remove_file(&self, rel: &Path) -> io::Result<()> {
        let dir = self.open()?;
        match dir.remove_file(rel) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Removes a directory tree, ignoring a missing path.
    pub(crate) fn remove_dir_all(&self, rel: &Path) -> io::Result<()> {
        let dir = self.open()?;
        match dir.remove_dir_all(rel) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Opens `rel` with the supplied options inside the capability root.
    pub(crate) fn create_dir_all(&self, rel: &Path) -> io::Result<()> {
        let dir = self.open()?;
        dir.create_dir_all(rel)
    }
}

fn walk_dir_recursive(
    dir: &Dir,
    current: &Path,
    relative: &Path,
    files: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let mut entries = Vec::new();
    for entry in dir.read_dir(current)? {
        let entry = entry?;
        let name = entry.file_name();
        let file_type = entry.file_type()?;
        entries.push((name, file_type));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, file_type) in entries {
        let entry_rel = relative.join(&name);
        if file_type.is_dir() {
            walk_dir_recursive(dir, &current.join(&name), &entry_rel, files)?;
        } else {
            files.push(entry_rel);
        }
    }
    Ok(())
}

/// Lexically cleans a relative path as if joined onto a filesystem root.
///
/// Mirrors `safeResolve` (`pkg/artifacts/server.go:151-153 @9ae6f10`) by way
/// of `filepath.Join("/", rel)` followed by `filepath.Clean`: leading
/// separators, `.` segments, and `..` segments clamp at the root instead of
/// escaping it. Returns components relative to the root.
pub(crate) fn clean_relative(rel: &str) -> PathBuf {
    let mut parts: Vec<&str> = Vec::new();
    for component in Path::new(rel).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str().unwrap_or("")),
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    let mut out = PathBuf::new();
    for part in parts {
        if !part.is_empty() {
            out.push(part);
        }
    }
    out
}

/// Resolves `rel` below `root` after clamping it like `safeResolve`.
#[cfg(test)]
pub(crate) fn safe_resolve(root: &Path, rel: &str) -> PathBuf {
    root.join(clean_relative(rel))
}

/// Reports whether `p` contains a `..` segment after unescaping and slash
/// normalization.
///
/// Mirrors `hasPathTraversal` (`pkg/artifacts/server.go:164-175 @9ae6f10`):
/// percent escapes are decoded when valid, backslashes are treated as
/// separators, and any segment equal to `..` is rejected.
pub(crate) fn has_path_traversal(p: &str) -> bool {
    let decoded = percent_decode(p).unwrap_or_else(|| p.to_owned());
    let normalized = decoded.replace('\\', "/");
    normalized.split('/').any(|segment| segment == "..")
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            let value = (hex_value(high)? << 4) | hex_value(low)?;
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Rejects absolute paths and traversal segments, then clamps `rel` below
/// `root`.
///
/// Mirrors `pathUnder` (`pkg/artifacts/server.go:177-191 @9ae6f10`).
#[cfg(test)]
pub(crate) fn path_under(root: &Path, rel: &str) -> Option<PathBuf> {
    if !rel.is_empty() && (looks_absolute(rel) || has_path_traversal(rel)) {
        return None;
    }
    Some(safe_resolve(root, rel))
}

/// Computes a root-relative path below `root` for `rel`, rejecting escapes.
///
/// Equivalent to `pathUnder` when both arguments are expressed relative to
/// the artifact base directory.
pub(crate) fn relative_under(root_rel: &Path, rel: &str) -> Option<PathBuf> {
    if !rel.is_empty() && (looks_absolute(rel) || has_path_traversal(rel)) {
        None
    } else {
        Some(root_rel.join(clean_relative(rel)))
    }
}

fn looks_absolute(rel: &str) -> bool {
    if Path::new(rel).is_absolute() || rel.starts_with('/') || rel.starts_with('\\') {
        return true;
    }
    #[cfg(windows)]
    {
        let bytes = rel.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_resolve_clamps_to_root_like_go() {
        let base = Path::new("/foo/bar");
        let cases = [
            ("baz", "baz"),
            ("baz/blue", "baz/blue"),
            ("baz/../../blue", "blue"),
            ("../../parent", "parent"),
            ("/root", "root"),
            ("/", ""),
            ("", ""),
        ];
        for (input, want) in cases {
            let want = if want.is_empty() {
                base.to_path_buf()
            } else {
                base.join(want)
            };
            assert_eq!(safe_resolve(base, input), want, "input {input:?}");
        }
    }

    #[test]
    fn traversal_detection_un_escapes_and_normalizes() {
        assert!(has_path_traversal(".."));
        assert!(has_path_traversal("a/../b"));
        assert!(has_path_traversal("a\\..\\b"));
        assert!(has_path_traversal("%2e%2e/x"));
        assert!(!has_path_traversal("a/b..c"));
        assert!(!has_path_traversal("a/..b"));
    }

    #[test]
    fn path_under_rejects_absolute_and_traversal() {
        let root = Path::new("/base");
        assert!(path_under(root, "../x").is_none());
        assert!(path_under(root, "/x").is_none());
        assert!(path_under(root, "a/../../x").is_none());
        assert_eq!(
            path_under(root, "a/b").as_deref(),
            Some(Path::new("/base/a/b"))
        );
    }
}
