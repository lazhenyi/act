//! Hosting platform metadata shared by the CLI and runner.
//!
//! Gitea and Forgejo implement a GitHub Actions compatible workflow model, but
//! differ from GitHub in the API base path, workflow directory, platform
//! context name, and token environment variable. This module keeps those
//! differences as pure data so every crate derives addresses and names from a
//! single source of truth.

/// Hosting platform whose Actions-compatible workflows `act` runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Forge {
    /// GitHub (`github.com`) or GitHub Enterprise Server.
    #[default]
    GitHub,
    /// Gitea.
    Gitea,
    /// Forgejo.
    Forgejo,
}

impl Forge {
    /// Parses an explicit platform name (`github`, `gitea`, `forgejo`).
    ///
    /// Matching is ASCII case-insensitive. `auto` is resolved by the CLI
    /// through instance probing and is therefore not accepted here.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.eq_ignore_ascii_case("github") {
            Some(Self::GitHub)
        } else if value.eq_ignore_ascii_case("gitea") {
            Some(Self::Gitea)
        } else if value.eq_ignore_ascii_case("forgejo") {
            Some(Self::Forgejo)
        } else {
            None
        }
    }

    /// Returns the canonical lowercase name used by `--forge` and logs.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Gitea => "gitea",
            Self::Forgejo => "forgejo",
        }
    }

    /// Returns the default workflow directory relative to the repository root.
    ///
    /// Forgejo keeps compatibility with the legacy `.gitea` directory through
    /// [`Self::fallback_workflow_dirs`].
    #[must_use]
    pub fn workflow_dir(self) -> &'static str {
        match self {
            Self::GitHub => ".github/workflows",
            Self::Gitea => ".gitea/workflows",
            Self::Forgejo => ".forgejo/workflows",
        }
    }

    /// Returns workflow directories consulted, in order, when the primary
    /// directory does not exist.
    #[must_use]
    pub fn fallback_workflow_dirs(self) -> &'static [&'static str] {
        match self {
            Self::GitHub => &[],
            Self::Gitea => &[],
            Self::Forgejo => &[".gitea/workflows"],
        }
    }

    /// Returns the platform-specific context name, if any.
    #[must_use]
    pub fn context_name(self) -> Option<&'static str> {
        match self {
            Self::GitHub => None,
            Self::Gitea => Some("gitea"),
            Self::Forgejo => Some("forgejo"),
        }
    }

    /// Returns the platform-specific token environment variable, if any.
    #[must_use]
    pub fn token_env(self) -> Option<&'static str> {
        match self {
            Self::GitHub => None,
            Self::Gitea => Some("GITEA_TOKEN"),
            Self::Forgejo => Some("FORGEJO_TOKEN"),
        }
    }

    /// Derives the server base URL from the configured instance.
    ///
    /// The instance may be a bare host (or host:port) or already include a
    /// scheme; bare hosts default to HTTPS.
    #[must_use]
    pub fn server_url(self, instance: &str) -> String {
        let trimmed = instance.trim_end_matches('/');
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_owned()
        } else {
            format!("https://{trimmed}")
        }
    }

    /// Derives the API base URL from the configured instance.
    #[must_use]
    pub fn api_url(self, instance: &str) -> String {
        let server = self.server_url(instance);
        match self {
            Self::GitHub => {
                if instance_is_public_github(instance) {
                    "https://api.github.com".to_owned()
                } else {
                    format!("{server}/api/v3")
                }
            }
            Self::Gitea | Self::Forgejo => format!("{server}/api/v1"),
        }
    }

    /// Derives the GraphQL endpoint from the configured instance.
    ///
    /// Gitea and Forgejo expose GraphQL at the server root; GitHub serves it
    /// from a dedicated host or the GHES root.
    #[must_use]
    pub fn graphql_url(self, instance: &str) -> String {
        let server = self.server_url(instance);
        match self {
            Self::GitHub => {
                if instance_is_public_github(instance) {
                    "https://api.github.com/graphql".to_owned()
                } else {
                    format!("{server}/api/graphql")
                }
            }
            Self::Gitea | Self::Forgejo => format!("{server}/api/graphql"),
        }
    }
}

fn instance_is_public_github(instance: &str) -> bool {
    matches!(
        instance.trim_end_matches('/'),
        "github.com" | "https://github.com" | "http://github.com"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_forges() {
        assert_eq!(Forge::parse("GitHub"), Some(Forge::GitHub));
        assert_eq!(Forge::parse("gitea"), Some(Forge::Gitea));
        assert_eq!(Forge::parse("Forgejo"), Some(Forge::Forgejo));
        assert_eq!(Forge::parse("auto"), None);
        assert_eq!(Forge::parse(""), None);
    }

    #[test]
    fn github_addresses_match_existing_behavior() {
        let instance = "github.com";
        assert_eq!(Forge::GitHub.server_url(instance), "https://github.com");
        assert_eq!(Forge::GitHub.api_url(instance), "https://api.github.com");
        assert_eq!(
            Forge::GitHub.graphql_url(instance),
            "https://api.github.com/graphql"
        );
        let ghes = "ghe.example.com";
        assert_eq!(
            Forge::GitHub.api_url(ghes),
            "https://ghe.example.com/api/v3"
        );
        assert_eq!(
            Forge::GitHub.graphql_url(ghes),
            "https://ghe.example.com/api/graphql"
        );
    }

    #[test]
    fn gitea_and_forgejo_use_v1_api() {
        for forge in [Forge::Gitea, Forge::Forgejo] {
            assert_eq!(
                forge.server_url("git.example.com:3000"),
                "https://git.example.com:3000"
            );
            assert_eq!(
                forge.api_url("git.example.com:3000"),
                "https://git.example.com:3000/api/v1"
            );
            assert_eq!(
                forge.graphql_url("git.example.com"),
                "https://git.example.com/api/graphql"
            );
        }
        assert_eq!(
            Forge::Gitea.server_url("http://localhost:3000/"),
            "http://localhost:3000"
        );
    }

    #[test]
    fn workflow_dirs_and_token_env() {
        assert_eq!(Forge::GitHub.workflow_dir(), ".github/workflows");
        assert_eq!(Forge::Gitea.workflow_dir(), ".gitea/workflows");
        assert_eq!(Forge::Forgejo.workflow_dir(), ".forgejo/workflows");
        assert_eq!(
            Forge::Forgejo.fallback_workflow_dirs(),
            &[".gitea/workflows"]
        );
        assert_eq!(Forge::GitHub.context_name(), None);
        assert_eq!(Forge::Gitea.context_name(), Some("gitea"));
        assert_eq!(Forge::Forgejo.context_name(), Some("forgejo"));
        assert_eq!(Forge::Gitea.token_env(), Some("GITEA_TOKEN"));
        assert_eq!(Forge::Forgejo.token_env(), Some("FORGEJO_TOKEN"));
    }
}
