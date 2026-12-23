//! `.actrc` argument file loading and project-file trust rules.
//!
//! The loader mirrors `cmd/actrc.go` @9ae6f10: user config files and a trusted
//! project `.actrc` are expanded with `os.ExpandEnv` and split at the first
//! whitespace, while an untrusted project `.actrc` is parsed line by line, is
//! never environment-expanded, and may only set allowlisted flags with
//! values that do not reach host resources.
//!
//! All filesystem access goes through [`ConfigFs`], so tests inject temp
//! directories and environments without touching the real user profile.

use std::path::{Component, Path, PathBuf};

use super::env_expand::expand_env;
use super::host_platform::is_host_platform;

/// Long name of the flag that trusts every line in the project `.actrc`.
pub const TRUST_PROJECT_ACTRC_FLAG: &str = "trust-project-actrc";

/// Static description of one command-line flag needed to parse `.actrc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    /// Long flag name without leading dashes.
    pub name: &'static str,
    /// Single-letter shorthand, when defined.
    pub short: Option<char>,
    /// Whether the flag consumes a value (`false` for boolean flags).
    pub takes_value: bool,
}

/// Lookup table over a set of [`FlagSpec`] values.
#[derive(Debug, Clone, Copy)]
pub struct FlagTable<'a> {
    specs: &'a [FlagSpec],
}

impl<'a> FlagTable<'a> {
    /// Creates a table backed by `specs`.
    pub const fn new(specs: &'a [FlagSpec]) -> Self {
        Self { specs }
    }

    /// Finds a flag by long name.
    pub fn lookup_long(&self, name: &str) -> Option<&'a FlagSpec> {
        self.specs.iter().find(|spec| spec.name == name)
    }

    /// Finds a flag by shorthand character.
    pub fn lookup_short(&self, short: char) -> Option<&'a FlagSpec> {
        self.specs.iter().find(|spec| spec.short == Some(short))
    }
}

/// Filesystem seam used while loading configuration files.
pub trait ConfigFs {
    /// Resolves `path` against the working directory, cleaning `.` and `..`.
    fn resolve(&self, path: &Path) -> PathBuf;

    /// Reads a file as UTF-8 text, returning `None` when it cannot be read.
    fn read_to_string(&self, path: &Path) -> Option<String>;

    /// Reports whether two paths refer to the same existing file.
    fn same_file(&self, a: &Path, b: &Path) -> bool;

    /// Resolves symlinks for an existing path (`filepath.EvalSymlinks`).
    fn canonicalize(&self, path: &Path) -> Option<PathBuf>;
}

/// Standard-library filesystem implementation rooted at an explicit working
/// directory.
#[derive(Debug, Clone)]
pub struct StdFs {
    cwd: PathBuf,
}

impl StdFs {
    /// Creates a filesystem rooted at `cwd`; relative paths are resolved
    /// against it.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        let cwd = if cwd.is_absolute() {
            lexical_clean(&cwd)
        } else {
            let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            lexical_clean(&base.join(cwd))
        };
        Self { cwd }
    }

    /// Creates a filesystem rooted at the process working directory.
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error when the current directory cannot be
    /// determined.
    pub fn from_current_dir() -> std::io::Result<Self> {
        let cwd = std::env::current_dir()?;
        Ok(Self {
            cwd: lexical_clean(&cwd),
        })
    }
}

impl ConfigFs for StdFs {
    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            lexical_clean(path)
        } else {
            lexical_clean(&self.cwd.join(path))
        }
    }

    fn read_to_string(&self, path: &Path) -> Option<String> {
        std::fs::read(self.resolve(path))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        let (Some(a), Some(b)) = (self.canonicalize(a), self.canonicalize(b)) else {
            return false;
        };
        a == b
    }

    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(self.resolve(path)).ok()
    }
}

/// Warning produced while loading configuration files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActrcWarning {
    /// A line in an untrusted project `.actrc` was rejected.
    IgnoredProjectLine {
        /// Trimmed line text.
        line: String,
        /// Absolute path of the project file.
        file: PathBuf,
        /// Why the line was rejected.
        reason: ProjectLineRejection,
    },
    /// At least one line of the project file was ignored; the whole file is
    /// restricted.
    ProjectFileRestricted {
        /// Absolute path of the project file.
        file: PathBuf,
    },
}

/// Reason a project `.actrc` line was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectLineRejection {
    /// Unknown flag or a flag outside the project allowlist.
    FlagNotAllowed,
    /// A platform override that selects host execution.
    SelfHostedPlatform,
    /// An env/var/input assignment without `=`.
    HostEnvironmentValue,
    /// A path that is absolute, contains `..`, or is otherwise non-local.
    PathOutsideProject,
    /// A path that resolves through symlinks outside the project directory.
    PathResolvesOutsideProject,
    /// A value-taking flag with no value on the same line.
    FlagNeedsValue,
    /// Extra tokens followed the flag on the same line.
    UnexpectedToken(String),
    /// A boolean value that is not a valid Go boolean literal.
    BooleanValue,
    /// A shorthand cluster included a flag that takes a value.
    ClusteredValueFlag,
}

/// Result of loading configuration files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadedActrc {
    /// Merged argument list (config files first, then CLI arguments).
    pub args: Vec<String>,
    /// Structured warnings to present to the user.
    pub warnings: Vec<ActrcWarning>,
}

/// Which validation applies to a flag allowed in an untrusted project file.
enum ProjectCheck {
    None,
    Platform,
    Assignment,
    LocalPath,
}

// Mirrors projectActrcFlags in cmd/actrc.go:26-61 @9ae6f10.
const PROJECT_ACTRC_FLAGS: &[(&str, ProjectCheck)] = &[
    ("platform", ProjectCheck::Platform),
    ("env", ProjectCheck::Assignment),
    ("var", ProjectCheck::Assignment),
    ("input", ProjectCheck::Assignment),
    ("matrix", ProjectCheck::None),
    ("actor", ProjectCheck::None),
    ("defaultbranch", ProjectCheck::None),
    ("detect-event", ProjectCheck::None),
    ("eventpath", ProjectCheck::LocalPath),
    ("workflows", ProjectCheck::LocalPath),
    ("no-recurse", ProjectCheck::None),
    ("job", ProjectCheck::None),
    ("remote-name", ProjectCheck::None),
    ("pull", ProjectCheck::None),
    ("rebuild", ProjectCheck::None),
    ("reuse", ProjectCheck::None),
    ("rm", ProjectCheck::None),
    ("bind", ProjectCheck::None),
    ("use-gitignore", ProjectCheck::None),
    ("container-architecture", ProjectCheck::None),
    ("json", ProjectCheck::None),
    ("log-prefix-job-id", ProjectCheck::None),
    ("quiet", ProjectCheck::None),
    ("verbose", ProjectCheck::None),
    ("strict", ProjectCheck::None),
    ("validate", ProjectCheck::None),
    ("concurrent-jobs", ProjectCheck::None),
    ("no-skip-checkout", ProjectCheck::None),
    ("use-new-action-cache", ProjectCheck::None),
    ("action-offline-mode", ProjectCheck::None),
    ("secret-file", ProjectCheck::LocalPath),
    ("var-file", ProjectCheck::LocalPath),
    ("env-file", ProjectCheck::LocalPath),
    ("input-file", ProjectCheck::LocalPath),
];

/// Reads a user config file or a trusted project file.
///
/// Mirrors `readArgsFile` in `cmd/root.go:274-298` @9ae6f10: every line is
/// trimmed (Unicode whitespace) and environment-expanded; when `split` is
/// true, a line starting with `-` is split at its first ASCII whitespace into
/// at most two arguments. When `split` is false every expanded line is kept.
pub fn read_args_file<F>(content: &str, split: bool, lookup: &F) -> Vec<String>
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    let mut args = Vec::new();
    for raw in content.lines() {
        let arg = expand_env(raw.trim(), lookup);
        if arg.starts_with('-') && split {
            match split_first_space(&arg) {
                Some((head, tail)) => {
                    args.push(head.to_owned());
                    args.push(tail.to_owned());
                }
                None => args.push(arg),
            }
        } else if !split {
            args.push(arg);
        }
    }
    args
}

/// Loads user config files followed by the project `.actrc` and CLI arguments.
///
/// Mirrors `actrcArgs` in `cmd/actrc.go:106-119` @9ae6f10. A project file that
/// is the same file as one of `user_files` is skipped because it was already
/// loaded as user config. The project file is trusted only when
/// `--trust-project-actrc` (possibly `=false`) in the already-loaded user
/// arguments or `cli_args` evaluates to true.
pub fn actrc_args<F>(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    user_files: &[PathBuf],
    project_file: &Path,
    cli_args: &[String],
    lookup: &F,
) -> LoadedActrc
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    let mut loaded = LoadedActrc::default();
    for file in user_files {
        if let Some(content) = fs.read_to_string(file) {
            loaded.args.extend(read_args_file(&content, true, lookup));
        }
    }
    if !is_user_config_file(fs, project_file, user_files) {
        let trusted = {
            let mut probe = loaded.args.clone();
            probe.extend(cli_args.iter().cloned());
            trust_project_actrc(&probe)
        };
        if trusted {
            if let Some(content) = fs.read_to_string(project_file) {
                loaded.args.extend(read_args_file(&content, true, lookup));
            }
        } else {
            let project = read_project_args_file(table, fs, project_file);
            loaded.args.extend(project.args);
            loaded.warnings.extend(project.warnings);
        }
    }
    loaded.args.extend(cli_args.iter().cloned());
    loaded
}

/// Parses `--trust-project-actrc[=BOOL]` occurrences in order.
///
/// Mirrors `trustProjectActrc` in `cmd/actrc.go:136-148` @9ae6f10: a bare
/// flag sets trust to true, `=BOOL` assigns only when Go's `strconv.ParseBool`
/// accepts the value, and the last effective occurrence wins.
pub fn trust_project_actrc(args: &[String]) -> bool {
    let mut trust = false;
    for arg in args {
        if arg == "--trust-project-actrc" {
            trust = true;
        } else if let Some(value) = arg.strip_prefix("--trust-project-actrc=")
            && let Some(parsed) = parse_go_bool(value)
        {
            trust = parsed;
        }
    }
    trust
}

/// Parses a Go `strconv.ParseBool` literal.
fn parse_go_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn is_user_config_file(fs: &dyn ConfigFs, file: &Path, user_files: &[PathBuf]) -> bool {
    user_files.iter().any(|user| fs.same_file(file, user))
}

/// Reads an untrusted project `.actrc` keeping only allowlisted lines.
///
/// Mirrors `readProjectArgsFile` in `cmd/actrc.go:152-180` @9ae6f10. Lines
/// that do not start with `-` (including comments and blanks) are skipped.
/// Environment variables are never expanded.
pub fn read_project_args_file(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    project_file: &Path,
) -> LoadedActrc {
    let mut loaded = LoadedActrc::default();
    let Some(content) = fs.read_to_string(project_file) else {
        return loaded;
    };
    let abs_file = fs.resolve(project_file);
    let mut ignored = false;
    for raw in content.lines() {
        let line = raw.trim();
        if !line.starts_with('-') {
            continue;
        }
        match parse_project_line(table, fs, line) {
            Ok(parsed) => loaded.args.extend(parsed),
            Err(reason) => {
                loaded.warnings.push(ActrcWarning::IgnoredProjectLine {
                    line: line.to_owned(),
                    file: abs_file.clone(),
                    reason,
                });
                ignored = true;
            }
        }
    }
    if ignored {
        loaded
            .warnings
            .push(ActrcWarning::ProjectFileRestricted { file: abs_file });
    }
    loaded
}

fn parse_project_line(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    line: &str,
) -> Result<Vec<String>, ProjectLineRejection> {
    let (tok, rest, has_rest) = cut_actrc_field(line);
    if tok.starts_with("--") {
        parse_long_project_flag(table, fs, tok, rest, has_rest)
    } else if tok.starts_with('-') {
        parse_short_project_flag(table, fs, tok, rest, has_rest)
    } else {
        Err(ProjectLineRejection::FlagNotAllowed)
    }
}

fn cut_actrc_field(line: &str) -> (&str, &str, bool) {
    let line = line.trim();
    match split_first_space(line) {
        None => {
            if line.is_empty() {
                ("", "", false)
            } else {
                (line, "", false)
            }
        }
        Some((tok, after)) => {
            let rest = after.trim();
            if rest.is_empty() {
                (tok, "", false)
            } else {
                (tok, rest, true)
            }
        }
    }
}

/// Splits at the first ASCII whitespace byte, matching Go regexp `\s`
/// (`[ \t\n\f\r]`). Returns `None` when no such byte exists.
fn split_first_space(input: &str) -> Option<(&str, &str)> {
    input
        .bytes()
        .position(is_regexp_space)
        .map(|index| (&input[..index], &input[index + 1..]))
}

fn is_regexp_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

fn parse_long_project_flag(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    tok: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    let body = tok.strip_prefix("--").unwrap_or(tok);
    if body.is_empty() || body.starts_with('-') || body.starts_with('=') {
        return Err(ProjectLineRejection::FlagNotAllowed);
    }
    let (name, inline) = match body.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (body, None),
    };
    let Some(flag) = table.lookup_long(name) else {
        return Err(ProjectLineRejection::FlagNotAllowed);
    };
    if !flag.takes_value {
        return parse_bool_project_flag(table, fs, flag.name, inline, tok, rest, has_rest);
    }
    if let Some(inline) = inline {
        check_inline_project_value(inline, rest, has_rest)?;
        allow_project_flag(table, fs, name, inline)?;
        return Ok(vec![tok.to_owned()]);
    }
    let value = separate_project_value(rest, has_rest)?;
    allow_project_flag(table, fs, name, value)?;
    Ok(vec![format!("--{name}"), value.to_owned()])
}

fn parse_short_project_flag(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    tok: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    let body = tok.strip_prefix('-').unwrap_or(tok);
    if body.is_empty() || body.starts_with('-') {
        return Err(ProjectLineRejection::FlagNotAllowed);
    }
    let mut chars = body.chars();
    let Some(first) = chars.next() else {
        return Err(ProjectLineRejection::FlagNotAllowed);
    };
    let Some(flag) = table.lookup_short(first) else {
        return Err(ProjectLineRejection::FlagNotAllowed);
    };
    let tail = chars.as_str();
    if tail.is_empty() {
        return parse_short_bare(table, fs, flag, tok, rest, has_rest);
    }
    if let Some(inline) = tail.strip_prefix('=') {
        return parse_short_equals(table, fs, flag, tok, inline, rest, has_rest);
    }
    if flag.takes_value {
        return parse_short_attached(table, fs, flag, tok, tail, rest, has_rest);
    }
    if has_rest {
        return Err(ProjectLineRejection::UnexpectedToken(
            first_actrc_field(rest).to_owned(),
        ));
    }
    parse_bool_cluster(table, fs, body)
}

fn parse_short_bare(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    flag: &FlagSpec,
    tok: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    if !flag.takes_value {
        return parse_bool_project_flag(table, fs, flag.name, None, tok, rest, has_rest);
    }
    let value = separate_project_value(rest, has_rest)?;
    allow_project_flag(table, fs, flag.name, value)?;
    Ok(vec![tok.to_owned(), value.to_owned()])
}

fn parse_short_equals(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    flag: &FlagSpec,
    tok: &str,
    inline: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    if !flag.takes_value {
        return parse_bool_project_flag(table, fs, flag.name, Some(inline), tok, rest, has_rest);
    }
    check_inline_project_value(inline, rest, has_rest)?;
    allow_project_flag(table, fs, flag.name, inline)?;
    Ok(vec![tok.to_owned()])
}

fn parse_short_attached(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    flag: &FlagSpec,
    tok: &str,
    value: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    if has_rest {
        return Err(ProjectLineRejection::UnexpectedToken(
            first_actrc_field(rest).to_owned(),
        ));
    }
    allow_project_flag(table, fs, flag.name, value)?;
    Ok(vec![tok.to_owned()])
}

fn parse_bool_project_flag(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    name: &str,
    inline: Option<&str>,
    tok: &str,
    rest: &str,
    has_rest: bool,
) -> Result<Vec<String>, ProjectLineRejection> {
    if has_rest {
        return Err(ProjectLineRejection::UnexpectedToken(
            first_actrc_field(rest).to_owned(),
        ));
    }
    if let Some(inline) = inline
        && parse_go_bool(inline).is_none()
    {
        return Err(ProjectLineRejection::BooleanValue);
    }
    allow_project_flag(table, fs, name, "")?;
    Ok(vec![tok.to_owned()])
}

fn parse_bool_cluster(
    table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    body: &str,
) -> Result<Vec<String>, ProjectLineRejection> {
    let mut args = Vec::with_capacity(body.len());
    for short in body.chars() {
        let Some(flag) = table.lookup_short(short) else {
            return Err(ProjectLineRejection::FlagNotAllowed);
        };
        if flag.takes_value {
            return Err(ProjectLineRejection::ClusteredValueFlag);
        }
        allow_project_flag(table, fs, flag.name, "")?;
        args.push(format!("-{short}"));
    }
    Ok(args)
}

fn check_inline_project_value(
    value: &str,
    rest: &str,
    has_rest: bool,
) -> Result<(), ProjectLineRejection> {
    if has_rest {
        return Err(ProjectLineRejection::UnexpectedToken(
            first_actrc_field(rest).to_owned(),
        ));
    }
    if value.is_empty() {
        return Err(ProjectLineRejection::FlagNeedsValue);
    }
    Ok(())
}

fn separate_project_value(rest: &str, has_rest: bool) -> Result<&str, ProjectLineRejection> {
    if !has_rest {
        return Err(ProjectLineRejection::FlagNeedsValue);
    }
    if let Some(extra) = flag_like_field(rest) {
        return Err(ProjectLineRejection::UnexpectedToken(extra.to_owned()));
    }
    Ok(rest)
}

fn first_actrc_field(rest: &str) -> &str {
    rest.split(is_regexp_space_char)
        .find(|field| !field.is_empty())
        .unwrap_or(rest)
}

fn flag_like_field(rest: &str) -> Option<&str> {
    rest.split(is_regexp_space_char)
        .find(|field| !field.is_empty() && field.starts_with('-'))
}

fn is_regexp_space_char(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\u{000c}' | '\r')
}

fn allow_project_flag(
    _table: &FlagTable<'_>,
    fs: &dyn ConfigFs,
    name: &str,
    value: &str,
) -> Result<(), ProjectLineRejection> {
    let Some((_, check)) = PROJECT_ACTRC_FLAGS
        .iter()
        .find(|(allowed, _)| *allowed == name)
    else {
        return Err(ProjectLineRejection::FlagNotAllowed);
    };
    match check {
        ProjectCheck::None => Ok(()),
        ProjectCheck::Platform => check_platform(value),
        ProjectCheck::Assignment => check_assignment(value),
        ProjectCheck::LocalPath => check_local_path(fs, value),
    }
}

fn check_platform(value: &str) -> Result<(), ProjectLineRejection> {
    let image = value.split_once('=').map(|(_, image)| image).unwrap_or("");
    if is_host_platform(image) {
        Err(ProjectLineRejection::SelfHostedPlatform)
    } else {
        Ok(())
    }
}

fn check_assignment(value: &str) -> Result<(), ProjectLineRejection> {
    if value.contains('=') {
        Ok(())
    } else {
        Err(ProjectLineRejection::HostEnvironmentValue)
    }
}

fn check_local_path(fs: &dyn ConfigFs, value: &str) -> Result<(), ProjectLineRejection> {
    let path = Path::new(value);
    if !is_local_path(path) {
        return Err(ProjectLineRejection::PathOutsideProject);
    }
    if escapes_workdir(fs, Path::new("."), path) {
        return Err(ProjectLineRejection::PathResolvesOutsideProject);
    }
    Ok(())
}

/// Reports whether `path` is lexically local: relative, non-empty, and not
/// escaping upward (`filepath.IsLocal` semantics).
///
/// Mirrors Go `filepath.IsLocal` used by `checkLocalPath` in
/// `cmd/actrc.go:93` @9ae6f10.
pub fn is_local_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        let text = path.as_os_str().to_string_lossy();
        if text.starts_with('\\') || text.starts_with('/') {
            return false;
        }
        if text
            .chars()
            .any(|ch| matches!(ch, ':' | '*' | '?' | '"' | '<' | '>' | '|') || (ch as u32) < 0x20)
        {
            return false;
        }
        for component in path.components() {
            if let Component::Normal(name) = component
                && is_windows_reserved_name(&name.to_string_lossy())
            {
                return false;
            }
        }
    }
    let mut depth: usize = 0;
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            Component::Normal(_) => depth += 1,
            Component::Prefix(_) | Component::RootDir => return false,
        }
    }
    depth > 0
}

#[cfg(windows)]
fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && (b'1'..=b'9').contains(&bytes[3])
}

/// Reports whether `path` resolves through symlinks to outside `workdir`.
///
/// Mirrors `escapesWorkdir` in `cmd/project_files.go:12-37` @9ae6f10: paths
/// that are already outside lexically or do not exist return false; a
/// nonexistent workdir after `path` resolved is treated as escaping.
fn escapes_workdir(fs: &dyn ConfigFs, workdir: &Path, path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let abs_workdir = fs.resolve(workdir);
    let abs_path = fs.resolve(path);
    let Some(rel) = relative_path(&abs_workdir, &abs_path) else {
        return false;
    };
    if !is_local_path(&rel) {
        return false;
    }
    let Some(real_path) = fs.canonicalize(&abs_path) else {
        return false;
    };
    let Some(real_workdir) = fs.canonicalize(&abs_workdir) else {
        return true;
    };
    match relative_path(&real_workdir, &real_path) {
        Some(rel) => !is_local_path(&rel),
        None => true,
    }
}

fn relative_path(base: &Path, target: &Path) -> Option<PathBuf> {
    let base_components: Vec<Component<'_>> = base.components().collect();
    let target_components: Vec<Component<'_>> = target.components().collect();
    let mut common = 0;
    while common < base_components.len()
        && common < target_components.len()
        && base_components[common] == target_components[common]
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..base_components.len() {
        rel.push("..");
    }
    for component in &target_components[common..] {
        rel.push(component.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(rel)
    }
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    // Above a root or prefix: stay at the root, like
                    // Go filepath.Clean.
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
