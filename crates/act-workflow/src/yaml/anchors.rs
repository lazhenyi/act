//! YAML anchor/alias validation mirroring `pkg/model/anchors.go`.
//!
//! Aliases are validated before decoding: unresolved aliases fail, and a
//! cycle through alias targets is rejected instead of recursing forever.

use super::YamlError;
use super::ast::{Ast, NodeId, NodeKind};
use std::collections::HashSet;

const MAX_ALIAS_DEPTH: usize = 256;

/// Validates every alias reachable from `root` for missing targets and cycles.
pub(crate) fn resolve_aliases(ast: &Ast, root: NodeId) -> Result<(), YamlError> {
    let mut path = HashSet::new();
    resolve_node(ast, root, &mut path, false, 0)
}

// Mirrors pkg/model/anchors.go:9 @9ae6f10: path tracks active alias nodes so
// a self-reference reaches "circular alias" instead of recursing forever.
fn resolve_node(
    ast: &Ast,
    id: NodeId,
    path: &mut HashSet<NodeId>,
    skip_check: bool,
    depth: usize,
) -> Result<(), YamlError> {
    if depth > MAX_ALIAS_DEPTH {
        return Err(YamlError::DepthExceeded);
    }
    if !skip_check && path.contains(&id) {
        return Err(YamlError::CircularAlias);
    }
    match &ast.node(id).kind {
        NodeKind::Scalar { .. } => Ok(()),
        NodeKind::Alias(target) => {
            let Some(target) = *target else {
                return Err(YamlError::UnresolvedAlias);
            };
            if path.contains(&id) {
                return Err(YamlError::CircularAlias);
            }
            path.insert(id);
            let outcome = resolve_node(ast, target, path, true, depth + 1);
            path.remove(&id);
            outcome
        }
        NodeKind::Sequence(items) => {
            for &child in items {
                resolve_node(ast, child, path, false, depth + 1)?;
            }
            Ok(())
        }
        NodeKind::Mapping(pairs) => {
            for &(key, value) in pairs {
                resolve_node(ast, key, path, false, depth + 1)?;
                resolve_node(ast, value, path, false, depth + 1)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parser::parse_ast;
    // parse_ast is crate-visible for anchor validation tests.

    #[test]
    fn test_verify_nil_alias_error() {
        let (mut ast, root) = parse_ast("test:\n- a\n- b\n- c").expect("valid yaml");
        let NodeKind::Mapping(pairs) = &ast.node(root).kind else {
            panic!("root must be a mapping");
        };
        let seq_id = pairs[0].1;
        let item_id = match &ast.node(seq_id).kind {
            NodeKind::Sequence(items) => items[1],
            _ => panic!("test value must be a sequence"),
        };
        ast.node_mut(item_id).kind = NodeKind::Alias(None);
        let err = resolve_aliases(&ast, root).expect_err("nil alias must fail");
        assert_eq!(err, YamlError::UnresolvedAlias);
    }

    #[test]
    fn test_verify_no_recursion() {
        let table = [
            ("no anchors", "a: x\nb: y\nc: z\n", false, false),
            ("simple anchors", "a: &a x\nb: &b y\nc: *a\n", false, false),
            (
                "nested anchors",
                "a: &a\n  val: x\nb: &b\n  val: y\nc: *a\n",
                false,
                false,
            ),
            (
                "circular anchors",
                "a: &b\n  ref: *c\nb: &c\n  ref: *b\n",
                true,
                false,
            ),
            ("self-referencing anchor", "a: &a\n  ref: *a\n", false, true),
            (
                "reuse snippet with anchors",
                "a: &b x\nb: &a\n   ref: *b\nc: *a\n",
                false,
                false,
            ),
        ];
        for (name, yaml, yaml_err, anchor_err) in table {
            let parsed = parse_ast(yaml);
            if yaml_err {
                assert!(parsed.is_err(), "{name}: expected YAML parse error");
                continue;
            }
            let (ast, root) = parsed.unwrap_or_else(|e| panic!("{name}: {e}"));
            let result = resolve_aliases(&ast, root);
            if anchor_err {
                assert_eq!(
                    result,
                    Err(YamlError::CircularAlias),
                    "{name}: expected circular alias"
                );
            } else if let Err(err) = result {
                panic!("{name}: unexpected alias error: {err}");
            }
        }
    }
}
