//! Pure-Rust lexical scanner and parser for Elixir `mix.lock` map literals.
//!
//! `mix.lock` is an Elixir map literal that Mix writes and reads back by
//! evaluating it. Its keys are dependency app atoms: Mix writes each entry as
//! `"name": {...}`, which in Elixir is the atom key `:name`. The other atom
//! spellings (`name: {...}`, `:name => {...}`, `:"name" => {...}`) name the
//! same key and are read the same way. Mix looks dependencies up by atom, so
//! it never reads an entry under any other key, such as the string key of
//! `"name" => {...}`; this parser skips those entries too. When a key repeats,
//! the last value wins, as in any Elixir map literal, and the entry keeps the
//! position of the key's first occurrence.
//!
//! This parser uses a self-contained pure-Rust Elixir term lexical scanner and
//! bounded recursive-descent parser (no `tree-sitter`, zero C dependencies).
//!
//! Quoted literals: in Elixir a double-quoted string is a UTF-8 binary while
//! a single-quoted one is a charlist (a list of integers). The scanner reads
//! both spellings as string data -- the charlist category is not preserved --
//! because every string-valued field Mix writes into mix.lock is a
//! double-quoted binary, so a single-quoted literal only appears in
//! hand-edited locks where reading it as its text content is the useful
//! behaviour.

use std::collections::HashMap;
use std::fmt;

use super::error::LockfileError;
use super::types::{LockedPackage, Lockfile, PackageSource};

/// Maximum number of nested containers (maps, tuples, and lists, the
/// top-level map included) permitted in a `mix.lock` literal.
const MAX_NESTING_DEPTH: usize = 128;

/// Syntax error returned by the pure-Rust `mix.lock` lexical scanner/parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixSyntaxError {
    /// Zero-based UTF-8 byte offset where the syntax error occurred.
    pub byte_offset: usize,
    /// Human-readable description of the syntax error.
    pub message: String,
}

impl fmt::Display for MixSyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at byte {}: {}", self.byte_offset, self.message)
    }
}

impl std::error::Error for MixSyntaxError {}

struct MixEntry {
    source: PackageSource,
    checksum_outer: Option<String>,
    checksum_inner: Option<String>,
}

/// Parse raw `mix.lock` bytes into a typed [`Lockfile`].
///
/// The input must be a valid Elixir map literal as written by `mix deps.get`.
/// `format_version` is always `None` (`mix.lock` carries no per-file version).
///
/// Returns `Ok(Lockfile { packages: vec![], .. })` for an empty `%{}`.
///
/// # Errors
///
/// Returns [`LockfileError::MixUtf8`] on invalid UTF-8, [`LockfileError::MixSyntax`]
/// on malformed Elixir map/tuple/list syntax, [`LockfileError::NotMixMap`] when
/// the top-level expression is valid syntax other than `%{...}`, or
/// [`LockfileError::BadMixEntry`] when a dependency tuple is structurally invalid.
pub fn parse_mix_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    let source = std::str::from_utf8(bytes).map_err(|source| LockfileError::MixUtf8 { source })?;
    let tokens = Lexer::new(source).tokenize()?;
    let mut parser = Parser::new(source, &tokens);
    let root = parser.parse_root()?;
    extract_lockfile(&root)
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    MapOpen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    FatArrow,
    Colon,
    String(String),
    QuotedKeyword(String),
    Atom(String),
    IdentKeyword(String),
    Ident(String),
    Number,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn err(&self, pos: usize, msg: impl Into<String>) -> LockfileError {
        LockfileError::MixSyntax {
            source: MixSyntaxError {
                byte_offset: pos,
                message: msg.into(),
            },
        }
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'#' {
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn scan_quoted(&mut self, quote: u8) -> Result<String, LockfileError> {
        let start = self.pos;
        self.pos += 1; // opening quote
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == quote {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err(self.err(start, "unterminated escape in string literal"));
                }
                self.scan_escape(&mut out)?;
                continue;
            }
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err(self.pos, "unexpected end of UTF-8 input"))?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err(self.err(start, "unterminated string literal"))
    }

    /// Decode the escape after a `\` at `self.pos` into `out`, as Elixir's
    /// string unescaping does (`elixir_interpolation:unescape_map/1`): the
    /// named control escapes, `\xHH`, `\uHHHH` and `\u{H...}`, a removed
    /// line continuation, and any other character standing for itself.
    /// A `\x` escape above `7F` is a raw byte that is not UTF-8 text on its
    /// own, so it is rejected.
    fn scan_escape(&mut self, out: &mut String) -> Result<(), LockfileError> {
        let start = self.pos - 1;
        let hex = |digits: &[u8]| {
            std::str::from_utf8(digits)
                .ok()
                .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_hexdigit()))
                .and_then(|d| u32::from_str_radix(d, 16).ok())
        };
        let control = match self.bytes[self.pos] {
            b'0' => Some('\0'),
            b'a' => Some('\u{7}'),
            b'b' => Some('\u{8}'),
            b'd' => Some('\u{7f}'),
            b'e' => Some('\u{1b}'),
            b'f' => Some('\u{c}'),
            b'n' => Some('\n'),
            b'r' => Some('\r'),
            b's' => Some(' '),
            b't' => Some('\t'),
            b'v' => Some('\u{b}'),
            _ => None,
        };
        if let Some(c) = control {
            self.pos += 1;
            out.push(c);
            return Ok(());
        }
        match self.bytes[self.pos] {
            b'\n' => self.pos += 1,
            b'\r' if self.bytes.get(self.pos + 1) == Some(&b'\n') => self.pos += 2,
            b'x' => {
                let value = self
                    .bytes
                    .get(self.pos + 1..self.pos + 3)
                    .and_then(hex)
                    .filter(|&v| v < 0x80)
                    .ok_or_else(|| self.err(start, "invalid or non-ASCII \\x escape"))?;
                self.pos += 3;
                out.push(char::from(value as u8));
            }
            b'u' => {
                let rest = &self.bytes[self.pos + 1..];
                let (digits, width) = if rest.first() == Some(&b'{') {
                    let close = rest.iter().take(8).position(|&b| b == b'}');
                    match close {
                        Some(close) if close <= 7 => (&rest[1..close], close + 1),
                        _ => (&rest[..0], 0),
                    }
                } else {
                    (rest.get(..4).unwrap_or(&rest[..0]), 4)
                };
                let c = hex(digits)
                    .and_then(char::from_u32)
                    .ok_or_else(|| self.err(start, "invalid Unicode escape"))?;
                self.pos += 1 + width;
                out.push(c);
            }
            _ => {
                let c = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err(self.pos, "unexpected end of UTF-8 input"))?;
                self.pos += c.len_utf8();
                out.push(c);
            }
        }
        Ok(())
    }

    /// Scan an Elixir integer or float literal, with an optional leading
    /// `-`: decimal digits with single `_` separators, an optional fraction
    /// and exponent, or a `0x` / `0o` / `0b` integer. A literal running
    /// straight into an identifier character (`1abc`) is a syntax error, as
    /// it is in Elixir.
    fn scan_number(&mut self) -> Result<(), LockfileError> {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let radix = match self.bytes.get(self.pos..self.pos + 2) {
            Some(b"0x") => Some(16),
            Some(b"0o") => Some(8),
            Some(b"0b") => Some(2),
            _ => None,
        };
        let complete = if let Some(radix) = radix {
            self.pos += 2;
            self.scan_digits(radix)
        } else {
            self.scan_digits(10);
            let fraction = self.bytes.get(self.pos) == Some(&b'.')
                && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit);
            if fraction {
                self.pos += 1;
                self.scan_digits(10);
            }
            if fraction && matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
                self.pos += 1;
                if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                self.scan_digits(10)
            } else {
                true
            }
        };
        if !complete
            || self
                .bytes
                .get(self.pos)
                .is_some_and(|&b| Self::is_ident_cont(b))
        {
            return Err(self.err(start, "malformed number literal"));
        }
        Ok(())
    }

    /// Scan digits of `radix` separated by single underscores; returns
    /// whether at least one digit was read.
    fn scan_digits(&mut self, radix: u32) -> bool {
        let begin = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            let digit = char::from(b).is_digit(radix);
            let separator = b == b'_'
                && self.pos > begin
                && self
                    .bytes
                    .get(self.pos + 1)
                    .is_some_and(|&next| char::from(next).is_digit(radix));
            if !digit && !separator {
                break;
            }
            self.pos += 1;
        }
        self.pos > begin
    }

    fn is_ident_start(b: u8) -> bool {
        b.is_ascii_alphabetic() || b == b'_'
    }

    fn is_ident_cont(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'@'
    }

    fn tokenize(mut self) -> Result<Vec<Token>, LockfileError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                break;
            }
            let start = self.pos;
            let b = self.bytes[self.pos];
            match b {
                b'%' if self.bytes.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    tokens.push(Token {
                        kind: TokenKind::MapOpen,
                        start,
                        end: self.pos,
                    });
                }
                b'{' => {
                    self.pos += 1;
                    tokens.push(Token {
                        kind: TokenKind::LBrace,
                        start,
                        end: self.pos,
                    });
                }
                b'}' => {
                    self.pos += 1;
                    tokens.push(Token {
                        kind: TokenKind::RBrace,
                        start,
                        end: self.pos,
                    });
                }
                b'[' => {
                    self.pos += 1;
                    tokens.push(Token {
                        kind: TokenKind::LBracket,
                        start,
                        end: self.pos,
                    });
                }
                b']' => {
                    self.pos += 1;
                    tokens.push(Token {
                        kind: TokenKind::RBracket,
                        start,
                        end: self.pos,
                    });
                }
                b',' => {
                    self.pos += 1;
                    tokens.push(Token {
                        kind: TokenKind::Comma,
                        start,
                        end: self.pos,
                    });
                }
                b'=' if self.bytes.get(self.pos + 1) == Some(&b'>') => {
                    self.pos += 2;
                    tokens.push(Token {
                        kind: TokenKind::FatArrow,
                        start,
                        end: self.pos,
                    });
                }
                b'"' => {
                    let s = self.scan_quoted(b'"')?;
                    if self.bytes.get(self.pos) == Some(&b':')
                        && self.bytes.get(self.pos + 1) != Some(&b':')
                    {
                        self.pos += 1;
                        tokens.push(Token {
                            kind: TokenKind::QuotedKeyword(s),
                            start,
                            end: self.pos,
                        });
                    } else {
                        tokens.push(Token {
                            kind: TokenKind::String(s),
                            start,
                            end: self.pos,
                        });
                    }
                }
                b'\'' => {
                    let s = self.scan_quoted(b'\'')?;
                    if self.bytes.get(self.pos) == Some(&b':')
                        && self.bytes.get(self.pos + 1) != Some(&b':')
                    {
                        self.pos += 1;
                        tokens.push(Token {
                            kind: TokenKind::QuotedKeyword(s),
                            start,
                            end: self.pos,
                        });
                    } else {
                        tokens.push(Token {
                            kind: TokenKind::String(s),
                            start,
                            end: self.pos,
                        });
                    }
                }
                b':' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'"' | b'\'') {
                        let quote = self.bytes[self.pos];
                        let s = self.scan_quoted(quote)?;
                        tokens.push(Token {
                            kind: TokenKind::Atom(s),
                            start,
                            end: self.pos,
                        });
                    } else if self.pos < self.bytes.len()
                        && Self::is_ident_start(self.bytes[self.pos])
                    {
                        let name_start = self.pos;
                        while self.pos < self.bytes.len()
                            && Self::is_ident_cont(self.bytes[self.pos])
                        {
                            self.pos += 1;
                        }
                        if self.pos < self.bytes.len()
                            && matches!(self.bytes[self.pos], b'?' | b'!')
                        {
                            self.pos += 1;
                        }
                        tokens.push(Token {
                            kind: TokenKind::Atom(self.src[name_start..self.pos].to_owned()),
                            start,
                            end: self.pos,
                        });
                    } else {
                        tokens.push(Token {
                            kind: TokenKind::Colon,
                            start,
                            end: self.pos,
                        });
                    }
                }
                b'0'..=b'9' | b'-'
                    if b.is_ascii_digit()
                        || self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit) =>
                {
                    self.scan_number()?;
                    tokens.push(Token {
                        kind: TokenKind::Number,
                        start,
                        end: self.pos,
                    });
                }
                _ if Self::is_ident_start(b) => {
                    while self.pos < self.bytes.len() && Self::is_ident_cont(self.bytes[self.pos]) {
                        self.pos += 1;
                    }
                    if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'?' | b'!') {
                        self.pos += 1;
                    }
                    let word = self.src[start..self.pos].to_owned();
                    if self.bytes.get(self.pos) == Some(&b':')
                        && self.bytes.get(self.pos + 1) != Some(&b':')
                    {
                        self.pos += 1;
                        tokens.push(Token {
                            kind: TokenKind::IdentKeyword(word),
                            start,
                            end: self.pos,
                        });
                    } else {
                        tokens.push(Token {
                            kind: TokenKind::Ident(word),
                            start,
                            end: self.pos,
                        });
                    }
                }
                _ => {
                    return Err(self.err(
                        start,
                        format!(
                            "unexpected character `{}`",
                            self.src[start..].chars().next().unwrap_or('\0')
                        ),
                    ));
                }
            }
        }
        Ok(tokens)
    }
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// A parsed `mix.lock` expression. Strings and atoms borrow from the token
/// stream; tuple and list elements carry their source text for
/// [`PackageSource::Unrecognised`] payloads.
#[derive(Debug, Clone)]
enum Expr<'a> {
    Map(Vec<(Expr<'a>, Expr<'a>)>),
    Tuple(Vec<(Expr<'a>, &'a str)>),
    List(Vec<(Expr<'a>, &'a str)>),
    String(&'a str),
    Atom(&'a str),
    Other,
}

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, tokens: &'a [Token]) -> Self {
        Self {
            src,
            tokens,
            pos: 0,
        }
    }

    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn peek_offset(&self) -> usize {
        self.peek().map_or(self.src.len(), |t| t.start)
    }

    fn syntax_err(&self, offset: usize, msg: impl Into<String>) -> LockfileError {
        LockfileError::MixSyntax {
            source: MixSyntaxError {
                byte_offset: offset,
                message: msg.into(),
            },
        }
    }

    fn parse_root(&mut self) -> Result<Expr<'a>, LockfileError> {
        let Some(first) = self.peek() else {
            return Err(LockfileError::NotMixMap {
                detail: "empty mix.lock".to_string(),
            });
        };
        if !matches!(first.kind, TokenKind::MapOpen) {
            let _ = self.parse_expr(0)?;
            if let Some(extra) = self.peek() {
                return Err(self.syntax_err(extra.start, "unexpected trailing token"));
            }
            return Err(LockfileError::NotMixMap {
                detail: "top-level expression is not a map literal (%{ ... })".to_string(),
            });
        }
        let expr = self.parse_map(0)?;
        if let Some(extra) = self.peek() {
            return Err(self.syntax_err(extra.start, "unexpected trailing token after map literal"));
        }
        Ok(expr)
    }

    /// Reject a container opened inside `depth` enclosing containers once
    /// that reaches [`MAX_NESTING_DEPTH`].
    fn enter_container(&self, depth: usize) -> Result<(), LockfileError> {
        if depth >= MAX_NESTING_DEPTH {
            return Err(self.syntax_err(self.peek_offset(), "nesting depth limit exceeded"));
        }
        Ok(())
    }

    /// Parse a map whose `%{` is the next token; `depth` counts the
    /// containers enclosing it.
    fn parse_map(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        self.enter_container(depth)?;
        self.pos += 1; // MapOpen
        let mut entries = Vec::new();
        loop {
            match self.peek().map(|t| &t.kind) {
                Some(TokenKind::RBrace) => {
                    self.pos += 1;
                    return Ok(Expr::Map(entries));
                }
                None => {
                    return Err(self.syntax_err(self.src.len(), "unclosed map literal"));
                }
                _ => {}
            }

            entries.push(self.parse_map_entry(depth + 1)?);

            match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Comma) => {
                    self.pos += 1;
                }
                Some(TokenKind::RBrace) => {}
                Some(_) => {
                    return Err(self.syntax_err(self.peek_offset(), "expected `,` or `}` in map"));
                }
                None => {
                    return Err(self.syntax_err(self.src.len(), "unclosed map literal"));
                }
            }
        }
    }

    /// Parse one `key: value` or `key => value` map entry. Both keyword
    /// spellings (`name:` and `"name":`) make an atom key.
    fn parse_map_entry(&mut self, depth: usize) -> Result<(Expr<'a>, Expr<'a>), LockfileError> {
        let tok = self
            .peek()
            .ok_or_else(|| self.syntax_err(self.src.len(), "unexpected end of map entry"))?;
        let key = match &tok.kind {
            TokenKind::QuotedKeyword(key) | TokenKind::IdentKeyword(key) => {
                self.pos += 1;
                Expr::Atom(key)
            }
            _ => {
                let key = self.parse_expr(depth)?;
                let Some(op) = self.peek() else {
                    return Err(self.syntax_err(self.src.len(), "expected `=>` in map entry"));
                };
                if !matches!(op.kind, TokenKind::FatArrow) {
                    return Err(self.syntax_err(op.start, "expected `=>` or `:` in map entry"));
                }
                self.pos += 1;
                key
            }
        };
        Ok((key, self.parse_expr(depth)?))
    }

    /// Parse an expression and return it with its source text.
    fn parse_spanned(&mut self, depth: usize) -> Result<(Expr<'a>, &'a str), LockfileError> {
        let start = self.peek_offset();
        let expr = self.parse_expr(depth)?;
        let end = self
            .tokens
            .get(self.pos.saturating_sub(1))
            .map_or(start, |t| t.end);
        Ok((expr, &self.src[start..end]))
    }

    /// Parse an expression inside `depth` enclosing containers.
    fn parse_expr(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        let tok = self
            .peek()
            .ok_or_else(|| self.syntax_err(self.src.len(), "expected expression"))?;
        match &tok.kind {
            TokenKind::MapOpen => self.parse_map(depth),
            TokenKind::LBrace => Ok(Expr::Tuple(self.parse_delimited(
                TokenKind::RBrace,
                "tuple",
                depth,
            )?)),
            TokenKind::LBracket => Ok(Expr::List(self.parse_delimited(
                TokenKind::RBracket,
                "list",
                depth,
            )?)),
            TokenKind::String(s) => {
                self.pos += 1;
                Ok(Expr::String(s))
            }
            TokenKind::Atom(a) => {
                self.pos += 1;
                Ok(Expr::Atom(a))
            }
            TokenKind::Ident(word) => {
                self.pos += 1;
                if word == "true" || word == "false" || word == "nil" {
                    Ok(Expr::Atom(word))
                } else {
                    Ok(Expr::Other)
                }
            }
            TokenKind::Number => {
                self.pos += 1;
                Ok(Expr::Other)
            }
            // A keyword item such as `branch: "main"` is the 2-tuple
            // `{:branch, "main"}`, as in Elixir.
            TokenKind::IdentKeyword(k) | TokenKind::QuotedKeyword(k) => {
                self.enter_container(depth)?;
                self.pos += 1;
                let key_src = &self.src[tok.start..tok.end - 1];
                let value = self.parse_spanned(depth + 1)?;
                Ok(Expr::Tuple(vec![(Expr::Atom(k), key_src), value]))
            }
            _ => Err(self.syntax_err(tok.start, "unexpected token in expression")),
        }
    }

    /// Parse a tuple or list whose opening token is next; `depth` counts the
    /// containers enclosing it.
    fn parse_delimited(
        &mut self,
        close: TokenKind,
        what: &str,
        depth: usize,
    ) -> Result<Vec<(Expr<'a>, &'a str)>, LockfileError> {
        self.enter_container(depth)?;
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            match self.peek() {
                Some(tok) if tok.kind == close => {
                    self.pos += 1;
                    return Ok(items);
                }
                None => return Err(self.syntax_err(self.src.len(), format!("unclosed {what}"))),
                _ => {}
            }
            items.push(self.parse_spanned(depth + 1)?);

            match self.peek() {
                Some(tok) if tok.kind == TokenKind::Comma => {
                    self.pos += 1;
                }
                Some(tok) if tok.kind == close => {}
                Some(tok) => {
                    return Err(self.syntax_err(tok.start, format!("expected `,` in {what}")));
                }
                None => return Err(self.syntax_err(self.src.len(), format!("unclosed {what}"))),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// AST extraction -> Lockfile
// ---------------------------------------------------------------------------

fn expr_kind(expr: &Expr<'_>) -> &'static str {
    match expr {
        Expr::Map(_) => "map",
        Expr::Tuple(_) => "tuple",
        Expr::List(_) => "list",
        Expr::String(_) => "string",
        Expr::Atom(_) => "atom",
        Expr::Other => "expression",
    }
}

fn bad_entry(name: &str, detail: String) -> LockfileError {
    LockfileError::BadMixEntry {
        name: name.to_owned(),
        detail,
    }
}

fn extract_lockfile(root: &Expr<'_>) -> Result<Lockfile, LockfileError> {
    let Expr::Map(entries) = root else {
        return Err(LockfileError::NotMixMap {
            detail: "top-level expression is not a map literal (%{ ... })".to_string(),
        });
    };

    // Mix reads only atom keys; a repeated key keeps its first position and
    // its last value.
    let mut latest: Vec<(&str, &Expr<'_>)> = Vec::with_capacity(entries.len());
    let mut seen_idx: HashMap<&str, usize> = HashMap::with_capacity(entries.len());
    for (key, value) in entries {
        let Expr::Atom(name) = *key else {
            continue;
        };
        if let Some(&idx) = seen_idx.get(name) {
            latest[idx].1 = value;
        } else {
            seen_idx.insert(name, latest.len());
            latest.push((name, value));
        }
    }

    let packages = latest
        .into_iter()
        .map(|(name, value)| {
            let Expr::Tuple(elements) = value else {
                return Err(bad_entry(
                    name,
                    format!(
                        "expected a tuple as entry value; got {:?}",
                        expr_kind(value)
                    ),
                ));
            };
            let entry = parse_source_tuple(elements, name)?;
            Ok(LockedPackage {
                name: name.to_owned(),
                source: entry.source,
                level: None,
                checksum_outer: entry.checksum_outer,
                checksum_inner: entry.checksum_inner,
            })
        })
        .collect::<Result<_, _>>()?;

    Ok(Lockfile {
        format_version: None,
        packages,
    })
}

fn parse_source_tuple(
    elements: &[(Expr<'_>, &str)],
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    let Some((first, _)) = elements.first() else {
        return Err(bad_entry(dep_name, "source tuple is empty".to_string()));
    };
    let Expr::Atom(tag) = first else {
        return Err(bad_entry(
            dep_name,
            format!(
                "first element of source tuple is not an atom; got {:?}",
                expr_kind(first)
            ),
        ));
    };

    match *tag {
        "hex" => parse_hex_entry(elements, dep_name),
        "git" => parse_git_entry(elements, dep_name),
        _ => {
            let payload = elements[1..]
                .iter()
                .map(|(_, raw)| *raw)
                .collect::<Vec<_>>()
                .join(", ");
            Ok(MixEntry {
                source: PackageSource::Unrecognised {
                    tag: (*tag).to_owned(),
                    payload,
                },
                checksum_outer: None,
                checksum_inner: None,
            })
        }
    }
}

/// Whether `expr` is `nil` or `false`, the values Mix and Hex treat as an
/// unset option.
fn is_unset(expr: &Expr<'_>) -> bool {
    matches!(expr, Expr::Atom("nil" | "false"))
}

/// An optional string field of a hex tuple: absent, unset or `""` is
/// `None`, a string is `Some`, and any other present value is a malformed
/// entry.
fn optional_hex_string(
    elements: &[(Expr<'_>, &str)],
    index: usize,
    field: &str,
    dep_name: &str,
) -> Result<Option<String>, LockfileError> {
    match elements.get(index) {
        None | Some((Expr::String(""), _)) => Ok(None),
        Some((expr, _)) if is_unset(expr) => Ok(None),
        Some((Expr::String(s), _)) => Ok(Some((*s).to_owned())),
        Some((other, _)) => Err(bad_entry(
            dep_name,
            format!(
                "hex tuple[{index}] ({field}) is not a string; got {:?}",
                expr_kind(other)
            ),
        )),
    }
}

fn parse_hex_entry(
    elements: &[(Expr<'_>, &str)],
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.len() < 6 {
        return Err(bad_entry(
            dep_name,
            format!(
                "hex source tuple has {} elements; expected at least 6",
                elements.len()
            ),
        ));
    }

    let Expr::Atom(package) = &elements[1].0 else {
        return Err(bad_entry(
            dep_name,
            format!(
                "hex tuple[1] (package name atom) is not an atom; got {:?}",
                expr_kind(&elements[1].0)
            ),
        ));
    };

    let Expr::String(version) = &elements[2].0 else {
        return Err(bad_entry(
            dep_name,
            format!(
                "hex tuple[2] (version) is not a string; got {:?}",
                expr_kind(&elements[2].0)
            ),
        ));
    };

    let checksum_inner = optional_hex_string(elements, 3, "inner checksum", dep_name)?;

    let tools = match &elements[4].0 {
        Expr::List(tools) => tools.as_slice(),
        unset if is_unset(unset) => &[],
        other => {
            return Err(bad_entry(
                dep_name,
                format!(
                    "hex tuple[4] (build tools) is not a list; got {:?}",
                    expr_kind(other)
                ),
            ));
        }
    };
    let build_tools = tools
        .iter()
        .map(|(tool, _)| match tool {
            Expr::Atom(a) => Ok((*a).to_owned()),
            other => Err(bad_entry(
                dep_name,
                format!(
                    "hex tuple[4] (build tools) holds a non-atom; got {:?}",
                    expr_kind(other)
                ),
            )),
        })
        .collect::<Result<_, _>>()?;

    let repo = optional_hex_string(elements, 6, "repository", dep_name)?;
    let checksum_outer = optional_hex_string(elements, 7, "outer checksum", dep_name)?;

    Ok(MixEntry {
        source: PackageSource::Hex {
            package: (*package).to_owned(),
            version: (*version).to_owned(),
            build_tools,
            repo,
        },
        checksum_outer,
        checksum_inner,
    })
}

fn parse_git_entry(
    elements: &[(Expr<'_>, &str)],
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.len() < 3 {
        return Err(bad_entry(
            dep_name,
            format!(
                "git source tuple has {} elements; expected at least 3",
                elements.len()
            ),
        ));
    }

    let Expr::String(url) = &elements[1].0 else {
        return Err(bad_entry(
            dep_name,
            format!(
                "git tuple[1] (url) is not a string; got {:?}",
                expr_kind(&elements[1].0)
            ),
        ));
    };

    let Expr::String(reference) = &elements[2].0 else {
        return Err(bad_entry(
            dep_name,
            format!(
                "git tuple[2] (ref) is not a string; got {:?}",
                expr_kind(&elements[2].0)
            ),
        ));
    };

    // Element 3 is the keyword list of lock options (`branch:`, `subdir:`,
    // ...); `subdir:` names the package directory inside the repository.
    let options = match elements.get(3) {
        None => &[][..],
        Some((Expr::List(options), _)) => options.as_slice(),
        Some((other, _)) => {
            return Err(bad_entry(
                dep_name,
                format!(
                    "git tuple[3] (options) is not a list; got {:?}",
                    expr_kind(other)
                ),
            ));
        }
    };
    let mut sub_dir = None;
    for (option, _) in options {
        let Expr::Tuple(pair) = option else {
            continue;
        };
        if let [(Expr::Atom("subdir"), _), (value, _)] = pair.as_slice() {
            if is_unset(value) {
                sub_dir = None;
                continue;
            }
            let Expr::String(dir) = value else {
                return Err(bad_entry(
                    dep_name,
                    format!(
                        "git option subdir is not a string; got {:?}",
                        expr_kind(value)
                    ),
                ));
            };
            sub_dir = Some((*dir).to_owned());
        }
    }

    Ok(MixEntry {
        source: PackageSource::Git {
            url: (*url).to_owned(),
            reference: (*reference).to_owned(),
            sub_dir,
        },
        checksum_outer: None,
        checksum_inner: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quoted_atom_keys_and_duplicate_last_wins() {
        let lock = r#"%{
  :'single_quoted' => {:hex, :single_quoted, "1.0.0", "aaaa", [:mix], [], "hexpm", "bbbb"},
  :'single_quoted' => {:hex, :single_quoted, "2.0.0", "cccc", [:mix], [], "hexpm", "dddd"},
  :"double_quoted" => {:hex, :double_quoted, "0.5.0", "eeee", [:mix], [], "hexpm", "ffff"}
}"#;
        let parsed =
            parse_mix_lock(lock.as_bytes()).expect("mix.lock with single-quoted atom should parse");
        assert_eq!(parsed.packages.len(), 2);
        assert_eq!(parsed.packages[0].name, "single_quoted");
        assert!(
            matches!(
                &parsed.packages[0].source,
                PackageSource::Hex { package, version, .. }
                    if package == "single_quoted" && version == "2.0.0"
            ),
            "unexpected source: {:?}",
            parsed.packages[0].source
        );
        assert_eq!(parsed.packages[1].name, "double_quoted");
    }
}
