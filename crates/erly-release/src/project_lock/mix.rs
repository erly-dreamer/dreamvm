//! Pure-Rust lexical scanner and parser for Elixir `mix.lock` map literals.
//!
//! `mix.lock` is an Elixir map literal that Mix writes and evaluates via
//! `Code.eval_file/1`. Both map-key forms are supported:
//! - `"name": {:hex, ...}` (keyword-list `:` form)
//! - `"name" => {:hex, ...}` (fat-arrow `=>` form)
//!
//! This parser uses a self-contained pure-Rust Elixir term lexical scanner and
//! bounded recursive-descent parser (no `tree-sitter`, zero C dependencies).

use std::fmt;

use super::error::LockfileError;
use super::types::{LockedPackage, Lockfile, PackageSource};

/// Maximum nesting depth permitted in a `mix.lock` literal.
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
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'\'' => out.push('\''),
                    b'#' => out.push('#'),
                    other => {
                        out.push('\\');
                        out.push(other as char);
                    }
                }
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
                    if self.pos < self.bytes.len() && self.bytes[self.pos] == b'"' {
                        let s = self.scan_quoted(b'"')?;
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
                    if b == b'-' {
                        self.pos += 1;
                    }
                    while self.pos < self.bytes.len()
                        && (self.bytes[self.pos].is_ascii_alphanumeric()
                            || matches!(self.bytes[self.pos], b'_' | b'.'))
                    {
                        self.pos += 1;
                    }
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

#[derive(Debug, Clone)]
enum Expr<'a> {
    Map(Vec<(Expr<'a>, Expr<'a>, &'a str)>),
    Tuple(Vec<(Expr<'a>, &'a str)>),
    List(Vec<(Expr<'a>, &'a str)>),
    #[allow(dead_code)]
    Pair(Box<Expr<'a>>, Box<Expr<'a>>),
    String(String),
    Atom(String),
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

    fn parse_map(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        if depth >= MAX_NESTING_DEPTH {
            return Err(self.syntax_err(self.peek_offset(), "nesting depth limit exceeded"));
        }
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

            let entry = self.parse_map_entry(depth + 1)?;
            entries.push(entry);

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

    fn parse_map_entry(
        &mut self,
        depth: usize,
    ) -> Result<(Expr<'a>, Expr<'a>, &'a str), LockfileError> {
        let tok = self
            .peek()
            .ok_or_else(|| self.syntax_err(self.src.len(), "unexpected end of map entry"))?;
        match &tok.kind {
            TokenKind::QuotedKeyword(key) => {
                let k = Expr::String(key.clone());
                self.pos += 1;
                let v_start = self.peek_offset();
                let val = self.parse_expr(depth)?;
                let v_end = self
                    .tokens
                    .get(self.pos.saturating_sub(1))
                    .map_or(v_start, |t| t.end);
                Ok((k, val, &self.src[v_start..v_end]))
            }
            TokenKind::IdentKeyword(key) => {
                let k = Expr::Atom(key.clone());
                self.pos += 1;
                let v_start = self.peek_offset();
                let val = self.parse_expr(depth)?;
                let v_end = self
                    .tokens
                    .get(self.pos.saturating_sub(1))
                    .map_or(v_start, |t| t.end);
                Ok((k, val, &self.src[v_start..v_end]))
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
                let v_start = self.peek_offset();
                let val = self.parse_expr(depth)?;
                let v_end = self
                    .tokens
                    .get(self.pos.saturating_sub(1))
                    .map_or(v_start, |t| t.end);
                Ok((key, val, &self.src[v_start..v_end]))
            }
        }
    }

    fn parse_expr(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        if depth >= MAX_NESTING_DEPTH {
            return Err(self.syntax_err(self.peek_offset(), "nesting depth limit exceeded"));
        }
        let tok = self
            .peek()
            .ok_or_else(|| self.syntax_err(self.src.len(), "expected expression"))?;
        match &tok.kind {
            TokenKind::MapOpen => self.parse_map(depth + 1),
            TokenKind::LBrace => self.parse_tuple(depth + 1),
            TokenKind::LBracket => self.parse_list(depth + 1),
            TokenKind::String(s) => {
                self.pos += 1;
                Ok(Expr::String(s.clone()))
            }
            TokenKind::Atom(a) => {
                self.pos += 1;
                Ok(Expr::Atom(a.clone()))
            }
            TokenKind::Ident(word) => {
                self.pos += 1;
                if word == "true" || word == "false" || word == "nil" {
                    Ok(Expr::Atom(word.clone()))
                } else {
                    Ok(Expr::Other)
                }
            }
            TokenKind::Number => {
                self.pos += 1;
                Ok(Expr::Other)
            }
            TokenKind::IdentKeyword(k) => {
                let key = Expr::Atom(k.clone());
                self.pos += 1;
                let val = self.parse_expr(depth + 1)?;
                Ok(Expr::Pair(Box::new(key), Box::new(val)))
            }
            TokenKind::QuotedKeyword(k) => {
                let key = Expr::String(k.clone());
                self.pos += 1;
                let val = self.parse_expr(depth + 1)?;
                Ok(Expr::Pair(Box::new(key), Box::new(val)))
            }
            _ => Err(self.syntax_err(tok.start, "unexpected token in expression")),
        }
    }

    fn parse_delimited(
        &mut self,
        close: TokenKind,
        what: &str,
        depth: usize,
    ) -> Result<Vec<(Expr<'a>, &'a str)>, LockfileError> {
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
            let start = self.peek_offset();
            let item = self.parse_expr(depth)?;
            let end = self
                .tokens
                .get(self.pos.saturating_sub(1))
                .map_or(start, |t| t.end);
            items.push((item, &self.src[start..end]));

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

    fn parse_tuple(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        Ok(Expr::Tuple(self.parse_delimited(
            TokenKind::RBrace,
            "tuple",
            depth,
        )?))
    }

    fn parse_list(&mut self, depth: usize) -> Result<Expr<'a>, LockfileError> {
        Ok(Expr::List(self.parse_delimited(
            TokenKind::RBracket,
            "list",
            depth,
        )?))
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
        Expr::Pair(_, _) => "pair",
        Expr::String(_) => "string",
        Expr::Atom(_) => "atom",
        Expr::Other => "expression",
    }
}

fn extract_lockfile(root: &Expr<'_>) -> Result<Lockfile, LockfileError> {
    let Expr::Map(entries) = root else {
        return Err(LockfileError::NotMixMap {
            detail: "top-level expression is not a map literal (%{ ... })".to_string(),
        });
    };

    let mut packages = Vec::new();
    for (key, value, _) in entries {
        let Expr::String(name) = key else {
            continue;
        };
        let Expr::Tuple(elements) = value else {
            return Err(LockfileError::BadMixEntry {
                name: name.clone(),
                detail: format!(
                    "expected a tuple as entry value; got {:?}",
                    expr_kind(value)
                ),
            });
        };
        let entry = parse_source_tuple(elements, name)?;
        packages.push(LockedPackage {
            name: name.clone(),
            source: entry.source,
            level: None,
            checksum_outer: entry.checksum_outer,
            checksum_inner: entry.checksum_inner,
        });
    }

    Ok(Lockfile {
        format_version: None,
        packages,
    })
}

fn parse_source_tuple(
    elements: &[(Expr<'_>, &str)],
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.is_empty() {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: "source tuple is empty".to_string(),
        });
    }
    let Expr::Atom(tag) = &elements[0].0 else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "first element of source tuple is not an atom; got {:?}",
                expr_kind(&elements[0].0)
            ),
        });
    };

    match tag.as_str() {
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
                    tag: tag.clone(),
                    payload,
                },
                checksum_outer: None,
                checksum_inner: None,
            })
        }
    }
}

fn parse_hex_entry(
    elements: &[(Expr<'_>, &str)],
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.len() < 6 {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex source tuple has {} elements; expected at least 6",
                elements.len()
            ),
        });
    }

    let Expr::Atom(package) = &elements[1].0 else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex tuple[1] (package name atom) is not an atom; got {:?}",
                expr_kind(&elements[1].0)
            ),
        });
    };

    let Expr::String(version) = &elements[2].0 else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex tuple[2] (version) is not a string; got {:?}",
                expr_kind(&elements[2].0)
            ),
        });
    };

    let checksum_inner = match &elements[3].0 {
        Expr::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };

    let build_tools = match &elements[4].0 {
        Expr::List(items) => items
            .iter()
            .filter_map(|(item, _)| match item {
                Expr::Atom(a) => Some(a.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };

    let repo = match elements.get(6) {
        Some((Expr::String(s), _)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };

    let checksum_outer = match elements.get(7) {
        Some((Expr::String(s), _)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };

    Ok(MixEntry {
        source: PackageSource::Hex {
            package: package.clone(),
            version: version.clone(),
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
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git source tuple has {} elements; expected at least 3",
                elements.len()
            ),
        });
    }

    let Expr::String(url) = &elements[1].0 else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git tuple[1] (url) is not a string; got {:?}",
                expr_kind(&elements[1].0)
            ),
        });
    };

    let Expr::String(reference) = &elements[2].0 else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git tuple[2] (ref) is not a string; got {:?}",
                expr_kind(&elements[2].0)
            ),
        });
    };

    Ok(MixEntry {
        source: PackageSource::Git {
            url: url.clone(),
            reference: reference.clone(),
            sub_dir: None,
        },
        checksum_outer: None,
        checksum_inner: None,
    })
}
