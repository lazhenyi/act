//! Pure composition of job-scoped permissions.
//!
//! A local runner cannot mint a narrower GitHub token. It instead computes
//! the effective declaration, never elevates beyond a caller ceiling, and
//! uses the result to decide whether the configured token may be exposed.
use act_workflow::workflow::Permissions;
use std::collections::{BTreeMap, BTreeSet};
/// One permission access level.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    /// No access.
    #[default]
    None,
    /// Read-only access.
    Read,
    /// Read/write access.
    Write,
}
impl Access {
    fn parse(value: &str) -> Self {
        match value {
            "read" => Self::Read,
            "write" => Self::Write,
            _ => Self::None,
        }
    }
}
/// Effective permissions for one job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionSet {
    /// Access for scopes not listed explicitly.
    pub all: Access,
    /// Explicit per-scope access.
    pub scopes: BTreeMap<String, Access>,
}
impl PermissionSet {
    /// Parses a workflow or job `permissions` declaration.
    #[must_use]
    pub fn from_declaration(permissions: &Permissions) -> Self {
        match permissions {
            Permissions::Shorthand(value) => Self {
                all: Access::parse(value.strip_suffix("-all").unwrap_or(value)),
                scopes: BTreeMap::new(),
            },
            Permissions::Scopes(values) => Self {
                all: Access::None,
                scopes: values
                    .iter()
                    .map(|(scope, level)| (scope.clone(), Access::parse(level)))
                    .collect(),
            },
        }
    }
    /// Returns the effective access for `scope`.
    #[must_use]
    pub fn access(&self, scope: &str) -> Access {
        self.scopes.get(scope).copied().unwrap_or(self.all)
    }
    /// Returns true when at least one capability remains.
    #[must_use]
    pub fn allows_any(&self) -> bool {
        self.all != Access::None || self.scopes.values().any(|level| *level != Access::None)
    }
    /// Restricts this set to capabilities present in `ceiling`.
    #[must_use]
    pub fn intersect(&self, ceiling: &Self) -> Self {
        let scopes: BTreeSet<&String> = self.scopes.keys().chain(ceiling.scopes.keys()).collect();
        let mut restricted = BTreeMap::new();
        for scope in scopes {
            let access = self.access(scope).min(ceiling.access(scope));
            if access != Access::None {
                restricted.insert(scope.clone(), access);
            }
        }
        Self {
            all: self.all.min(ceiling.all),
            scopes: restricted,
        }
    }
}
/// Composes workflow and job declarations without elevating a caller ceiling.
///
/// `None` means no declaration exists at any level, which preserves the
/// runner's historical token behaviour. An explicit empty declaration yields
/// a [`PermissionSet`] with no capabilities.
#[must_use]
pub fn effective_permissions(
    workflow: Option<&Permissions>,
    job: Option<&Permissions>,
    ceiling: Option<&PermissionSet>,
) -> Option<PermissionSet> {
    let workflow_set = workflow.map(PermissionSet::from_declaration);
    let mut effective = match (workflow_set, job) {
        (Some(base), Some(job)) => Some(base.intersect(&PermissionSet::from_declaration(job))),
        (Some(base), None) => Some(base),
        (None, Some(job)) => Some(PermissionSet::from_declaration(job)),
        (None, None) => None,
    };
    if let Some(limit) = ceiling {
        effective = Some(match effective {
            Some(requested) => requested.intersect(limit),
            None => limit.clone(),
        });
    }
    effective
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(entries: &[(&str, &str)]) -> Permissions {
        Permissions::Scopes(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn declarations_compose_without_elevation() {
        let workflow = scopes(&[("contents", "read"), ("actions", "write")]);
        let job = scopes(&[("contents", "write"), ("packages", "read")]);
        let effective = effective_permissions(Some(&workflow), Some(&job), None).expect("set");
        assert_eq!(effective.access("contents"), Access::Read);
        assert_eq!(effective.access("actions"), Access::None);
        assert_eq!(effective.access("packages"), Access::None);

        let ceiling = PermissionSet {
            all: Access::None,
            scopes: BTreeMap::from([("contents".to_owned(), Access::Read)]),
        };
        let limited = effective_permissions(Some(&workflow), None, Some(&ceiling)).expect("set");
        assert_eq!(limited.access("contents"), Access::Read);
        assert_eq!(limited.access("actions"), Access::None);
    }

    #[test]
    fn empty_and_shorthand_declarations_are_distinct() {
        let empty = Permissions::Scopes(BTreeMap::new());
        let none = effective_permissions(Some(&empty), None, None).expect("explicit");
        assert!(!none.allows_any());
        let read_all = effective_permissions(
            Some(&Permissions::Shorthand("read-all".to_owned())),
            None,
            None,
        )
        .expect("explicit");
        assert_eq!(read_all.access("contents"), Access::Read);
        assert!(read_all.allows_any());
        assert!(effective_permissions(None, None, None).is_none());
    }
}
