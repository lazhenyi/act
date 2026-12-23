//! Filesystem adapter for the `hashFiles` expression function.
//!
//! `act-expr` owns pattern matching and hashing and reaches the filesystem
//! only through [`act_expr::HashFilesSource`]. This adapter supplies Go
//! `filepath.Walk` ordering and `os.Open`-style diagnostics so the runner can
//! install it on in-process evaluators without a container.

use std::path::Path;

use act_expr::HashFilesSource;

/// Real-filesystem [`HashFilesSource`] rooted at the runner working directory.
///
/// The walk order is depth-first with each directory's entries sorted
/// bytewise by file name, matching Go `filepath.Walk` (which
/// `pkg/exprparser/functions.go:199-215 @9ae6f10` relies on). The root
/// directory itself is not reported; its entries are.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsHashFilesSource;

impl HashFilesSource for FsHashFilesSource {
    fn walk(&self, root: &str, visit: &mut dyn FnMut(&str, bool)) -> Result<(), String> {
        let root_path = Path::new(root).to_path_buf();
        let metadata =
            std::fs::symlink_metadata(&root_path).map_err(|err| format!("lstat {root}: {err}"))?;
        if !metadata.is_dir() {
            // Go filepath.Walk invokes the callback on a file root, but the
            // hashFiles callback skips paths that are not directories only
            // after matching; with a relative path equal to root (not
            // stripped) Go would never match it. Report nothing for a file
            // root; reading it is not reachable through relative patterns.
            return Ok(());
        }
        walk_directory(&root_path, "", visit)
    }

    fn read(&self, root: &str, relative_path: &str) -> Result<Vec<u8>, String> {
        let path = Path::new(root).join(relative_path);
        std::fs::read(&path).map_err(|err| format!("open {}: {err}", path.display()))
    }
}

fn walk_directory(
    directory: &Path,
    prefix: &str,
    visit: &mut dyn FnMut(&str, bool),
) -> Result<(), String> {
    let read_dir = std::fs::read_dir(directory)
        .map_err(|err| format!("open {}: {err}", directory.display()))?;
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|err| format!("open {}: {err}", directory.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path()));
    }
    entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    for (name, path) in entries {
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|err| format!("lstat {}: {err}", path.display()))?;
        if metadata.is_dir() {
            visit(&relative, true);
            walk_directory(&path, &relative, visit)?;
        } else {
            visit(&relative, false);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::FsHashFilesSource;
    use act_expr::HashFilesSource;
    use std::fs;

    #[test]
    fn walks_depth_first_with_sorted_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("b")).unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::write(dir.path().join("z.txt"), "z").unwrap();
        fs::write(dir.path().join("a").join("inner.txt"), "i").unwrap();
        fs::write(dir.path().join("b").join("deeper.txt"), "d").unwrap();

        let root = dir.path().to_string_lossy().into_owned();
        let mut visited = Vec::new();
        FsHashFilesSource
            .walk(&root, &mut |path, is_dir| {
                visited.push((path.to_owned(), is_dir));
            })
            .unwrap();
        assert_eq!(
            visited,
            vec![
                ("a".to_owned(), true),
                ("a/inner.txt".to_owned(), false),
                ("b".to_owned(), true),
                ("b/deeper.txt".to_owned(), false),
                ("z.txt".to_owned(), false),
            ]
        );
    }

    #[test]
    fn read_errors_wrap_open_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let error = FsHashFilesSource.read(&root, "missing.txt").unwrap_err();
        assert!(error.starts_with("open "), "unexpected error: {error}");
    }
}
