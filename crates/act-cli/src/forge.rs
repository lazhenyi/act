//! Platform selection and workflow-directory resolution for self-hosted forges.
//!
//! The runner itself stays network-free: probing a Gitea/Forgejo instance to
//! resolve `--forge auto` and locating the platform workflow directory happen
//! here in the composition root.

use std::path::{Path, PathBuf};
use std::time::Duration;

use act_core::config::forge::Forge;
use clap::ArgMatches;
use clap::parser::ValueSource;

use crate::error::CliError;
use crate::logging::RootLogger;
use crate::options::get_string;
use crate::project_files::resolve_input_path;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves the effective platform from `--forge` and `--github-instance`.
///
/// # Errors
///
/// Returns [`CliError::Message`] when `--forge` names an unknown platform or
/// `auto` cannot probe the instance or identify it as Gitea/Forgejo.
pub(crate) fn resolve_forge(
    matches: &ArgMatches,
    logger: Option<&RootLogger>,
) -> Result<Forge, CliError> {
    let value = get_string(matches, "forge").unwrap_or_else(|| "github".to_owned());
    if !value.eq_ignore_ascii_case("auto") {
        return Forge::parse(&value).ok_or_else(|| {
            CliError::message(format!(
                "unsupported --forge value '{value}': expected github, gitea, forgejo, or auto"
            ))
        });
    }
    let instance = get_string(matches, "github-instance").unwrap_or_default();
    if instance == "github.com" || instance.ends_with("://github.com") {
        return Ok(Forge::GitHub);
    }
    if let Some(logger) = logger {
        logger.debug(format!("Probing forge platform at '{instance}'"));
    }
    let base = Forge::Gitea.server_url(&instance);
    let forge = detect_forge(&base).map_err(|error| {
        CliError::message(format!(
            "could not determine hosting platform for '{instance}': {error}; pass --forge github|gitea|forgejo"
        ))
    })?;
    if let Some(logger) = logger {
        logger.debug(format!("Detected hosting platform '{}'", forge.as_str()));
    }
    Ok(forge)
}

/// Resolves the workflow path, falling back to platform directories when the
/// user did not pass `--workflows`/`-W` explicitly.
pub(crate) fn resolve_workflow_path(matches: &ArgMatches, workdir: &Path, forge: Forge) -> PathBuf {
    let explicit = matches
        .value_source("workflows")
        .is_some_and(|source| source != ValueSource::DefaultValue);
    let requested = get_string(matches, "workflows").unwrap_or_default();
    if explicit || forge == Forge::GitHub {
        return resolve_input_path(workdir, &requested);
    }
    for dir in
        std::iter::once(forge.workflow_dir()).chain(forge.fallback_workflow_dirs().iter().copied())
    {
        let candidate = workdir.join(dir);
        if candidate.is_dir() {
            return candidate;
        }
    }
    workdir.join(forge.workflow_dir())
}

/// Probes `base` to distinguish Forgejo from Gitea.
///
/// Forgejo exposes `/api/forgejo/v1/version`; both answer `/api/v1/version`,
/// and a version string mentioning Forgejo also identifies it.
fn detect_forge(base: &str) -> Result<Forge, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let forgejo_url = format!("{base}/api/forgejo/v1/version");
    if let Ok(response) = client.get(&forgejo_url).send()
        && response.status().is_success()
    {
        return Ok(Forge::Forgejo);
    }
    let version_url = format!("{base}/api/v1/version");
    let response = client
        .get(&version_url)
        .send()
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "{version_url} returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let body = response.text().map_err(|error| error.to_string())?;
    Ok(forge_from_version_body(&body))
}

fn forge_from_version_body(body: &str) -> Forge {
    if body.to_ascii_lowercase().contains("forgejo") {
        Forge::Forgejo
    } else {
        Forge::Gitea
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_body_distinguishes_forges() {
        assert_eq!(
            forge_from_version_body(r#"{"version":"10.0.0+forgejo1"}"#),
            Forge::Forgejo
        );
        assert_eq!(
            forge_from_version_body(r#"{"version":"1.22.0"}"#),
            Forge::Gitea
        );
        assert_eq!(forge_from_version_body(""), Forge::Gitea);
    }
}
