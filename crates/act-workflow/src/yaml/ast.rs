//! Internal YAML syntax tree used for alias validation, schema validation,
//! and model decoding.
//!
//! The arena keeps nodes behind stable ids so anchors can point at nodes that
//! are still being built (self-referential anchors) and alias cycles can be
//! detected without copying the graph. Every node retains Go `yaml.v3`
//! compatible one-based line and column positions for schema diagnostics.

use saphyr_parser::ScalarStyle;

/// Stable index of a node inside an [`Ast`].
pub(crate) type NodeId = usize;

/// Arena owning every YAML node of one document.
#[derive(Debug, Default)]
pub(crate) struct Ast {
    nodes: Vec<Node>,
}

impl Ast {
    /// Creates an empty arena.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Allocates one node and returns its id.
    pub(crate) fn alloc(&mut self, kind: NodeKind) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node {
            kind,
            tag: None,
            line: 0,
            column: 0,
        });
        id
    }

    /// Returns an immutable node reference.
    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    /// Returns a mutable node reference.
    pub(crate) fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id]
    }
}

/// One YAML node with its resolved tag and source position.
#[derive(Debug)]
pub(crate) struct Node {
    /// Structural node payload.
    pub(crate) kind: NodeKind,
    /// Canonical tag string such as `!!str` or `!!merge`.
    pub(crate) tag: Option<String>,
    /// One-based source line matching Go `yaml.Node.Line`.
    pub(crate) line: usize,
    /// One-based source column matching Go `yaml.Node.Column`.
    pub(crate) column: usize,
}

/// Structural payload of a YAML node.
#[derive(Debug)]
pub(crate) enum NodeKind {
    /// Scalar value with its original presentation style.
    Scalar {
        /// Decoded scalar text.
        value: String,
        /// Presentation style; plain scalars resolve implicit types.
        style: ScalarStyle,
    },
    /// Ordered sequence of child node ids.
    Sequence(Vec<NodeId>),
    /// Ordered mapping of key node id to value node id.
    Mapping(Vec<(NodeId, NodeId)>),
    /// Alias pointing at its anchored target, or `None` for an unresolved alias.
    Alias(Option<NodeId>),
}
