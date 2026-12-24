//! Parsing helpers for remote storage flags and cache retention options.
//!
//! Backend-specific settings live in an external YAML or JSON string map so
//! credentials and endpoint details stay out of `.actrc` and command lines.
//! Durations accept `s`, `m`, `h`, `d`, and `w` units; sizes use binary
//! suffixes (`KiB`, `MiB`, `GiB`, ... or `K`, `M`, `G`, ...).

use std::collections::BTreeMap;
use std::path::Path;

use act_artifacts::{CacheRetention, StorageBackend, StorageConfig, TransferMode};

/// Builds a storage configuration from CLI flag strings.
pub(crate) fn storage_from_values(
    backend: &str,
    config_path: &str,
    mode: &str,
    prefix: &str,
) -> Result<StorageConfig, String> {
    let backend = backend
        .parse::<StorageBackend>()
        .map_err(|error| error.to_string())?;
    let mode = mode
        .parse::<TransferMode>()
        .map_err(|error| error.to_string())?;
    let options = load_options(config_path)?;
    Ok(StorageConfig {
        backend,
        prefix: prefix.to_owned(),
        mode,
        options,
    })
}

/// Builds cache retention and quota settings from CLI flag strings.
pub(crate) fn retention_from_values(
    max_size: &str,
    max_entries: i64,
    keep_used: &str,
    keep_unused: &str,
    keep_temp: &str,
    keep_old: &str,
    gc_interval: &str,
) -> Result<CacheRetention, String> {
    if max_entries < 0 {
        return Err("--cache-server-max-entries must not be negative".to_owned());
    }
    Ok(CacheRetention {
        max_size_bytes: parse_size_bytes(max_size)?,
        max_entries: usize::try_from(max_entries).unwrap_or(usize::MAX),
        keep_used_seconds: parse_duration_seconds(keep_used, "cache-server-keep-used", true)?,
        keep_unused_seconds: parse_duration_seconds(keep_unused, "cache-server-keep-unused", true)?,
        keep_temp_seconds: parse_duration_seconds(keep_temp, "cache-server-keep-temp", true)?,
        keep_old_seconds: parse_duration_seconds(keep_old, "cache-server-keep-old", true)?,
        gc_interval_seconds: u64::try_from(parse_duration_seconds(
            gc_interval,
            "cache-server-gc-interval",
            false,
        )?)
        .unwrap_or(u64::MAX),
    })
}

fn load_options(path: &str) -> Result<BTreeMap<String, String>, String> {
    if path.is_empty() {
        return Ok(BTreeMap::new());
    }
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("read storage config {path}: {error}"))?;
    let is_json = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    if is_json {
        serde_json::from_str(&content)
            .map_err(|error| format!("parse storage config {path}: {error}"))
    } else {
        act_workflow::yaml::parse_string_map_yaml(&content)
            .map_err(|error| format!("parse storage config {path}: {error}"))
    }
}

/// Parses a duration such as `5m`, `168h`, or `1h30m` into seconds.
pub(crate) fn parse_duration_seconds(
    input: &str,
    flag: &str,
    allow_zero: bool,
) -> Result<i64, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err(format!("--{flag}: duration is empty"));
    }
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut total: i64 = 0;
    while index < bytes.len() {
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if start == index {
            return Err(format!("--{flag}: invalid duration {input:?}"));
        }
        let number: i64 = text[start..index]
            .parse()
            .map_err(|_| format!("--{flag}: invalid duration {input:?}"))?;
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        let multiplier = match &text[unit_start..index] {
            "" | "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86_400,
            "w" => 604_800,
            other => {
                return Err(format!(
                    "--{flag}: unsupported duration unit {other:?} in {input:?}"
                ));
            }
        };
        total = total
            .checked_add(
                number
                    .checked_mul(multiplier)
                    .ok_or_else(|| format!("--{flag}: duration {input:?} is too large"))?,
            )
            .ok_or_else(|| format!("--{flag}: duration {input:?} is too large"))?;
    }
    if total == 0 && !allow_zero {
        return Err(format!("--{flag}: duration must be positive"));
    }
    Ok(total)
}

/// Parses a byte size such as `10GiB`, `512MiB`, or `0` into bytes.
pub(crate) fn parse_size_bytes(input: &str) -> Result<u64, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err("--cache-server-max-size: size is empty".to_owned());
    }
    let digits_end = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, suffix) = text.split_at(digits_end);
    if number.is_empty() {
        return Err(format!("--cache-server-max-size: invalid size {input:?}"));
    }
    let value: u64 = number
        .parse()
        .map_err(|_| format!("--cache-server-max-size: invalid size {input:?}"))?;
    let multiplier: u64 = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024u64.pow(4),
        other => {
            return Err(format!(
                "--cache-server-max-size: unsupported size suffix {other:?}"
            ));
        }
    };
    value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("--cache-server-max-size: size {input:?} is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parser_handles_units_and_compounds() {
        assert_eq!(parse_duration_seconds("5m", "x", false).unwrap(), 300);
        assert_eq!(parse_duration_seconds("1h30m", "x", false).unwrap(), 5400);
        assert_eq!(parse_duration_seconds("2d", "x", false).unwrap(), 172_800);
        assert_eq!(parse_duration_seconds("0", "x", true).unwrap(), 0);
        assert!(parse_duration_seconds("0", "x", false).is_err());
        assert!(parse_duration_seconds("5q", "x", false).is_err());
        assert!(parse_duration_seconds("", "x", false).is_err());
    }

    #[test]
    fn size_parser_handles_binary_suffixes() {
        assert_eq!(parse_size_bytes("0").unwrap(), 0);
        assert_eq!(parse_size_bytes("10GiB").unwrap(), 10 * 1024 * 1024 * 1024);
        assert_eq!(parse_size_bytes("512M").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size_bytes("1024").unwrap(), 1024);
        assert!(parse_size_bytes("10XB").is_err());
        assert!(parse_size_bytes("GiB").is_err());
    }

    #[test]
    fn storage_config_files_parse_yaml_and_json_maps() {
        let dir = tempfile::tempdir().expect("tempdir");
        let yaml = dir.path().join("s3.yml");
        std::fs::write(&yaml, "bucket: demo\nregion: us-east-1\n").expect("yaml");
        let yaml_config =
            storage_from_values("s3", yaml.to_str().unwrap(), "auto", "").expect("yaml config");
        assert_eq!(
            yaml_config.options.get("bucket").map(String::as_str),
            Some("demo")
        );
        let json = dir.path().join("oss.json");
        std::fs::write(
            &json,
            r#"{"bucket":"demo","endpoint":"https://oss.example"}"#,
        )
        .expect("json");
        let json_config =
            storage_from_values("oss", json.to_str().unwrap(), "gateway", "").expect("json config");
        assert_eq!(
            json_config.options.get("endpoint").map(String::as_str),
            Some("https://oss.example")
        );
        assert!(storage_from_values("s3", "/nonexistent/storage.yml", "auto", "").is_err());
    }

    #[test]
    fn storage_values_reject_unknown_backend_and_mode() {
        assert!(storage_from_values("bogus", "", "auto", "").is_err());
        assert!(storage_from_values("local", "", "bogus", "").is_err());
        let config = storage_from_values("s3", "", "auto", "/prefix/").unwrap();
        assert_eq!(config.backend, StorageBackend::S3);
        assert_eq!(config.mode, TransferMode::Auto);
        assert_eq!(config.prefix, "/prefix/");
    }
}
