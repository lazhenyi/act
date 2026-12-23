//! Lexer for the GitHub Actions expression grammar.
//!
//! Mirrors actionlint v1.7.7 `expr_lexer.go`, the lexer Go `pkg/exprparser`
//! @9ae6f10 delegates to: the token set, number literal rules (decimal, hex,
//! scientific), single-quoted strings with `''` escapes, whitespace skipping,
//! and the `}}` terminator token that ends an interpolated expression.

use crate::ast::{ParseError, Position};

/// Expected-character lists copied from actionlint `expr_lexer.go` so error
/// messages match the Go oracle verbatim.
const EXPECTED_PUNCT_CHARS: &str =
    "''', '}', '(', ')', '[', ']', '.', '!', '<', '>', '=', '&', '|', '*', ',', ' '";
const EXPECTED_DIGIT_CHARS: &str = "'0'..'9'";
const EXPECTED_ALPHA_CHARS: &str = "'a'..'z', 'A'..'Z', '_'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Ident,
    String,
    Int,
    Float,
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Dot,
    Not,
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Eq,
    NotEq,
    And,
    Or,
    Star,
    Comma,
    End,
}

impl TokenKind {
    /// Spelling used by actionlint's `TokenKind.String()` in diagnostics.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            TokenKind::Ident => "IDENT",
            TokenKind::String => "STRING",
            TokenKind::Int => "INTEGER",
            TokenKind::Float => "FLOAT",
            TokenKind::LeftParen => "(",
            TokenKind::RightParen => ")",
            TokenKind::LeftBracket => "[",
            TokenKind::RightBracket => "]",
            TokenKind::Dot => ".",
            TokenKind::Not => "!",
            TokenKind::Less => "<",
            TokenKind::LessEq => "<=",
            TokenKind::Greater => ">",
            TokenKind::GreaterEq => ">=",
            TokenKind::Eq => "==",
            TokenKind::NotEq => "!=",
            TokenKind::And => "&&",
            TokenKind::Or => "||",
            TokenKind::Star => "*",
            TokenKind::Comma => ",",
            TokenKind::End => "END",
        }
    }
}

/// A lexed token. `text` borrows the source slice and includes the terminator
/// for [`TokenKind::End`] (`"}}"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token<'a> {
    pub(crate) kind: TokenKind,
    pub(crate) text: &'a str,
    pub(crate) pos: Position,
}

pub(crate) struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            column: 1,
        }
    }

    /// Byte offset of the next unread character.
    pub(crate) fn offset(&self) -> usize {
        self.pos
    }

    fn current_position(&self) -> Position {
        Position {
            offset: self.pos,
            line: self.line,
            column: self.column,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    /// Consumes the current character and returns the next one, matching
    /// actionlint's `eat()` helper.
    fn eat(&mut self) -> Option<char> {
        self.advance();
        self.peek()
    }

    fn skip_white(&mut self) {
        while let Some(ch) = self.peek() {
            if matches!(ch, ' ' | '\n' | '\r' | '\t') {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn token(&self, kind: TokenKind, start: Position) -> Token<'a> {
        Token {
            kind,
            text: &self.src[start.offset..self.pos],
            pos: start,
        }
    }

    fn unexpected(&self, r: Option<char>, where_: &str, expected: &str) -> ParseError {
        let what = match r {
            Some(ch) => format!("character {}", quote_rune(ch)),
            None => "EOF".to_string(),
        };
        // Mirrors actionlint's hint when a double quote is used as a delimiter.
        let note = if r == Some('"') {
            ". do you mean string literals? only single quotes are available for string delimiter"
        } else {
            ""
        };
        ParseError::new(
            format!("got unexpected {what} while lexing {where_}, expecting {expected}{note}"),
            self.current_position(),
        )
    }

    /// Lexes the next token. The source must contain a `}}` terminator; the
    /// parser stops at the first [`TokenKind::End`] token.
    pub(crate) fn next_token(&mut self) -> Result<Token<'a>, ParseError> {
        self.skip_white();
        let Some(ch) = self.peek() else {
            return Err(ParseError::new(
                "unexpected EOF while lexing expression",
                self.current_position(),
            ));
        };

        if is_alpha(ch) || ch == '_' {
            return Ok(self.lex_ident());
        }
        if ch.is_ascii_digit() || ch == '-' {
            return self.lex_num();
        }

        let expected = format!(
            "{EXPECTED_ALPHA_CHARS}, {}, {EXPECTED_PUNCT_CHARS}",
            EXPECTED_DIGIT_CHARS
        );
        match ch {
            '\'' => self.lex_string(),
            '}' => self.lex_end(),
            '!' => Ok(self.lex_bang()),
            '<' => Ok(self.lex_less()),
            '>' => Ok(self.lex_greater()),
            '=' => self.lex_eq(),
            '&' => self.lex_and(),
            '|' => self.lex_or(),
            '(' => Ok(self.lex_char(TokenKind::LeftParen)),
            ')' => Ok(self.lex_char(TokenKind::RightParen)),
            '[' => Ok(self.lex_char(TokenKind::LeftBracket)),
            ']' => Ok(self.lex_char(TokenKind::RightBracket)),
            '.' => Ok(self.lex_char(TokenKind::Dot)),
            '*' => Ok(self.lex_char(TokenKind::Star)),
            ',' => Ok(self.lex_char(TokenKind::Comma)),
            _ => Err(self.unexpected(Some(ch), "expression", &expected)),
        }
    }

    fn lex_ident(&mut self) -> Token<'a> {
        let start = self.current_position();
        // Precondition: current character is an identifier start.
        self.advance();
        while let Some(ch) = self.peek() {
            if is_alnum(ch) || ch == '_' || ch == '-' {
                self.advance();
            } else {
                break;
            }
        }
        self.token(TokenKind::Ident, start)
    }

    fn lex_char(&mut self, kind: TokenKind) -> Token<'a> {
        let start = self.current_position();
        self.advance();
        self.token(kind, start)
    }

    fn lex_num(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        let mut r = self.peek();

        if r == Some('-') {
            r = self.eat();
        }

        if r == Some('0') {
            r = self.eat();
            if r == Some('x') {
                self.advance();
                return self.lex_hex_int(start);
            }
        } else {
            if !is_digit(r) {
                return Err(self.unexpected(r, "integer part of number", EXPECTED_DIGIT_CHARS));
            }
            loop {
                r = self.eat();
                if !is_digit(r) {
                    break;
                }
            }
        }

        let mut kind = TokenKind::Int;

        if r == Some('.') {
            r = self.eat();
            if !is_digit(r) {
                return Err(self.unexpected(
                    r,
                    "fraction part of float number",
                    EXPECTED_DIGIT_CHARS,
                ));
            }
            loop {
                r = self.eat();
                if !is_digit(r) {
                    break;
                }
            }
            kind = TokenKind::Float;
        }

        if r == Some('e') || r == Some('E') {
            r = self.eat();
            if r == Some('-') {
                r = self.eat();
            }
            if r == Some('0') {
                r = self.eat();
            } else {
                if !is_digit(r) {
                    return Err(self.unexpected(
                        r,
                        "exponent part of float number",
                        EXPECTED_DIGIT_CHARS,
                    ));
                }
                loop {
                    r = self.eat();
                    if !is_digit(r) {
                        break;
                    }
                }
            }
            kind = TokenKind::Float;
        }

        if r.is_some_and(is_alnum) {
            let s = &self.src[start.offset..self.pos];
            return Err(self.unexpected(
                r,
                &format!("character following number {s}"),
                EXPECTED_PUNCT_CHARS,
            ));
        }

        Ok(self.token(kind, start))
    }

    fn lex_hex_int(&mut self, start: Position) -> Result<Token<'a>, ParseError> {
        let mut r = self.peek();
        if r == Some('0') {
            r = self.eat();
        } else {
            if !r.is_some_and(is_hex) {
                let expected = format!("{EXPECTED_DIGIT_CHARS}, 'a'..'f', 'A'..'F'");
                return Err(self.unexpected(r, "hex integer", &expected));
            }
            loop {
                r = self.eat();
                if !r.is_some_and(is_hex) {
                    break;
                }
            }
        }

        // GitHub Actions does not support hex float exponents such as 0x1p3.
        if r.is_some_and(is_alnum) {
            let s = &self.src[start.offset..self.pos];
            return Err(self.unexpected(
                r,
                &format!("character following hex integer {s}"),
                EXPECTED_PUNCT_CHARS,
            ));
        }

        Ok(self.token(TokenKind::Int, start))
    }

    fn lex_string(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        // Precondition: current character is the opening single quote.
        loop {
            let Some(next) = self.eat() else {
                return Err(self.unexpected(None, "end of string literal", "'''"));
            };
            if next == '\'' && self.eat() != Some('\'') {
                return Ok(self.token(TokenKind::String, start));
            }
        }
    }

    fn lex_end(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        let r = self.eat();
        if r != Some('}') {
            return Err(self.unexpected(r, "end marker }}", "'}'"));
        }
        self.advance();
        Ok(self.token(TokenKind::End, start))
    }

    fn lex_less(&mut self) -> Token<'a> {
        let start = self.current_position();
        let mut kind = TokenKind::Less;
        if self.eat() == Some('=') {
            kind = TokenKind::LessEq;
            self.advance();
        }
        self.token(kind, start)
    }

    fn lex_greater(&mut self) -> Token<'a> {
        let start = self.current_position();
        let mut kind = TokenKind::Greater;
        if self.eat() == Some('=') {
            kind = TokenKind::GreaterEq;
            self.advance();
        }
        self.token(kind, start)
    }

    fn lex_eq(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        let r = self.eat();
        if r != Some('=') {
            return Err(self.unexpected(r, "== operator", "'='"));
        }
        self.advance();
        Ok(self.token(TokenKind::Eq, start))
    }

    fn lex_bang(&mut self) -> Token<'a> {
        let start = self.current_position();
        let mut kind = TokenKind::Not;
        if self.eat() == Some('=') {
            self.advance();
            kind = TokenKind::NotEq;
        }
        self.token(kind, start)
    }

    fn lex_and(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        let r = self.eat();
        if r != Some('&') {
            return Err(self.unexpected(r, "&& operator", "'&'"));
        }
        self.advance();
        Ok(self.token(TokenKind::And, start))
    }

    fn lex_or(&mut self) -> Result<Token<'a>, ParseError> {
        let start = self.current_position();
        let r = self.eat();
        if r != Some('|') {
            return Err(self.unexpected(r, "|| operator", "'|'"));
        }
        self.advance();
        Ok(self.token(TokenKind::Or, start))
    }
}

fn is_alpha(ch: char) -> bool {
    ch.is_ascii_alphabetic()
}

fn is_digit(r: Option<char>) -> bool {
    r.is_some_and(|ch| ch.is_ascii_digit())
}

fn is_alnum(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
}

fn is_hex(ch: char) -> bool {
    ch.is_ascii_hexdigit()
}

/// Formats a character the way Go's `strconv.QuoteRune` does for the common
/// printable and escaped cases used in lexer diagnostics.
fn quote_rune(ch: char) -> String {
    match ch {
        '\'' => "'\\''".to_string(),
        '\\' => "'\\\\'".to_string(),
        '\n' => "'\\n'".to_string(),
        '\r' => "'\\r'".to_string(),
        '\t' => "'\\t'".to_string(),
        '\0' => "'\\x00'".to_string(),
        c if c.is_control() => format!("'\\u{{{:x}}}'", c as u32),
        c => format!("'{c}'"),
    }
}
