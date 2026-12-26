//! Scalar option value parsing and conversion helpers.

use super::*;

// --- option value helpers ---

/// Converts `key=value` list entries into a map: entries without `=` map to an
/// empty value and later duplicates override earlier ones.
pub fn convert_kv_strings_to_map(values: &[String]) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for value in values {
        let (key, val) = match value.split_once('=') {
            Some((key, val)) => (key, val),
            None => (value.as_str(), ""),
        };
        result.insert(key.to_owned(), val.to_owned());
    }
    result
}

/// Parses `--log-opt` values for a logging driver.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when options are supplied for the
/// `none` logging driver.
pub fn parse_logging_opts(
    logging_driver: &str,
    logging_opts: &[String],
) -> Result<BTreeMap<String, String>, ContainerError> {
    let map = convert_kv_strings_to_map(logging_opts);
    if logging_driver == "none" && !logging_opts.is_empty() {
        return Err(ContainerError::Options(format!(
            "invalid logging opts for driver {logging_driver}"
        )));
    }
    Ok(map)
}

/// Validates and normalizes `--security-opt` values, reading seccomp profiles
/// through `read_file`.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for missing values, unreadable seccomp
/// profiles, or invalid seccomp JSON.
pub fn parse_security_opts_with_reader(
    security_opts: &[String],
    read_file: impl Fn(&str) -> io::Result<Vec<u8>>,
) -> Result<Vec<String>, ContainerError> {
    let mut result = Vec::with_capacity(security_opts.len());
    for opt in security_opts {
        let (k, v) = match opt.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => match opt.split_once(':') {
                Some((k, v)) => (k, Some(v)),
                None => (opt.as_str(), None),
            },
        };
        let has_value = v.is_some_and(|value| !value.is_empty());
        if (!has_value) && k != "no-new-privileges" {
            return Err(ContainerError::Options(format!(
                "invalid --security-opt: \"{opt}\""
            )));
        }
        if k == "seccomp" {
            let value = v.unwrap_or_default();
            match value {
                "builtin" | "unconfined" => result.push(opt.clone()),
                path => {
                    let bytes = read_file(path).map_err(|err| {
                        ContainerError::Options(format!(
                            "opening seccomp profile ({path}) failed: {err}"
                        ))
                    })?;
                    let value: serde_json::Value =
                        serde_json::from_slice(&bytes).map_err(|err| {
                            ContainerError::Options(format!(
                                "compacting json for seccomp profile ({path}) failed: {err}"
                            ))
                        })?;
                    let compact = serde_json::to_string(&value).map_err(|err| {
                        ContainerError::Options(format!(
                            "compacting json for seccomp profile ({path}) failed: {err}"
                        ))
                    })?;
                    result.push(format!("seccomp={compact}"));
                }
            }
        } else {
            result.push(opt.clone());
        }
    }
    Ok(result)
}

/// Validates and normalizes `--security-opt` values using the real filesystem.
///
/// # Errors
///
/// See [`parse_security_opts_with_reader`].
pub fn parse_security_opts(security_opts: &[String]) -> Result<Vec<String>, ContainerError> {
    parse_security_opts_with_reader(security_opts, |path| std::fs::read(path))
}

/// Separates `systempaths=unconfined` from the remaining security options.
///
/// `None` means the option was not present; `Some(vec![])` clears the daemon
/// defaults.
pub fn parse_system_paths(
    security_opts: Vec<String>,
) -> (Vec<String>, Option<Vec<String>>, Option<Vec<String>>) {
    let mut filtered = Vec::with_capacity(security_opts.len());
    let mut masked = None;
    let mut readonly = None;
    for opt in security_opts {
        if opt == "systempaths=unconfined" {
            masked = Some(Vec::new());
            readonly = Some(Vec::new());
        } else {
            filtered.push(opt);
        }
    }
    (filtered, masked, readonly)
}

/// Parses `--storage-opt` entries into a map.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] when an entry has no `=`.
pub fn parse_storage_opts(
    storage_opts: &[String],
) -> Result<BTreeMap<String, String>, ContainerError> {
    let mut map = BTreeMap::new();
    for option in storage_opts {
        let Some((k, v)) = option.split_once('=') else {
            return Err(ContainerError::Options("invalid storage option".to_owned()));
        };
        map.insert(k.to_owned(), v.to_owned());
    }
    Ok(map)
}

/// Converts advanced publish syntax (`target=...,published=...`) to standard
/// `published:target/protocol` notation.
///
/// # Errors
///
/// Returns [`ContainerError::Options`] for malformed `name=value` pairs.
pub fn convert_to_standard_notation(ports: &[String]) -> Result<Vec<String>, ContainerError> {
    let mut result = Vec::new();
    for publish in ports {
        if publish.contains('=') {
            let mut params: BTreeMap<&str, &str> = BTreeMap::new();
            params.insert("protocol", "tcp");
            for param in publish.split(',') {
                let Some((k, v)) = param.split_once('=') else {
                    return Err(ContainerError::Options(format!(
                        "invalid publish opts format (should be name=value but got '{param}')"
                    )));
                };
                if k.is_empty() {
                    return Err(ContainerError::Options(format!(
                        "invalid publish opts format (should be name=value but got '{param}')"
                    )));
                }
                params.insert(k, v);
            }
            result.push(format!(
                "{}:{}/{}",
                params.get("published").copied().unwrap_or(""),
                params.get("target").copied().unwrap_or(""),
                params.get("protocol").copied().unwrap_or("tcp")
            ));
        } else {
            result.push(publish.clone());
        }
    }
    Ok(result)
}
