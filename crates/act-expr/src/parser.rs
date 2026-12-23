//! Recursive-descent parser for GitHub Actions expressions.
//!
//! Grammar and operator precedence mirror actionlint v1.7.7 `expr_parser.go`:
//!
//! ```text
//! logical_or  := logical_and ( "||" logical_or )?
//! logical_and := compare ( "&&" logical_and )?
//! compare     := prefix ( ("=="|"!="|"<"|"<="|">"|">=") compare )?
//! prefix      := "!" prefix | postfix
//! postfix     := primary ( "." ident | "." "*" | "[" logical_or "]" )*
//! primary     := ident | ident "(" args ")" | "(" logical_or ")" | int | float | string
//! ```
//!
//! `compare`, `&&`, and `||` are right-associative and `!` binds tighter than
//! comparisons, exactly as in actionlint. Keywords `true`, `false`, and `null`
//! are case sensitive; identifiers are not.

use crate::ast::{CompareOp, Expr, LogicalOp, ParseError, Position};
use crate::lexer::{Lexer, Token, TokenKind};
use crate::value::go_lower;

/// Parses an expression after the preprocessing performed by Go
/// `Evaluate` (`pkg/exprparser/interpreter.go:81-118` @9ae6f10): a single
/// leading `${{` is removed and `}}` is appended so the lexer sees actionlint's
/// end marker. Parsing stops at the first `}}` outside a string literal, so
/// text after it (including a second `}}`) is ignored, like Go.
///
/// # Errors
/// Returns a [`ParseError`] with the actionlint-compatible message and source
/// position when lexing or parsing fails. This function never panics.
pub fn parse_expression(input: &str) -> Result<Expr, ParseError> {
    parse_go_expression(input)
}

/// Parses one expression from `input`, which must contain its own `}}`
/// terminator (as in `pkg/schema/schema.go`'s interpolation scanner).
///
/// Returns the expression together with the number of bytes consumed,
/// including the `}}` terminator. Trailing bytes after the terminator are not
/// inspected. This is what S05 schema validation uses to walk a scalar string
/// that contains several `${{ ... }}` interpolations.
///
/// # Errors
/// Returns a [`ParseError`] when lexing or parsing fails, including when the
/// terminator is missing (`unexpected EOF while lexing expression`).
pub fn parse_expression_prefix(input: &str) -> Result<(Expr, usize), ParseError> {
    parse_source(input)
}

/// Shared implementation of [`parse_expression`]. Kept here so `eval.rs` can
/// reuse the exact preprocessing without going through a public wrapper.
pub(crate) fn parse_go_expression(input: &str) -> Result<Expr, ParseError> {
    let stripped = input.strip_prefix("${{").unwrap_or(input);
    let mut source = String::with_capacity(stripped.len() + 2);
    source.push_str(stripped);
    source.push_str("}}");
    let (expr, _) = parse_source(&source)?;
    Ok(expr)
}

/// Lexes and parses `source`, which must include the `}}` terminator.
pub(crate) fn parse_source(source: &str) -> Result<(Expr, usize), ParseError> {
    let mut parser = Parser::new(source)?;
    let root = parser.parse_logical_or()?;

    if parser.cur.kind != TokenKind::End {
        // Mirrors actionlint's trailing-token diagnostic: count and quote the
        // remaining token kinds after the expression.
        let pos = parser.cur.pos;
        let mut kinds = vec![parser.cur.kind.as_str().to_string()];
        loop {
            // actionlint prefers this parser error over a later lexer error
            // raised while scanning the remaining tokens.
            match parser.lexer.next_token() {
                Ok(token) if token.kind == TokenKind::End => break,
                Ok(token) => kinds.push(token.kind.as_str().to_string()),
                Err(_) => break,
            }
        }
        let count = kinds.len();
        let quoted = kinds
            .iter()
            .map(|kind| format!("\"{kind}\""))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ParseError::new(
            format!(
                "parser did not reach end of input after parsing the expression. {count} remaining token(s) in the input: {quoted}"
            ),
            pos,
        ));
    }

    Ok((root, parser.lexer.offset()))
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    cur: Token<'a>,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Result<Self, ParseError> {
        let mut lexer = Lexer::new(source);
        let cur = lexer.next_token()?;
        Ok(Self { lexer, cur })
    }

    /// Consumes the current token and returns it.
    fn advance(&mut self) -> Result<Token<'a>, ParseError> {
        let ret = self.cur.clone();
        self.cur = self.lexer.next_token()?;
        Ok(ret)
    }

    fn unexpected(&self, where_: &str, expected: &[TokenKind]) -> ParseError {
        let what = if self.cur.kind == TokenKind::End {
            "end of input".to_string()
        } else {
            format!("token \"{}\"", self.cur.kind.as_str())
        };
        let list = expected
            .iter()
            .map(|kind| format!("\"{}\"", kind.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        ParseError::new(
            format!("unexpected {what} while parsing {where_}. expecting {list}"),
            self.cur.pos,
        )
    }

    fn parse_ident(&mut self) -> Result<Expr, ParseError> {
        let ident = self.advance()?;
        if self.cur.kind == TokenKind::LeftParen {
            self.advance()?; // eat '('
            let mut args = Vec::new();
            if self.cur.kind == TokenKind::RightParen {
                self.advance()?; // eat ')'
            } else {
                loop {
                    let arg = self.parse_logical_or()?;
                    args.push(arg);
                    match self.cur.kind {
                        TokenKind::Comma => {
                            self.advance()?;
                        }
                        TokenKind::RightParen => {
                            self.advance()?;
                            break;
                        }
                        _ => {
                            return Err(self.unexpected(
                                "arguments of function call",
                                &[TokenKind::Comma, TokenKind::RightParen],
                            ));
                        }
                    }
                }
            }
            Ok(Expr::FuncCall {
                callee: ident.text.to_string(),
                args,
                span: ident.pos,
            })
        } else {
            // Keywords are case sensitive; TRUE/FALSE/NULL are variable names.
            match ident.text {
                "null" => Ok(Expr::Null { span: ident.pos }),
                "true" => Ok(Expr::Bool {
                    value: true,
                    span: ident.pos,
                }),
                "false" => Ok(Expr::Bool {
                    value: false,
                    span: ident.pos,
                }),
                _ => Ok(Expr::Variable {
                    name: go_lower(ident.text),
                    span: ident.pos,
                }),
            }
        }
    }

    fn parse_nested_expr(&mut self) -> Result<Expr, ParseError> {
        self.advance()?; // eat '('
        let nested = self.parse_logical_or()?;
        if self.cur.kind == TokenKind::RightParen {
            self.advance()?;
        } else {
            return Err(self.unexpected(
                "closing ')' of nested expression (...)",
                &[TokenKind::RightParen],
            ));
        }
        Ok(nested)
    }

    fn parse_int(&mut self) -> Result<Expr, ParseError> {
        let token = self.advance()?;
        let value = parse_int_literal(token.text).map_err(|go_err| {
            ParseError::new(
                format!("parsing invalid integer literal {:?}: {go_err}", token.text),
                token.pos,
            )
        })?;
        Ok(Expr::Int {
            value,
            span: token.pos,
        })
    }

    fn parse_float(&mut self) -> Result<Expr, ParseError> {
        let token = self.advance()?;
        let value = parse_float_literal(token.text).map_err(|go_err| {
            ParseError::new(
                format!("parsing invalid float literal {:?}: {go_err}", token.text),
                token.pos,
            )
        })?;
        Ok(Expr::Float {
            value,
            span: token.pos,
        })
    }

    fn parse_string(&mut self) -> Result<Expr, ParseError> {
        let token = self.advance()?;
        // The lexer guarantees the text starts and ends with `'`.
        let inner = &token.text[1..token.text.len() - 1];
        let value = inner.replace("''", "'");
        Ok(Expr::String {
            value,
            span: token.pos,
        })
    }

    fn parse_primary_expr(&mut self) -> Result<Expr, ParseError> {
        match self.cur.kind {
            TokenKind::Ident => self.parse_ident(),
            TokenKind::LeftParen => self.parse_nested_expr(),
            TokenKind::Int => self.parse_int(),
            TokenKind::Float => self.parse_float(),
            TokenKind::String => self.parse_string(),
            _ => Err(self.unexpected(
                "variable access, function call, null, bool, int, float or string",
                &[
                    TokenKind::Ident,
                    TokenKind::LeftParen,
                    TokenKind::Int,
                    TokenKind::Float,
                    TokenKind::String,
                ],
            )),
        }
    }

    fn parse_postfix_op(&mut self) -> Result<Expr, ParseError> {
        let mut ret = self.parse_primary_expr()?;
        loop {
            match self.cur.kind {
                TokenKind::Dot => {
                    self.advance()?; // eat '.'
                    match self.cur.kind {
                        TokenKind::Star => {
                            self.advance()?;
                            ret = Expr::ArrayDeref {
                                receiver: Box::new(ret),
                            };
                        }
                        TokenKind::Ident => {
                            let token = self.advance()?;
                            // Property names are case insensitive in GitHub
                            // Actions and in actionlint's AST.
                            ret = Expr::ObjectDeref {
                                receiver: Box::new(ret),
                                property: go_lower(token.text),
                            };
                        }
                        _ => {
                            return Err(self.unexpected(
                                "object property dereference like 'a.b' or array element dereference like 'a.*'",
                                &[TokenKind::Ident, TokenKind::Star],
                            ));
                        }
                    }
                }
                TokenKind::LeftBracket => {
                    self.advance()?; // eat '['
                    let idx = self.parse_logical_or()?;
                    ret = Expr::IndexAccess {
                        operand: Box::new(ret),
                        index: Box::new(idx),
                    };
                    if self.cur.kind != TokenKind::RightBracket {
                        return Err(self.unexpected(
                            "closing bracket ']' for index access",
                            &[TokenKind::RightBracket],
                        ));
                    }
                    self.advance()?; // eat ']'
                }
                _ => return Ok(ret),
            }
        }
    }

    fn parse_prefix_op(&mut self) -> Result<Expr, ParseError> {
        if self.cur.kind != TokenKind::Not {
            return self.parse_postfix_op();
        }
        let token = self.advance()?; // eat '!'
        let operand = self.parse_prefix_op()?;
        Ok(Expr::Not {
            operand: Box::new(operand),
            span: token.pos,
        })
    }

    fn parse_compare_bin_op(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_prefix_op()?;
        let op = match self.cur.kind {
            TokenKind::Less => CompareOp::Less,
            TokenKind::LessEq => CompareOp::LessEq,
            TokenKind::Greater => CompareOp::Greater,
            TokenKind::GreaterEq => CompareOp::GreaterEq,
            TokenKind::Eq => CompareOp::Eq,
            TokenKind::NotEq => CompareOp::NotEq,
            _ => return Ok(left),
        };
        self.advance()?; // eat operator
        let right = self.parse_compare_bin_op()?;
        Ok(Expr::Compare {
            op,
            left: Box::new(left),
            right: Box::new(right),
        })
    }

    fn parse_logical_and(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_compare_bin_op()?;
        if self.cur.kind != TokenKind::And {
            return Ok(left);
        }
        self.advance()?; // eat '&&'
        let right = self.parse_logical_and()?;
        Ok(Expr::Logical {
            op: LogicalOp::And,
            left: Box::new(left),
            right: Box::new(right),
        })
    }

    fn parse_logical_or(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_logical_and()?;
        if self.cur.kind != TokenKind::Or {
            return Ok(left);
        }
        self.advance()?; // eat '||'
        let right = self.parse_logical_or()?;
        Ok(Expr::Logical {
            op: LogicalOp::Or,
            left: Box::new(left),
            right: Box::new(right),
        })
    }
}

/// Parses a number token the way Go's `strconv.ParseInt(text, 0, 32)` does
/// for the decimal and `0x` hex forms produced by the lexer.
fn parse_int_literal(text: &str) -> Result<i64, String> {
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };

    let magnitude: i128 = if let Some(hex) = body.strip_prefix("0x") {
        if hex.is_empty() || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!(
                "strconv.ParseInt: parsing {text:?}: invalid syntax"
            ));
        }
        let mut value: i128 = 0;
        let mut overflow = false;
        for ch in hex.chars() {
            if overflow {
                break;
            }
            let digit = ch.to_digit(16).unwrap_or(0);
            value = value * 16 + i128::from(digit);
            // Stop accumulating once both signed int32 bounds are exceeded.
            if value > i128::from(i32::MAX) + 2 {
                overflow = true;
            }
        }
        value
    } else {
        if body.is_empty() || !body.chars().all(|ch| ch.is_ascii_digit()) {
            return Err(format!(
                "strconv.ParseInt: parsing {text:?}: invalid syntax"
            ));
        }
        body.parse::<i128>()
            .map_err(|_| format!("strconv.ParseInt: parsing {text:?}: value out of range"))?
    };

    let signed = if negative { -magnitude } else { magnitude };
    if !(i128::from(i32::MIN)..=i128::from(i32::MAX)).contains(&signed) {
        return Err(format!(
            "strconv.ParseInt: parsing {text:?}: value out of range"
        ));
    }
    Ok(signed as i64)
}

/// Parses a float token the way Go's `strconv.ParseFloat(text, 64)` does for
/// the literals the lexer accepts, including its `ErrRange` reporting.
fn parse_float_literal(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("strconv.ParseFloat: parsing {text:?}: invalid syntax"))?;
    let out_of_range = format!("strconv.ParseFloat: parsing {text:?}: value out of range");
    if value.is_infinite() {
        return Err(out_of_range);
    }
    if value == 0.0 {
        // Go reports underflow (for example 1e-400) as a range error instead
        // of silently accepting zero.
        let mantissa = text.split(['e', 'E']).next().unwrap_or("");
        if mantissa.chars().any(|ch| matches!(ch, '1'..='9')) {
            return Err(out_of_range);
        }
    }
    Ok(value)
}

/// Synthetic position used for nodes the evaluator injects (the default
/// status-check wrapper has no source token in Go either).
pub(crate) const SYNTHETIC_POSITION: Position = Position::START;
