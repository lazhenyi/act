//! Expression AST, source positions, and the public parsing entry points.
//!
//! The node set mirrors actionlint v1.7.7 `expr_ast.go`
//! (`github.com/rhysd/actionlint`), which the Go `pkg/exprparser` relies on
//! for syntax. Every node carries the position of its first token so schema
//! diagnostics and parse errors can point at the offending source. The parser
//! lives in `parser.rs`.

use std::fmt;

/// Byte offset and 1-based line/column of a token in the expression source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// Zero-based byte offset into the expression source.
    pub offset: usize,
    /// One-based line number.
    pub line: usize,
    /// One-based column number, counted in characters.
    pub column: usize,
}

impl Position {
    /// Position of the first character of an expression source.
    pub const START: Position = Position {
        offset: 0,
        line: 1,
        column: 1,
    };
}

/// Structured lexing or parsing failure.
///
/// `message` matches the text of actionlint's `ExprError.Message`; the
/// position is kept separately so callers that just wrap the message (like Go
/// `Evaluate`'s `Failed to parse: %s`) still see identical wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
    position: Position,
}

impl ParseError {
    pub(crate) fn new(message: impl Into<String>, position: Position) -> Self {
        Self {
            message: message.into(),
            position,
        }
    }

    /// Message without the position prefix (Go `ExprError.Message`).
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Source position where lexing or parsing stopped.
    pub fn position(&self) -> Position {
        self.position
    }

    /// Zero-based byte offset of the error.
    pub fn offset(&self) -> usize {
        self.position.offset
    }

    /// One-based line number of the error.
    pub fn line(&self) -> usize {
        self.position.line
    }

    /// One-based column number of the error.
    pub fn column(&self) -> usize {
        self.position.column
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.position.line, self.position.column, self.position.offset, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// Kind of an [`Expr`] node, returned by [`Expr::kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExprKind {
    /// Context variable reference, such as `github`.
    Variable,
    /// `null` literal.
    Null,
    /// `true` or `false` literal.
    Bool,
    /// Integer literal.
    Int,
    /// Floating-point literal.
    Float,
    /// Single-quoted string literal.
    String,
    /// Property dereference `a.b`.
    ObjectDeref,
    /// Array element dereference `a.*`.
    ArrayDeref,
    /// Index access `a[b]`.
    IndexAccess,
    /// Logical negation `!a`.
    Not,
    /// Comparison `<`, `<=`, `>`, `>=`, `==`, `!=`.
    Compare,
    /// Logical operator `&&` or `||`.
    Logical,
    /// Built-in function call `name(args...)`.
    FuncCall,
}

/// Comparison operators in increasing source spelling order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    /// `<`.
    Less,
    /// `<=`.
    LessEq,
    /// `>`.
    Greater,
    /// `>=`.
    GreaterEq,
    /// `==`.
    Eq,
    /// `!=`.
    NotEq,
}

/// Logical binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    /// `&&`.
    And,
    /// `||`.
    Or,
}

/// Literal kinds accepted at the top level of a schema expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralKind {
    /// Integer literal.
    Int,
    /// Floating-point literal.
    Float,
    /// String literal.
    String,
}

/// Parsed GitHub Actions expression.
///
/// Variable names are stored lowercased like actionlint's `VariableNode`,
/// while function callees and property names keep actionlint's spelling
/// (`ObjectDeref` properties are lowercased, callees are not).
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Context variable reference; `name` is lowercased.
    Variable {
        /// Lowercased variable name.
        name: String,
        /// Position of the identifier token.
        span: Position,
    },
    /// `null` literal.
    Null {
        /// Position of the `null` token.
        span: Position,
    },
    /// Boolean literal.
    Bool {
        /// Literal value.
        value: bool,
        /// Position of the token.
        span: Position,
    },
    /// Integer literal (32-bit range, as in actionlint's `ParseInt(..., 32)`).
    Int {
        /// Literal value.
        value: i64,
        /// Position of the token.
        span: Position,
    },
    /// Floating-point literal.
    Float {
        /// Literal value.
        value: f64,
        /// Position of the token.
        span: Position,
    },
    /// String literal with `''` escapes already resolved.
    String {
        /// Unescaped string content.
        value: String,
        /// Position of the opening quote.
        span: Position,
    },
    /// Property dereference `receiver.property`; `property` is lowercased.
    ObjectDeref {
        /// Expression on the left of the dot.
        receiver: Box<Expr>,
        /// Lowercased property name.
        property: String,
    },
    /// Array element dereference `receiver.*`.
    ArrayDeref {
        /// Expression on the left of `.*`.
        receiver: Box<Expr>,
    },
    /// Index access `operand[index]`.
    IndexAccess {
        /// Expression being indexed.
        operand: Box<Expr>,
        /// Index expression.
        index: Box<Expr>,
    },
    /// Logical negation `!operand`.
    Not {
        /// Negated expression.
        operand: Box<Expr>,
        /// Position of the `!` token.
        span: Position,
    },
    /// Comparison between two operands.
    Compare {
        /// Operator kind.
        op: CompareOp,
        /// Left operand.
        left: Box<Expr>,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Logical `&&` or `||` between two operands.
    Logical {
        /// Operator kind.
        op: LogicalOp,
        /// Left operand.
        left: Box<Expr>,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Built-in function call.
    FuncCall {
        /// Callee name with its original spelling.
        callee: String,
        /// Argument expressions in source order.
        args: Vec<Expr>,
        /// Position of the callee identifier.
        span: Position,
    },
}

/// Summary of one function call visited in an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FunctionCall<'a> {
    /// Callee name as written in the source.
    pub callee: &'a str,
    /// Number of argument expressions.
    pub arg_count: usize,
    /// Position of the callee identifier.
    pub span: Position,
}

/// Summary of one variable reference visited in an expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VariableAccess<'a> {
    /// Lowercased variable name.
    pub name: &'a str,
    /// Position of the identifier token.
    pub span: Position,
}

impl Expr {
    /// Returns the node kind.
    pub fn kind(&self) -> ExprKind {
        match self {
            Expr::Variable { .. } => ExprKind::Variable,
            Expr::Null { .. } => ExprKind::Null,
            Expr::Bool { .. } => ExprKind::Bool,
            Expr::Int { .. } => ExprKind::Int,
            Expr::Float { .. } => ExprKind::Float,
            Expr::String { .. } => ExprKind::String,
            Expr::ObjectDeref { .. } => ExprKind::ObjectDeref,
            Expr::ArrayDeref { .. } => ExprKind::ArrayDeref,
            Expr::IndexAccess { .. } => ExprKind::IndexAccess,
            Expr::Not { .. } => ExprKind::Not,
            Expr::Compare { .. } => ExprKind::Compare,
            Expr::Logical { .. } => ExprKind::Logical,
            Expr::FuncCall { .. } => ExprKind::FuncCall,
        }
    }

    /// Position of the node's first token (actionlint `Token()`).
    pub fn span(&self) -> Position {
        match self {
            Expr::Variable { span, .. }
            | Expr::Null { span }
            | Expr::Bool { span, .. }
            | Expr::Int { span, .. }
            | Expr::Float { span, .. }
            | Expr::String { span, .. }
            | Expr::Not { span, .. }
            | Expr::FuncCall { span, .. } => *span,
            Expr::ObjectDeref { receiver, .. } | Expr::ArrayDeref { receiver } => receiver.span(),
            Expr::IndexAccess { operand, .. } => operand.span(),
            Expr::Compare { left, .. } | Expr::Logical { left, .. } => left.span(),
        }
    }

    /// Literal kind when this node is an int, float, or string literal.
    ///
    /// This is the check `pkg/schema/schema.go` performs on the root node's
    /// token kind in `checkSingleExpression`; `None` covers every other node.
    pub fn literal_kind(&self) -> Option<LiteralKind> {
        match self {
            Expr::Int { .. } => Some(LiteralKind::Int),
            Expr::Float { .. } => Some(LiteralKind::Float),
            Expr::String { .. } => Some(LiteralKind::String),
            _ => None,
        }
    }

    /// Visits the tree in actionlint's `VisitExprNode` order.
    ///
    /// The visitor receives `entering = true` before visiting children and
    /// `entering = false` after. Like actionlint, `IndexAccess` visits its
    /// index before its operand.
    pub fn visit<'a>(&'a self, visitor: &mut dyn FnMut(&'a Expr, bool)) {
        visitor(self, true);
        match self {
            Expr::ObjectDeref { receiver, .. } | Expr::ArrayDeref { receiver } => {
                receiver.visit(visitor);
            }
            Expr::IndexAccess { operand, index } => {
                index.visit(visitor);
                operand.visit(visitor);
            }
            Expr::Not { operand, .. } => operand.visit(visitor),
            Expr::Compare { left, right, .. } | Expr::Logical { left, right, .. } => {
                left.visit(visitor);
                right.visit(visitor);
            }
            Expr::FuncCall { args, .. } => {
                for arg in args {
                    arg.visit(visitor);
                }
            }
            Expr::Variable { .. }
            | Expr::Null { .. }
            | Expr::Bool { .. }
            | Expr::Int { .. }
            | Expr::Float { .. }
            | Expr::String { .. } => {}
        }
        visitor(self, false);
    }

    /// Collects every function call in visit order (entering visits only).
    pub fn function_calls(&self) -> Vec<FunctionCall<'_>> {
        let mut calls = Vec::new();
        self.visit(&mut |node, entering| {
            if entering && let Expr::FuncCall { callee, args, span } = node {
                calls.push(FunctionCall {
                    callee: callee.as_str(),
                    arg_count: args.len(),
                    span: *span,
                });
            }
        });
        calls
    }

    /// Collects every context variable reference in visit order.
    pub fn variables(&self) -> Vec<VariableAccess<'_>> {
        let mut variables = Vec::new();
        self.visit(&mut |node, entering| {
            if entering && let Expr::Variable { name, span } = node {
                variables.push(VariableAccess {
                    name: name.as_str(),
                    span: *span,
                });
            }
        });
        variables
    }
}
