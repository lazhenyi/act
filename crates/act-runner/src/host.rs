//! Host execution environment scratch directories and file layout.
//!
//! Mirrors the host branch of `RunContext.startContainer`
//! (`startHostEnvironment` in `pkg/runner/run_context.go:189-245 @9ae6f10`)
//! and the filesystem operations of `HostEnvironment`
//! (`pkg/container/host_environment.go @9ae6f10`). Container management is
//! intentionally absent: S08 executes steps directly on the host.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(0);

/// Paths of the runner file-command files created for every step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepFiles {
    /// `GITHUB_OUTPUT` path (also used as a filesystem path).
    pub output_path: PathBuf,
    /// `GITHUB_STATE` path.
    pub state_path: PathBuf,
    /// `GITHUB_PATH` path.
    pub path_path: PathBuf,
    /// `GITHUB_ENV` path.
    pub env_path: PathBuf,
    /// `GITHUB_STEP_SUMMARY` path.
    pub summary_path: PathBuf,
    /// Value written to `GITHUB_OUTPUT` (forward-slash form).
    pub output_var: String,
    /// Value written to `GITHUB_STATE`.
    pub state_var: String,
    /// Value written to `GITHUB_PATH`.
    pub path_var: String,
    /// Value written to `GITHUB_ENV`.
    pub env_var: String,
    /// Value written to `GITHUB_STEP_SUMMARY`.
    pub summary_var: String,
}

/// Host-mode scratch environment for one job execution.
///
/// Layout mirrors Go's `HostEnvironment` created by `startHostEnvironment`:
/// a random run directory containing `act/` (runner files), `hostexecutor/`
/// (command working directory), and `tmp/`, plus a shared `tool_cache`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostEnvironment {
    /// Run directory removed on cleanup.
    pub root: PathBuf,
    /// Working directory used when a step has no explicit directory.
    pub path: PathBuf,
    /// Directory holding runner file-command files (`GetActPath`).
    pub act_path: PathBuf,
    /// `RUNNER_TEMP`.
    pub tmp_dir: PathBuf,
    /// `RUNNER_TOOL_CACHE`.
    pub tool_cache: PathBuf,
    /// Repository working directory from configuration.
    pub workdir: String,
}

impl HostEnvironment {
    /// Creates the host scratch directories for one job.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error when a directory cannot be created.
    pub fn create(cache_dir: &str, workdir: &str) -> io::Result<Self> {
        let base = if cache_dir.is_empty() {
            std::env::temp_dir()
        } else {
            PathBuf::from(cache_dir)
        };
        // Mirrors startHostEnvironment (pkg/runner/run_context.go:205-215
        // @9ae6f10): every scratch directory is created with MkdirAll, so a
        // missing --action-cache-path parent must be created here.
        fs::create_dir_all(&base)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or_default();
        let sequence = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let mut attempt = 0u64;
        let root = loop {
            // Mirrors `startHostEnvironment`
            // (pkg/runner/run_context.go:201-204 @9ae6f10): 8 random bytes
            // rendered as 16 lowercase hex characters under the action cache.
            let mut state = nanos
                ^ (u64::from(std::process::id()) << 32)
                ^ sequence
                    .wrapping_add(attempt)
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let name = format!("{state:016x}");
            let candidate = base.join(name);
            match fs::create_dir(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        };
        let path = root.join("hostexecutor");
        let act_path = root.join("act");
        let tmp_dir = root.join("tmp");
        let tool_cache = base.join("tool_cache");
        fs::create_dir_all(&path)?;
        fs::create_dir_all(&act_path)?;
        fs::create_dir_all(&tmp_dir)?;
        fs::create_dir_all(&tool_cache)?;
        Ok(Self {
            root,
            path,
            act_path,
            tmp_dir,
            tool_cache,
            workdir: workdir.to_owned(),
        })
    }

    /// Returns the act path with Windows separators normalized to `/`.
    ///
    /// Mirrors `HostEnvironment.GetActPath`
    /// (`pkg/container/host_environment.go:412-418 @9ae6f10`).
    #[must_use]
    pub fn act_path_string(&self) -> String {
        let text = self.act_path.to_string_lossy().into_owned();
        if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text
        }
    }

    /// Maps a configured path to its container-equivalent host path.
    ///
    /// Mirrors `HostEnvironment.ToContainerPath`
    /// (`pkg/container/host_environment.go:404-411 @9ae6f10`): the configured
    /// workdir maps to the hostexecutor scratch directory; any other path is
    /// returned unchanged.
    #[must_use]
    pub fn to_container_path(&self, path: &str) -> String {
        if clean_lexical(&self.workdir) == clean_lexical(path) {
            self.path.to_string_lossy().into_owned()
        } else {
            path.to_owned()
        }
    }

    /// Returns the `runner` context values for a host job.
    ///
    /// Mirrors `HostEnvironment.GetRunnerContext`
    /// (`pkg/container/host_environment.go:465-472 @9ae6f10`) plus the Go
    /// OS/architecture display mappings.
    #[must_use]
    pub fn runner_context(&self) -> BTreeMap<String, String> {
        let os = match std::env::consts::OS {
            "linux" => "Linux",
            "windows" => "Windows",
            "macos" => "macOS",
            other => other,
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "X64",
            "x86" | "i686" => "X86",
            "aarch64" => "ARM64",
            other => other,
        };
        BTreeMap::from([
            ("os".to_owned(), os.to_owned()),
            ("arch".to_owned(), arch.to_owned()),
            (
                "temp".to_owned(),
                self.tmp_dir.to_string_lossy().into_owned(),
            ),
            (
                "tool_cache".to_owned(),
                self.tool_cache.to_string_lossy().into_owned(),
            ),
        ])
    }

    /// Creates the job-level runner files (`workflow/event.json`,
    /// `workflow/envs.txt`).
    ///
    /// Mirrors the `Copy` call in `startHostEnvironment`
    /// (`pkg/runner/run_context.go:237-244 @9ae6f10`).
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error when the files cannot be written.
    pub fn prepare_job_files(&self, event_json: &str) -> io::Result<()> {
        let workflow = self.act_path.join("workflow");
        fs::create_dir_all(&workflow)?;
        fs::write(workflow.join("event.json"), event_json)?;
        fs::write(workflow.join("envs.txt"), "")?;
        Ok(())
    }

    /// Creates (truncating) the five per-step runner command files.
    ///
    /// Mirrors the file entries copied before every step in `step.go:165-195
    /// @9ae6f10`.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error when a file cannot be written.
    pub fn prepare_step_files(&self) -> io::Result<StepFiles> {
        let workflow = self.act_path.join("workflow");
        fs::create_dir_all(&workflow)?;
        let act = self.act_path_string();
        let make = |name: &str| {
            let path = workflow.join(name);
            let var = format!("{act}/workflow/{name}");
            (path, var)
        };
        let (output_path, output_var) = make("outputcmd.txt");
        let (state_path, state_var) = make("statecmd.txt");
        let (path_path, path_var) = make("pathcmd.txt");
        let (env_path, env_var) = make("envs.txt");
        let (summary_path, summary_var) = make("SUMMARY.md");
        for path in [
            &output_path,
            &state_path,
            &path_path,
            &env_path,
            &summary_path,
        ] {
            fs::write(path, "")?;
        }
        Ok(StepFiles {
            output_path,
            state_path,
            path_path,
            env_path,
            summary_path,
            output_var,
            state_var,
            path_var,
            env_var,
            summary_var,
        })
    }

    /// Writes a step script file relative to the act path and marks it
    /// executable.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error when the file cannot be written.
    pub fn write_script(&self, name: &str, body: &str) -> io::Result<PathBuf> {
        let path = self.act_path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        Ok(path)
    }

    /// Extracts a tar archive into `dest`, replacing any existing entry.
    ///
    /// Mirrors `HostEnvironment.CopyTarStream`
    /// (`pkg/container/host_environment.go:78-103 @9ae6f10`).
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O or archive error.
    pub fn extract_tar(&self, dest: &Path, archive: &[u8]) -> io::Result<()> {
        if dest.exists() {
            fs::remove_dir_all(dest).or_else(|_| fs::remove_file(dest))?;
        }
        fs::create_dir_all(dest)?;
        let mut tar = tar::Archive::new(archive);
        tar.unpack(dest)?;
        Ok(())
    }

    /// Builds a tar archive rooted at `src` without a top-level directory
    /// entry, like Go's `HostEnvironment.GetContainerArchive`.
    ///
    /// # Errors
    ///
    /// Returns the underlying filesystem or archive error.
    pub fn archive_path(&self, src: &Path) -> io::Result<Vec<u8>> {
        let src = src.to_path_buf();
        let metadata = fs::symlink_metadata(&src)?;
        if metadata.is_dir() {
            return archive_directory(&src);
        }
        let mut builder = tar::Builder::new(Vec::new());
        let name = src
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_owned());
        builder.append_path_with_name(&src, &name)?;
        builder.into_inner().map_err(io::Error::other)
    }

    /// Reads a host file as bytes.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error.
    pub fn read_host_file(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    /// Removes the run scratch directory.
    pub fn remove(&self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Builds a tar archive of `src` with entries relative to `src` and no
/// top-level directory entry.
///
/// Mirrors the archive layout produced by `containerReference.CopyDir`
/// (`pkg/container/docker_run.go:755-800 @9ae6f10`) and `HostEnvironment`
/// `GetContainerArchive` (`pkg/container/host_environment.go:122-170
/// @9ae6f10`).
///
/// # Errors
///
/// Returns the underlying filesystem or archive error.
pub(crate) fn archive_directory(src: &Path) -> io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    append_dir_entries(&mut builder, src, Path::new(""))?;
    builder.into_inner().map_err(io::Error::other)
}

fn append_dir_entries(
    builder: &mut tar::Builder<Vec<u8>>,
    root: &Path,
    rel_prefix: &Path,
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(root)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let rel = if rel_prefix.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel_prefix.join(&name)
        };
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            builder.append_dir(&rel, &path)?;
            append_dir_entries(builder, &path, &rel)?;
        } else if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            builder.append_link(&mut header, &rel, &target)?;
        } else {
            builder.append_path_with_name(&path, &rel)?;
        }
    }
    Ok(())
}

fn clean_lexical(path: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let absolute = Path::new(path).is_absolute();
    for component in Path::new(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.last().is_some_and(|last| last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..".to_owned());
                }
            }
            Component::RootDir => {}
            Component::Prefix(prefix) => {
                parts.push(prefix.as_os_str().to_string_lossy().into_owned());
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::{HostEnvironment, archive_directory};
    use std::fs;

    // Mirrors startHostEnvironment's MkdirAll behavior
    // (pkg/runner/run_context.go:205-215 @9ae6f10).
    #[test]
    fn creates_missing_action_cache_parent_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = dir.path().join("missing").join("nested");
        let host = HostEnvironment::create(&cache.to_string_lossy(), "work").expect("host env");
        assert!(host.root.starts_with(&cache));
        assert!(cache.is_dir());
        host.remove();
    }

    #[test]
    fn scratch_dir_name_matches_go_sixteen_hex_chars() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host =
            HostEnvironment::create(&dir.path().to_string_lossy(), "work").expect("host env");
        let name = host
            .root
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        assert_eq!(name.len(), 16, "unexpected scratch directory name {name}");
        assert!(name.chars().all(|ch| ch.is_ascii_hexdigit()), "{name}");
        host.remove();
    }

    #[test]
    fn archive_directory_entries_are_relative_without_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        fs::write(dir.path().join("sub/b.txt"), "b").unwrap();
        let archive = archive_directory(dir.path()).unwrap();
        let mut tar = tar::Archive::new(archive.as_slice());
        let names: Vec<String> = tar
            .entries()
            .unwrap()
            .map(|entry| {
                entry
                    .unwrap()
                    .path()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(names.contains(&"a.txt".to_owned()));
        assert!(names.contains(&"sub/b.txt".to_owned()));
        assert!(
            names
                .iter()
                .all(|name| !name.starts_with("./") && name != ".")
        );
    }
}
