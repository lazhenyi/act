//! Default configuration and cache locations.
//!
//! Path computation is split into pure functions that accept environment
//! lookups and an explicit OS discriminant, so tests can cover Windows and
//! Unix layouts on any host.

use std::path::{Path, PathBuf};

/// Operating-system family used to pick platform-specific default folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformOs {
    /// Windows (`%LOCALAPPDATA%` for config).
    Windows,
    /// macOS (`~/Library/Application Support` for config).
    MacOs,
    /// Linux and other Unix-like systems (`$XDG_CONFIG_HOME` / `~/.config`).
    Unix,
}

impl PlatformOs {
    /// The family of the OS this binary was compiled for.
    pub const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else {
        Self::Unix
    };
}

/// Returns the user home directory derived from environment variables.
///
/// On Windows this prefers `USERPROFILE` and falls back to `HOMEDRIVE` plus
/// `HOMEPATH`; on Unix-like systems it reads `HOME`.
pub fn user_home_dir<F>(os: PlatformOs, lookup: &F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    match os {
        PlatformOs::Windows => {
            if let Some(profile) = lookup("USERPROFILE").filter(|v| !v.is_empty()) {
                return Some(PathBuf::from(profile));
            }
            let drive = lookup("HOMEDRIVE").filter(|v| !v.is_empty())?;
            let path = lookup("HOMEPATH").filter(|v| !v.is_empty())?;
            Some(PathBuf::from(format!("{drive}{path}")))
        }
        PlatformOs::MacOs | PlatformOs::Unix => {
            lookup("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        }
    }
}

/// Returns the base directory for user configuration files.
///
/// An absolute `XDG_CONFIG_HOME` wins on every platform; relative values are
/// ignored as required by the XDG spec.
pub fn config_home_dir<F>(os: PlatformOs, home: &Path, lookup: &F) -> PathBuf
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    if let Some(xdg) = lookup("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(xdg);
        if is_absolute_for_os(os, &candidate) {
            return candidate;
        }
    }
    match os {
        PlatformOs::Windows => lookup("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local")),
        PlatformOs::MacOs => home.join("Library").join("Application Support"),
        PlatformOs::Unix => home.join(".config"),
    }
}

fn is_absolute_for_os(os: PlatformOs, path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    match os {
        PlatformOs::Windows => {
            let text = path.to_string_lossy();
            let bytes = text.as_bytes();
            let drive_absolute = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/');
            drive_absolute || text.starts_with(r"\\") || text.starts_with("//")
        }
        PlatformOs::MacOs | PlatformOs::Unix => path.to_string_lossy().starts_with('/'),
    }
}

/// Returns the base cache directory used by `act` defaults.
///
/// Uses `XDG_CACHE_HOME` when non-empty, otherwise `~/.cache`, including on
/// Windows.
pub fn cache_home_dir<F>(home: &Path, lookup: &F) -> PathBuf
where
    F: Fn(&str) -> Option<String> + ?Sized,
{
    match lookup("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => home.join(".cache"),
    }
}

/// Returns configuration file locations in load order.
///
/// The order is the XDG config file, the `.actrc` in the home directory, and
/// the `.actrc` in the invocation directory. When no platform config home can
/// be resolved, the XDG slot falls back to the home file.
pub fn config_locations(home: &Path, config_home: Option<&Path>) -> [PathBuf; 3] {
    let home_file = home.join(".actrc");
    let spec_file = match config_home {
        Some(base) => base.join("act").join("actrc"),
        None => home_file.clone(),
    };
    [spec_file, home_file, PathBuf::from(".actrc")]
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::{PlatformOs, cache_home_dir, config_home_dir, config_locations, user_home_dir};

    fn lookup_from(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn config_locations_follow_go_order() {
        let home = Path::new("/home/u");
        let config_home = home.join(".config");
        let locations = config_locations(home, Some(&config_home));
        assert_eq!(
            locations,
            [
                config_home.join("act").join("actrc"),
                home.join(".actrc"),
                PathBuf::from(".actrc"),
            ]
        );
    }

    #[test]
    fn config_locations_fall_back_to_home_file_without_config_home() {
        let home = Path::new("/home/u");
        let locations = config_locations(home, None);
        assert_eq!(locations[0], home.join(".actrc"));
        assert_eq!(locations[1], home.join(".actrc"));
        assert_eq!(locations[2], PathBuf::from(".actrc"));
    }

    #[test]
    fn windows_config_uses_local_app_data() {
        let home = Path::new(r"C:\Users\u");
        let local = home.join("AppData").join("Local");
        let local_text = local.to_string_lossy().into_owned();
        let env = lookup_from(&[("LOCALAPPDATA", &local_text)]);
        let got = config_home_dir(PlatformOs::Windows, home, &|k| env.get(k).cloned());
        assert_eq!(got, local);
    }

    #[test]
    fn windows_config_ignores_relative_xdg_but_honours_absolute() {
        let home = Path::new(r"C:\Users\u");
        let local = home.join("AppData").join("Local");
        let env = lookup_from(&[("XDG_CONFIG_HOME", "relative")]);
        let got = config_home_dir(PlatformOs::Windows, home, &|k| env.get(k).cloned());
        assert_eq!(got, local);

        let env = lookup_from(&[("XDG_CONFIG_HOME", r"D:\xdg")]);
        let got = config_home_dir(PlatformOs::Windows, home, &|k| env.get(k).cloned());
        assert_eq!(got, PathBuf::from(r"D:\xdg"));
    }

    #[test]
    fn unix_config_uses_xdg_config_home() {
        let home = std::env::current_dir().expect("cwd").join("home-fixture");
        let xdg = std::env::current_dir().expect("cwd").join("xdg-fixture");
        let xdg_text = xdg.to_string_lossy().into_owned();
        let env = lookup_from(&[("XDG_CONFIG_HOME", &xdg_text)]);
        let got = config_home_dir(PlatformOs::Unix, &home, &|k| env.get(k).cloned());
        assert_eq!(got, xdg);

        let empty = lookup_from(&[]);
        let got = config_home_dir(PlatformOs::Unix, &home, &|k| empty.get(k).cloned());
        assert_eq!(got, home.join(".config"));
    }

    #[test]
    fn cache_home_prefers_xdg_cache_home() {
        let env = lookup_from(&[("XDG_CACHE_HOME", "/custom/cache")]);
        assert_eq!(
            cache_home_dir(Path::new("/home/u"), &|k| env.get(k).cloned()),
            PathBuf::from("/custom/cache")
        );
        let empty = lookup_from(&[]);
        assert_eq!(
            cache_home_dir(Path::new("/home/u"), &|k| empty.get(k).cloned()),
            PathBuf::from("/home/u/.cache")
        );
    }

    #[test]
    fn user_home_reads_platform_variables() {
        let env = lookup_from(&[("HOME", "/home/u")]);
        assert_eq!(
            user_home_dir(PlatformOs::Unix, &|k| env.get(k).cloned()),
            Some(PathBuf::from("/home/u"))
        );
        let env = lookup_from(&[("USERPROFILE", r"C:\Users\u")]);
        assert_eq!(
            user_home_dir(PlatformOs::Windows, &|k| env.get(k).cloned()),
            Some(PathBuf::from(r"C:\Users\u"))
        );
        let env = lookup_from(&[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\u")]);
        assert_eq!(
            user_home_dir(PlatformOs::Windows, &|k| env.get(k).cloned()),
            Some(PathBuf::from(r"C:\Users\u"))
        );
    }
}
