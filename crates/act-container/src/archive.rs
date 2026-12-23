//! Tar archive helpers and container env-file parsing.
//!
//! Ports the archive-building parts of `Copy`/`CopyTarStream` and
//! `parse_env_file.go` from `pkg/container/` so the runtime port can move files
//! and read container env files without leaking archive details to callers.

use std::io::Read;

use crate::error::ContainerError;
use crate::types::FileEntry;

/// Builds a tar archive from file entries, mirroring `copyContent` in
/// `pkg/container/docker_run.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::Io`] when tar header or content writing fails.
pub fn tar_archive_from_entries(
    entries: &[FileEntry],
    uid: i64,
    gid: i64,
) -> Result<Vec<u8>, ContainerError> {
    let mut builder = tar::Builder::new(Vec::new());
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        header.set_path_absolute(&entry.name).map_err(|err| {
            ContainerError::invalid_argument(format!(
                "invalid archive path {:?}: {err}",
                entry.name
            ))
        })?;
        header.set_mode(entry.mode);
        header.set_size(entry.body.len() as u64);
        header.set_uid(uid as u64);
        header.set_gid(gid as u64);
        header.set_cksum();
        builder
            .append(&header, entry.body.as_slice())
            .map_err(|err| ContainerError::io("write tar entry", err))?;
    }
    builder
        .into_inner()
        .map_err(|err| ContainerError::io("finish tar archive", err))
}

/// Builds the single-directory tar archive that creates `path` before content
/// is copied, mirroring the mkdir step of `CopyTarStream` in
/// `pkg/container/docker_run.go @9ae6f10`.
///
/// # Errors
///
/// Returns [`ContainerError::InvalidArgument`] for a path tar cannot encode
/// and [`ContainerError::Io`] for archive write failures.
pub fn dir_tar_archive(path: &str) -> Result<Vec<u8>, ContainerError> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_path_absolute(path).map_err(|err| {
        ContainerError::invalid_argument(format!("invalid archive directory {path:?}: {err}"))
    })?;
    header.set_mode(0o777);
    header.set_size(0);
    header.set_entry_type(tar::EntryType::Directory);
    header.set_cksum();
    builder
        .append(&header, std::io::empty())
        .map_err(|err| ContainerError::io("write directory tar entry", err))?;
    builder
        .into_inner()
        .map_err(|err| ContainerError::io("finish directory tar archive", err))
}

/// Reads the first regular file from a tar archive as raw bytes.
///
/// # Errors
///
/// Returns [`ContainerError::Io`] when the archive is malformed or empty.
pub fn read_first_file_bytes_from_tar(archive: &[u8]) -> Result<Vec<u8>, ContainerError> {
    let mut tar = tar::Archive::new(archive);
    let mut entries = tar
        .entries()
        .map_err(|err| ContainerError::io("read container archive", err))?;
    let entry = entries
        .next()
        .ok_or_else(|| ContainerError::invalid_argument("container archive has no entries"))?
        .map_err(|err| ContainerError::io("read container archive entry", err))?;
    let mut bytes = Vec::new();
    let mut entry = entry;
    entry
        .read_to_end(&mut bytes)
        .map_err(|err| ContainerError::io("read container archive entry", err))?;
    Ok(bytes)
}

/// Reads the first regular file from a tar archive as UTF-8 text.
///
/// # Errors
///
/// Returns [`ContainerError::Io`] when the archive is malformed or empty and
/// [`ContainerError::InvalidArgument`] when the file is not valid UTF-8.
pub fn read_first_file_from_tar(archive: &[u8]) -> Result<String, ContainerError> {
    let mut tar = tar::Archive::new(archive);
    let mut entries = tar
        .entries()
        .map_err(|err| ContainerError::io("read container archive", err))?;
    let entry = entries
        .next()
        .ok_or_else(|| ContainerError::invalid_argument("container archive has no entries"))?
        .map_err(|err| ContainerError::io("read container archive entry", err))?;
    let mut bytes = Vec::new();
    let mut entry = entry;
    entry
        .read_to_end(&mut bytes)
        .map_err(|err| ContainerError::io("read container archive entry", err))?;
    String::from_utf8(bytes).map_err(|err| {
        ContainerError::invalid_argument(format!("archive entry is not UTF-8: {err}"))
    })
}

/// Parses a container env file's content into key/value pairs.
///
/// Mirrors `parse_env_file.go` in `pkg/container/`: supports `KEY=VALUE` lines,
/// PowerShell multi-line `KEY<<DELIMITER` blocks, and a UTF-8 BOM on the first
/// line.
///
/// # Errors
///
/// Returns [`ContainerError::InvalidArgument`] for malformed lines or a
/// missing multi-line delimiter.
pub fn parse_env_file(content: &str) -> Result<Vec<(String, String)>, ContainerError> {
    let mut lines = content
        .split_terminator('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    let mut pairs = Vec::new();
    let mut first_line = true;
    while let Some(raw_line) = lines.next() {
        let line = if first_line {
            first_line = false;
            raw_line.strip_prefix('\u{feff}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let single = line.find('=');
        let multi = line.find("<<");
        if let Some(index) = single
            && multi.is_none_or(|multi_index| index < multi_index)
        {
            pairs.push((line[..index].to_owned(), line[index + 1..].to_owned()));
            continue;
        }
        if let Some(index) = multi {
            let delimiter = &line[index + 2..];
            let mut value = String::new();
            let mut found = false;
            for next in lines.by_ref() {
                if next == delimiter {
                    found = true;
                    break;
                }
                if !value.is_empty() {
                    value.push('\n');
                }
                value.push_str(next);
            }
            if !found {
                return Err(ContainerError::invalid_argument(format!(
                    "invalid format delimiter '{delimiter}' not found before end of file"
                )));
            }
            pairs.push((line[..index].to_owned(), value));
            continue;
        }
        return Err(ContainerError::invalid_argument(format!(
            "invalid format '{line}', expected a line with '=' or '<<'"
        )));
    }
    Ok(pairs)
}

/// Applies parsed env pairs to a map, mirroring `parseEnvFile` mutation.
pub fn apply_env_pairs(
    env: &mut std::collections::BTreeMap<String, String>,
    pairs: impl IntoIterator<Item = (String, String)>,
) {
    for (key, value) in pairs {
        env.insert(key, value);
    }
}

/// Reads an env file archive and applies its values to `env`.
///
/// Mirrors `UpdateFromEnv`/`parseEnvFile`: a missing archive or malformed
/// archive is reported by the runtime; only the first archive entry is read.
///
/// # Errors
///
/// Propagates archive extraction and env-file parse errors.
pub fn update_env_from_archive(
    env: &mut std::collections::BTreeMap<String, String>,
    archive: &[u8],
) -> Result<(), ContainerError> {
    let content = read_first_file_from_tar(archive)?;
    let pairs = parse_env_file(&content)?;
    apply_env_pairs(env, pairs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn tar_entries_roundtrip() {
        let entries = vec![
            FileEntry::new("hello.txt", 0o644, b"hello".to_vec()),
            FileEntry::new("dir/nested.sh", 0o755, b"#!/bin/sh\n".to_vec()),
        ];
        let archive = tar_archive_from_entries(&entries, 1000, 1000).unwrap();
        let mut ar = tar::Archive::new(archive.as_slice());
        let mut found = BTreeMap::new();
        for entry in ar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            let mut body = String::new();
            entry.read_to_string(&mut body).unwrap();
            found.insert(path, body);
        }
        assert_eq!(found.get("hello.txt").map(String::as_str), Some("hello"));
        assert_eq!(
            found.get("dir/nested.sh").map(String::as_str),
            Some("#!/bin/sh\n")
        );
    }

    #[test]
    fn dir_tar_contains_directory_entry() {
        let archive = dir_tar_archive("/var/run/act").unwrap();
        let mut ar = tar::Archive::new(archive.as_slice());
        let mut entries = ar.entries().unwrap();
        let entry = entries.next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().to_string_lossy(), "/var/run/act");
        assert!(entry.header().entry_type().is_dir());
    }

    #[test]
    fn parse_env_file_mirrors_go_rules() {
        let content = "FOO=bar\nPATH=/usr/bin:/bin\nEMPTY=\n";
        let pairs = parse_env_file(content).unwrap();
        assert_eq!(
            pairs,
            vec![
                ("FOO".into(), "bar".into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("EMPTY".into(), String::new()),
            ]
        );

        let multiline = "MULTI<<EOF\nline1\nline2\nEOF\nAFTER=1\n";
        let pairs = parse_env_file(multiline).unwrap();
        assert_eq!(
            pairs,
            vec![
                ("MULTI".into(), "line1\nline2".into()),
                ("AFTER".into(), "1".into()),
            ]
        );

        let bom = "\u{feff}FOO=BAR\r\nBAZ=QUX\r\n";
        assert_eq!(
            parse_env_file(bom).unwrap(),
            vec![("FOO".into(), "BAR".into()), ("BAZ".into(), "QUX".into())]
        );

        let err = parse_env_file("MULTI<<EOF\nline\n").unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid format delimiter 'EOF' not found before end of file")
        );
        let err = parse_env_file("NOT_AN_ASSIGNMENT\n").unwrap_err();
        assert!(err.to_string().contains("expected a line with '=' or '<<'"));
    }

    #[test]
    fn env_archive_updates_map() {
        let archive = tar_archive_from_entries(
            &[FileEntry::new(
                "env",
                0o644,
                b"A=1\nB<<END\nx\ny\nEND\n".to_vec(),
            )],
            0,
            0,
        )
        .unwrap();
        let mut env = BTreeMap::new();
        env.insert("KEEP".into(), "yes".into());
        update_env_from_archive(&mut env, &archive).unwrap();
        assert_eq!(env.get("KEEP").map(String::as_str), Some("yes"));
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("x\ny"));
    }
}
