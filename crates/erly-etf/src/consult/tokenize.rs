//! Lexer: produces a `Vec<Token>` from Erlang source bytes.
//!
//! Covers only the token shapes that appear in `file:consult/1`-acceptable
//! source: atoms, integers (decimal and base-prefixed), floats, strings,
//! char literals, punctuation (`{`, `}`, `[`, `]`, `<<`, `>>`, `#`, `=>`,
//! `,`, `|`, `.`), and the `fun` keyword (for export-form detection).
//! Comments (`%...` to EOL) are stripped during tokenisation.
//!
//! Position tracking: `line` and `col` are 1-indexed character columns.
//! Newlines (`\n`, `\r\n`, `\r`) advance `line` and reset `col` to 1.
//!
//! Reference: `lib/stdlib/src/erl_scan.erl` in the OTP source tree.

use std::borrow::Cow;

use super::error::{ParseError, ParseErrorKind};

pub(super) const FILE_ENCODING_SCAN_LIMIT: usize = 512;

/// A single lexical token with source position.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) line: u32,
    pub(crate) col: u32,
}

/// The shape of a token.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TokenKind {
    /// An unquoted atom or keyword starting with a lowercase Latin-1 letter.
    Atom(String),
    /// A single-quoted atom (already unescaped).
    QuotedAtom(String),
    /// An integer literal (decimal or base-prefixed). Stored as raw string
    /// so the parser can choose the right `Term` variant.
    Integer(String),
    /// A negative integer literal (`-NNN` or `-BASE#DIGITS`). Stored with
    /// the minus sign included.
    NegativeInteger(String),
    /// A float literal. Stored as the raw source string.
    Float(String),
    /// A negative float literal (minus included).
    NegativeFloat(String),
    /// A unary `+` prefix operator token (standalone, no operand attached).
    Plus,
    /// A unary `-` prefix operator token (standalone, emitted when `-` is
    /// not immediately followed by a digit -- i.e. `- 42` with whitespace).
    Minus,
    /// A double-quoted string (already unescaped, as Unicode codepoints).
    ///
    /// Each `u32` is a character's codepoint value. The parser converts
    /// each one to `Term::SmallInteger` (0..=255) or `Term::Integer` (> 255).
    StringLit(Vec<u32>),
    /// A char literal (`$x`, `$\n`, etc.). Stored as the codepoint value.
    CharLit(u32),
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `<<`
    LtLt,
    /// `>>`
    GtGt,
    /// `(` (only in a parenthesized binary segment size, `<<1:(8)>>`)
    LParen,
    /// `)`
    RParen,
    /// `#`
    Hash,
    /// `=>`
    FatArrow,
    /// `,`
    Comma,
    /// `|`
    Pipe,
    /// `.` (top-level term terminator)
    Dot,
    /// A `.` whose follower keeps `erl_scan` from treating it as a
    /// terminator (`a.b`): the scanner emits an un-grammatical `.`
    /// punctuation token there, which `erl_parse` rejects in every
    /// position, so `a.b.` is one parse error rather than a two-term
    /// consult file.
    MidTermDot,
    /// `:` (used in `fun M:F/A`)
    Colon,
    /// `/` (used in `fun M:F/A` and binary size specs)
    Slash,
    /// `fun`
    Fun,
    /// `>` (used in bit-size specs after `:`)
    Gt,
    /// `:=` (map update, not supported but tokenised to give a better error)
    ColonEq,
}

/// Tokenise `source` into a list of tokens.
///
/// Returns `Err(ParseError)` on the first unrecoverable lex error.
pub(crate) fn tokenize(
    source: &[u8],
    encoding_scan_limit: Option<usize>,
) -> Result<Vec<Token>, ParseError> {
    let text = source_text(source, encoding_scan_limit).map_err(|e| {
        // `valid_up_to` bounds a valid UTF-8 prefix; derive the 1-indexed
        // line/column of the offending byte from it, matching the lexer's
        // line convention (`\r\n` folds into one newline) instead of
        // pinning every error to 1:1.
        let mut line = 1;
        let mut col = 1;
        let mut after_cr = false;
        for c in core::str::from_utf8(&source[..e.valid_up_to()])
            .unwrap_or("")
            .chars()
        {
            match c {
                '\n' if after_cr => {}
                '\n' | '\r' => {
                    line += 1;
                    col = 1;
                }
                _ => col += 1,
            }
            after_cr = c == '\r';
        }
        ParseError {
            line,
            col,
            kind: ParseErrorKind::InvalidUtf8 {
                detail: e.to_string(),
            },
        }
    })?;
    Lexer::new(&text).run()
}

fn source_text(
    bytes: &[u8],
    encoding_scan_limit: Option<usize>,
) -> Result<Cow<'_, str>, std::str::Utf8Error> {
    if declares_latin1(bytes, encoding_scan_limit) {
        Ok(Cow::Owned(bytes.iter().copied().map(char::from).collect()))
    } else {
        std::str::from_utf8(bytes).map(Cow::Borrowed)
    }
}

/// Search comments on the first two lines for the first encoding declaration.
/// OTP's file reader scans at most 512 bytes. Its binary reader has no byte cap.
pub(super) fn declares_latin1(bytes: &[u8], scan_limit: Option<usize>) -> bool {
    let head = &bytes[..scan_limit.unwrap_or(bytes.len()).min(bytes.len())];
    for line in head.split_inclusive(|&b| b == b'\n').take(2) {
        let Some(comment) = line.iter().position(|&b| b == b'%') else {
            continue;
        };
        let comment = &line[comment + 1..];
        for (start, word) in comment.windows(b"coding".len()).enumerate() {
            if word != b"coding" {
                continue;
            }
            let mut rest = comment[start + word.len()..].iter();
            if !matches!(rest.find(|&&b| b != b' '), Some(b':' | b'=')) {
                continue;
            }
            let label = rest.as_slice();
            let start = label.iter().position(|&b| b != b' ').unwrap_or(label.len());
            let label = &label[start..];
            let end = label
                .iter()
                .position(|b| !b.is_ascii_alphanumeric() && *b != b'-')
                .unwrap_or(label.len());
            if end == label.len() && scan_limit.is_some_and(|limit| bytes.len() >= limit) {
                return false;
            }
            let mut parts = label[..end].split(|&b| b == b'-');
            return parts
                .next()
                .is_some_and(|part| part.eq_ignore_ascii_case(b"latin"))
                && parts.next() == Some(b"1");
        }
    }
    false
}

/// OTP's `?WHITE_SPACE` class (erl_scan.erl:450-452): ASCII code 0..=32
/// plus the Latin-1 range 0x80..=0xA0. `erl_scan` treats every character
/// in these ranges as inter-token whitespace.
fn is_otp_whitespace(c: char) -> bool {
    let cp = c as u32;
    cp <= 0x20 || (0x80..=0xA0).contains(&cp)
}

pub(super) fn is_atom_start(c: char) -> bool {
    matches!(c, 'a'..='z' | '\u{df}'..='\u{f6}' | '\u{f8}'..='\u{ff}')
}

fn is_variable_start(c: char) -> bool {
    matches!(c, 'A'..='Z' | '_' | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{de}')
}

fn is_identifier_char(c: char) -> bool {
    is_atom_start(c) || is_variable_start(c) || c.is_ascii_digit() || c == '@'
}

// ---------------------------------------------------------------------------
// Unicode scalar value check
// ---------------------------------------------------------------------------

/// Mirrors OTP's `?UNICODE(C)` macro from `erl_scan.erl:464-468`:
/// reject surrogates (`0xD800..=0xDFFF`), non-characters
/// (`0xFFFE`, `0xFFFF`), and values above `0x10FFFF`.
///
/// Rust's `char` type already excludes surrogates and values >0x10FFFF at
/// the type level, so for raw `char` inputs the only practical gap is
/// 0xFFFE and 0xFFFF.
fn is_unicode_scalar(val: u32) -> bool {
    (val < 0xD800) || (val > 0xDFFF && val < 0xFFFE) || (val > 0xFFFF && val <= 0x10FFFF)
}

// ---------------------------------------------------------------------------
// Lexer internals
// ---------------------------------------------------------------------------

struct Lexer<'a> {
    rest: &'a str,
    line: u32,
    col: u32,
}

impl<'a> Lexer<'a> {
    fn new(text: &'a str) -> Self {
        Lexer {
            rest: text,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn peek2(&self) -> Option<char> {
        let mut chars = self.rest.chars();
        chars.next()?;
        chars.next()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.rest = &self.rest[c.len_utf8()..];
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else if c == '\r' {
            // \r\n is treated as one newline; bare \r also advances line.
            self.line += 1;
            self.col = 1;
            // consume the \n of \r\n if present
            if self.rest.starts_with('\n') {
                self.rest = &self.rest[1..];
            }
        } else {
            self.col += 1;
        }
        Some(c)
    }

    /// Advance for literal-content scanning: like [`Self::advance`], but
    /// also reports whether a `\r\n` pair was folded into the returned
    /// `\r`. Line accounting folds the pair into one newline, but the
    /// literal keeps both characters: OTP scans `"a\r\nb"` to the
    /// string `"a\r\nb"` with both codepoints (probed on OTP 29.1.2), so
    /// the folded `\n` is re-appended by the caller.
    fn advance_literal_char(&mut self) -> Option<(char, bool)> {
        let folds_lf = self.peek() == Some('\r') && self.peek2() == Some('\n');
        let c = self.advance()?;
        Some((c, folds_lf))
    }

    fn cur_pos(&self) -> (u32, u32) {
        (self.line, self.col)
    }

    fn err(&self, kind: ParseErrorKind) -> ParseError {
        let (line, col) = self.cur_pos();
        ParseError { line, col, kind }
    }

    fn err_at(&self, line: u32, col: u32, kind: ParseErrorKind) -> ParseError {
        ParseError { line, col, kind }
    }

    fn run(&mut self) -> Result<Vec<Token>, ParseError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_whitespace_and_comments();
            let Some(c) = self.peek() else { break };
            let (line, col) = self.cur_pos();
            let kind = self.lex_one(c)?;
            // OTP erl_scan.erl:1502-1505 (scan_string_concat/6): after a
            // string token closes, if the very next character (with no
            // intervening whitespace) is `"`, that is a scan error.  We
            // detect this here, before the next iteration would call
            // skip_whitespace_and_comments and mask the adjacency.
            if matches!(kind, TokenKind::StringLit(_)) && self.peek() == Some('"') {
                return Err(self.err(ParseErrorKind::AdjacentStringLiterals));
            }
            tokens.push(Token { kind, line, col });
        }
        Ok(tokens)
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some('%') => {
                    // comment: skip to end of line
                    while let Some(c) = self.advance() {
                        if c == '\n' || c == '\r' {
                            break;
                        }
                    }
                }
                Some(c) if is_otp_whitespace(c) => {
                    self.advance();
                }
                _ => break,
            }
        }
    }

    fn lex_one(&mut self, c: char) -> Result<TokenKind, ParseError> {
        match c {
            '{' => {
                self.advance();
                Ok(TokenKind::LBrace)
            }
            '}' => {
                self.advance();
                Ok(TokenKind::RBrace)
            }
            '[' => {
                self.advance();
                Ok(TokenKind::LBracket)
            }
            ']' => {
                self.advance();
                Ok(TokenKind::RBracket)
            }
            '#' => {
                self.advance();
                Ok(TokenKind::Hash)
            }
            '(' => {
                self.advance();
                Ok(TokenKind::LParen)
            }
            ')' => {
                self.advance();
                Ok(TokenKind::RParen)
            }
            ',' => {
                self.advance();
                Ok(TokenKind::Comma)
            }
            '|' => {
                self.advance();
                Ok(TokenKind::Pipe)
            }
            '/' => {
                self.advance();
                Ok(TokenKind::Slash)
            }
            '>' => {
                self.advance();
                if self.peek() == Some('>') {
                    self.advance();
                    Ok(TokenKind::GtGt)
                } else {
                    Ok(TokenKind::Gt)
                }
            }
            '<' => {
                let (line, col) = self.cur_pos();
                self.advance();
                if self.peek() == Some('<') {
                    self.advance();
                    Ok(TokenKind::LtLt)
                } else {
                    Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::UnexpectedToken {
                            expected: "<<",
                            found: "<".to_string(),
                        },
                    ))
                }
            }
            '.' => {
                self.advance();
                // OTP `scan_dot` (erl_scan.erl:863-887): a period
                // terminates a term before a `%` comment, end-of-input,
                // or any `?WHITE_SPACE` character.
                match self.peek() {
                    Some(c) if c == '%' || is_otp_whitespace(c) => Ok(TokenKind::Dot),
                    None => Ok(TokenKind::Dot),
                    // Any other follower scans as `erl_scan`'s
                    // un-grammatical `.` punctuation token, which
                    // `erl_parse` rejects in every position: `a.b.` is
                    // one parse error like OTP's "syntax error before:
                    // '.'", not a two-term consult file.
                    Some(_) => Ok(TokenKind::MidTermDot),
                }
            }
            ':' => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    Ok(TokenKind::ColonEq)
                } else {
                    Ok(TokenKind::Colon)
                }
            }
            '=' => {
                let (line, col) = self.cur_pos();
                self.advance();
                if self.peek() == Some('>') {
                    self.advance();
                    Ok(TokenKind::FatArrow)
                } else {
                    Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::UnexpectedToken {
                            expected: "=>",
                            found: "=".to_string(),
                        },
                    ))
                }
            }
            '+' => {
                self.advance();
                Ok(TokenKind::Plus)
            }
            '-' => self.lex_negative(),
            '"' => self.lex_string(),
            '\'' => self.lex_quoted_atom(),
            '$' => self.lex_char(),
            '0'..='9' => self.lex_number(),
            c if is_atom_start(c) => self.lex_atom(),
            c if is_variable_start(c) => {
                // Variable or _ -- surface as UnsupportedSyntax, reported at
                // the variable's first character. The position is captured
                // before the identifier is consumed: reporting it afterwards
                // pointed one past the end of the name, so `Foo.` blamed
                // column 4. Every other error site in the parser blames the
                // offending token's own start, and so does OTP -- `erl_parse`
                // answers `bad term` at `first_location(Expr)`
                // (erl_parse.yrl:1494).
                let (line, col) = self.cur_pos();
                self.advance();
                // consume rest of ident
                while let Some(c) = self.peek() {
                    if is_identifier_char(c) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                Err(self.err_at(
                    line,
                    col,
                    ParseErrorKind::UnsupportedSyntax { shape: "variable" },
                ))
            }
            other => {
                let (line, col) = self.cur_pos();
                self.advance();
                Err(self.err_at(
                    line,
                    col,
                    ParseErrorKind::UnexpectedToken {
                        expected: "term",
                        found: other.to_string(),
                    },
                ))
            }
        }
    }

    // -----------------------------------------------------------------------
    // Negative numbers
    // -----------------------------------------------------------------------

    fn lex_negative(&mut self) -> Result<TokenKind, ParseError> {
        self.advance(); // consume '-'
        match self.peek() {
            Some(c) if c.is_ascii_digit() => {
                // `-` immediately followed by a digit: eagerly produce a
                // NegativeInteger / NegativeFloat token (the fast path that
                // avoids two-token overhead for the common `-42` case).
                let inner = self.lex_number_raw()?;
                let with_sign = format!("-{inner}");
                if is_float_literal(&inner) {
                    Ok(TokenKind::NegativeFloat(with_sign))
                } else {
                    Ok(TokenKind::NegativeInteger(with_sign))
                }
            }
            _ => {
                // `-` followed by whitespace or another term-starter (e.g.
                // `- 42`, `-$a`): emit a standalone Minus token; the parser
                // handles the prefix-op semantics.
                Ok(TokenKind::Minus)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Numbers
    // -----------------------------------------------------------------------

    // Classifies a scanned number literal as float vs integer. A based
    // integer (`BASE#DIGITS`) is always an integer even when its digits
    // include `e`/`E` (hex `0xE`) -- the `#` short-circuits the float check.
    // A based form never reaches the float-collecting branch of
    // `lex_number_raw`, so a `.` cannot appear after `#` here.
    fn lex_number(&mut self) -> Result<TokenKind, ParseError> {
        let raw = self.lex_number_raw()?;
        if is_float_literal(&raw) {
            Ok(TokenKind::Float(raw))
        } else {
            Ok(TokenKind::Integer(raw))
        }
    }

    /// Scan the raw text of an integer or float literal (no leading `-`).
    ///
    /// Underscore digit separators are accepted (and stripped) in every
    /// numeric position -- decimal, based, fraction, and exponent -- to
    /// match OTP's `erl_scan`. A `_` is consumed only when it sits between
    /// two valid digits of the position it appears in (`scan_number` /
    /// `scan_based_num` clauses in `lib/stdlib/src/erl_scan.erl`: the
    /// `[$_,Next|Cs] when ?DIGIT(Next) andalso ?DIGIT(Prev)` guard). The
    /// separators are removed here so the raw string handed to the parser
    /// is already underscore-free, mirroring OTP's `remove_digit_separators`.
    ///
    /// A number literal must end at a non-name character. `erl_scan` refuses
    /// `1_`, `12abc`, `1e`, `16#f_` and `1.a` outright rather than splitting
    /// them into a number plus a following token: `scan_number`,
    /// `scan_based_num`, `scan_fraction` and `scan_based_fraction` each carry
    /// a `when ?NAMECHAR(C)` clause raising `{illegal,integer}` or
    /// `{illegal,float}` (`lib/stdlib/src/erl_scan.erl:1826-1827` and
    /// `:1844-1845`, `:1887-1888` and `:1891-1892`, `:2008-2009`,
    /// `:2036-2037`). Every one of those reports at
    /// `Col` -- the literal's own first column, not the offending character
    /// -- so all failures here are reported at the position captured on
    /// entry. Splitting instead would make `parse_terms(b"1.a.")` two terms
    /// where OTP has a scan error.
    fn lex_number_raw(&mut self) -> Result<String, ParseError> {
        let (line, col) = self.cur_pos();
        let s = self.lex_number_text(line, col)?;
        // A name character butting up against the end of the literal.
        if let Some(c) = self.peek().filter(|&c| is_name_char(c)) {
            let detail = format!("number literal {s} is followed by name character {c:?}");
            let kind = if is_float_literal(&s) {
                ParseErrorKind::BadFloat { detail }
            } else {
                ParseErrorKind::BadInteger { detail }
            };
            return Err(self.err_at(line, col, kind));
        }
        Ok(s)
    }

    /// Scan the literal text itself; `lex_number_raw` adds the terminator
    /// check. `line` / `col` are the literal's first character, where OTP
    /// reports every scan failure over a number.
    fn lex_number_text(&mut self, line: u32, col: u32) -> Result<String, ParseError> {
        let mut s = String::new();
        // Collect leading decimal digits.
        self.collect_digits(&mut s, |c| c.is_ascii_digit());
        // Check for base-prefixed integer: NNN#DIGITS
        if self.peek() == Some('#') {
            s.push('#');
            self.advance();
            // Collect base digits (alphanumeric: base may exceed 10).
            let len_before = s.len();
            self.collect_digits(&mut s, |c| c.is_alphanumeric());
            if s.len() == len_before {
                return Err(self.err_at(
                    line,
                    col,
                    ParseErrorKind::BadInteger {
                        detail: format!("base-prefixed integer missing digits: {s}"),
                    },
                ));
            }
            return Ok(s);
        }
        // Check for float: decimal point followed by digit.
        if self.peek() == Some('.') && self.peek2().is_some_and(|c| c.is_ascii_digit()) {
            s.push('.');
            self.advance();
            self.collect_digits(&mut s, |c| c.is_ascii_digit());
            // Optional exponent.
            if matches!(self.peek(), Some('e') | Some('E')) {
                s.push(self.advance().unwrap());
                if matches!(self.peek(), Some('+') | Some('-')) {
                    s.push(self.advance().unwrap());
                }
                let len_before = s.len();
                self.collect_digits(&mut s, |c| c.is_ascii_digit());
                if s.len() == len_before {
                    return Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::BadFloat {
                            detail: format!("float exponent missing digits: {s}"),
                        },
                    ));
                }
            }
            return Ok(s);
        }
        // `.` followed by a name character is a malformed float, not an
        // integer plus a terminating dot: `scan_number([$.,C|_]) when
        // ?NAMECHAR(C)` raises `{illegal,float}` (erl_scan.erl:1826-1827).
        // The `.`-then-digit case above already took the float branch, so
        // reaching here with a name character after the `.` means neither.
        // The based branch returned earlier and does not come through here:
        // `16#ff.a` is a based *float* in OTP (255.625), not an error, and
        // erly does not implement based floats yet.
        if self.peek() == Some('.') && self.peek2().is_some_and(is_name_char) {
            let c = self.peek2().unwrap_or_default();
            return Err(self.err_at(
                line,
                col,
                ParseErrorKind::BadFloat {
                    detail: format!(
                        "decimal point after {s} is followed by name character \
                         {c:?}, not a fraction digit"
                    ),
                },
            ));
        }
        Ok(s)
    }

    /// Consume a run of digits accepted by `is_digit`, appending them to `s`.
    ///
    /// Underscore separators sandwiched between two such digits are consumed
    /// but not appended (OTP strips them before integer conversion). A `_`
    /// not preceded by a collected digit, or not followed by another digit,
    /// stops the run and is left for the caller, matching OTP's
    /// between-digits-only `?DIGIT(Next) andalso ?DIGIT(Prev)` guard.
    fn collect_digits(&mut self, s: &mut String, is_digit: impl Fn(char) -> bool) {
        let mut last_was_digit = false;
        while let Some(c) = self.peek() {
            if is_digit(c) {
                s.push(c);
                self.advance();
                last_was_digit = true;
            } else if c == '_' && last_was_digit && self.peek2().is_some_and(&is_digit) {
                // Between-digits separator: drop it, keep scanning.
                self.advance();
            } else {
                break;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Atoms
    // -----------------------------------------------------------------------

    fn lex_atom(&mut self) -> Result<TokenKind, ParseError> {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if is_identifier_char(c) {
                s.push(c);
                self.advance();
            } else {
                break;
            }
        }
        // 'fun' is the only keyword we need to distinguish.
        if s == "fun" {
            return Ok(TokenKind::Fun);
        }
        Ok(TokenKind::Atom(s))
    }

    fn lex_quoted_atom(&mut self) -> Result<TokenKind, ParseError> {
        let (start_line, start_col) = self.cur_pos();
        self.advance(); // consume opening '
        let mut s = Vec::<u8>::new();
        loop {
            match self.advance_literal_char() {
                None => {
                    return Err(self.err_at(
                        start_line,
                        start_col,
                        ParseErrorKind::UnterminatedAtom,
                    ));
                }
                // A folded pair is always `\r`, so the quote and
                // backslash arms below cannot match one.
                Some(('\'', false)) => break,
                Some(('\\', false)) => {
                    let (byte, folded_lf) = self.parse_escape().map_err(|e| ParseError {
                        line: e.line,
                        col: e.col,
                        kind: match e.kind {
                            ParseErrorKind::BadStringEscape { detail } => {
                                ParseErrorKind::BadAtomEscape { detail }
                            }
                            other => other,
                        },
                    })?;
                    // Escape may produce multi-byte UTF-8 for high codepoints.
                    encode_codepoint(byte, &mut s);
                    // A folded raw \r\n keeps both characters in the
                    // literal; the fold is line accounting only.
                    if folded_lf {
                        encode_char_utf8('\n', &mut s);
                    }
                }
                Some((c, folds_lf)) => {
                    let cp = c as u32;
                    if !is_unicode_scalar(cp) {
                        return Err(self.err(ParseErrorKind::IllegalCharacter { codepoint: cp }));
                    }
                    encode_char_utf8(c, &mut s);
                    if folds_lf {
                        encode_char_utf8('\n', &mut s);
                    }
                }
            }
        }
        let name = String::from_utf8(s).map_err(|e| ParseError {
            line: start_line,
            col: start_col,
            kind: ParseErrorKind::InvalidUtf8 {
                detail: e.to_string(),
            },
        })?;
        // OTP: atom length is capped at 255 Unicode characters
        // (MAX_ATOM_CHARACTERS, per erts/emulator/beam/atom.h:29).
        // `erlang:atom_length/1` returns the character length, not byte length.
        let char_count = name.chars().count();
        if char_count > 255 {
            return Err(self.err_at(
                start_line,
                start_col,
                ParseErrorKind::AtomTooLong {
                    detail: format!("atom '{name}' is {char_count} characters, max 255"),
                },
            ));
        }
        Ok(TokenKind::QuotedAtom(name))
    }

    // -----------------------------------------------------------------------
    // Strings
    // -----------------------------------------------------------------------

    fn lex_string(&mut self) -> Result<TokenKind, ParseError> {
        let (start_line, start_col) = self.cur_pos();
        self.advance(); // consume opening "
        let mut codepoints = Vec::<u32>::new();
        loop {
            match self.advance_literal_char() {
                None => {
                    return Err(self.err_at(
                        start_line,
                        start_col,
                        ParseErrorKind::UnterminatedString,
                    ));
                }
                // A folded pair is always `\r`, so the quote and
                // backslash arms below cannot match one.
                Some(('"', false)) => break,
                Some(('\\', false)) => {
                    let (cp, folded_lf) = self.parse_escape()?;
                    codepoints.push(cp);
                    // A folded raw \r\n keeps both characters in the
                    // literal; the fold is line accounting only.
                    if folded_lf {
                        codepoints.push('\n' as u32);
                    }
                }
                Some((c, folds_lf)) => {
                    let cp = c as u32;
                    if !is_unicode_scalar(cp) {
                        return Err(self.err(ParseErrorKind::IllegalCharacter { codepoint: cp }));
                    }
                    codepoints.push(cp);
                    // Keep both characters of the folded `\r\n` pair in
                    // the literal, matching `erl_scan` (probed on OTP
                    // 29.1.2: `"a\r\nb"` -> {string,1,"a\r\nb"}).
                    if folds_lf {
                        codepoints.push('\n' as u32);
                    }
                }
            }
        }
        Ok(TokenKind::StringLit(codepoints))
    }

    // -----------------------------------------------------------------------
    // Char literals
    // -----------------------------------------------------------------------

    fn lex_char(&mut self) -> Result<TokenKind, ParseError> {
        let (start_line, start_col) = self.cur_pos();
        self.advance(); // consume '$'
        match self.advance() {
            None => Err(self.err_at(
                start_line,
                start_col,
                ParseErrorKind::BadCharEscape {
                    detail: "$ at end of input".to_string(),
                },
            )),
            Some('\\') => {
                // A folded raw \r\n is consumed as one line break either
                // way here: OTP scans `$\` + CR as the char CR with the
                // LF following as whitespace (probed on OTP 29.1.2).
                let (cp, _folded_lf) = self.parse_escape().map_err(|e| ParseError {
                    line: e.line,
                    col: e.col,
                    kind: match e.kind {
                        ParseErrorKind::BadStringEscape { detail } => {
                            ParseErrorKind::BadCharEscape { detail }
                        }
                        other => other,
                    },
                })?;
                Ok(TokenKind::CharLit(cp))
            }
            Some(c) => {
                let cp = c as u32;
                if !is_unicode_scalar(cp) {
                    return Err(self.err_at(
                        start_line,
                        start_col,
                        ParseErrorKind::IllegalCharacter { codepoint: cp },
                    ));
                }
                Ok(TokenKind::CharLit(cp))
            }
        }
    }

    // -----------------------------------------------------------------------
    // Escape sequences (shared by strings, atoms, chars)
    // -----------------------------------------------------------------------

    /// Parse an escape sequence after `\` has been consumed.
    ///
    /// Returns the Unicode codepoint value and whether a raw `\r\n` pair
    /// was folded into the escaped character. The fold only reaches the
    /// lenient fallback (every named escape is one ASCII letter), and the
    /// literal keeps both characters the same way the raw-character path
    /// does.
    fn parse_escape(&mut self) -> Result<(u32, bool), ParseError> {
        let (line, col) = self.cur_pos();
        let folds_lf = self.peek() == Some('\r') && self.peek2() == Some('\n');
        match self.advance() {
            None => Err(self.err_at(
                line,
                col,
                ParseErrorKind::BadStringEscape {
                    detail: "\\ at end of input".to_string(),
                },
            )),
            Some('n') => Ok((b'\n' as u32, false)),
            Some('t') => Ok((b'\t' as u32, false)),
            Some('r') => Ok((b'\r' as u32, false)),
            Some('b') => Ok((8u32, false)),   // backspace
            Some('f') => Ok((12u32, false)),  // form feed
            Some('v') => Ok((11u32, false)),  // vertical tab
            Some('e') => Ok((27u32, false)),  // escape (ESC) -- erl_scan.erl::escape_char/1
            Some('s') => Ok((32u32, false)),  // space (SPC) -- erl_scan.erl::escape_char/1
            Some('d') => Ok((127u32, false)), // delete (DEL) -- erl_scan.erl::escape_char/1
            Some('\\') => Ok((b'\\' as u32, false)),
            Some('\'') => Ok((b'\'' as u32, false)),
            Some('"') => Ok((b'"' as u32, false)),
            Some('^') => {
                // Control character: \^X where X is '@'..='_', 'a'..='z', or '?'.
                // OTP erl_scan.erl::caret_char_code/1 special case: '?' -> 0x7f (DEL).
                match self.advance() {
                    None => Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::BadStringEscape {
                            detail: "\\^ at end of input".to_string(),
                        },
                    )),
                    Some('?') => Ok((0x7f, false)), // DEL -- erl_scan.erl::caret_char_code($?) -> 16#7f
                    Some(c) if ('@'..='_').contains(&c) => Ok(((c as u32) - ('@' as u32), false)),
                    Some(c) if c.is_ascii_lowercase() => Ok(((c as u32) - ('a' as u32) + 1, false)),
                    Some(c) => Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::BadStringEscape {
                            detail: format!("invalid control character in \\^{c}"),
                        },
                    )),
                }
            }
            Some('x') => {
                // \xhh or \x{HHHH}
                match self.peek() {
                    Some('{') => {
                        self.advance(); // consume '{'
                        let mut hex = String::new();
                        loop {
                            match self.peek() {
                                Some('}') => {
                                    self.advance();
                                    break;
                                }
                                Some(c) if c.is_ascii_hexdigit() => {
                                    hex.push(c);
                                    self.advance();
                                }
                                Some(c) => {
                                    return Err(self.err_at(
                                        line,
                                        col,
                                        ParseErrorKind::BadStringEscape {
                                            detail: format!(
                                                "invalid hex digit '{c}' in \\x{{...}}"
                                            ),
                                        },
                                    ));
                                }
                                None => {
                                    return Err(self.err_at(
                                        line,
                                        col,
                                        ParseErrorKind::BadStringEscape {
                                            detail: "unterminated \\x{...} escape".to_string(),
                                        },
                                    ));
                                }
                            }
                        }
                        if hex.is_empty() {
                            return Err(self.err_at(
                                line,
                                col,
                                ParseErrorKind::BadStringEscape {
                                    detail: "empty \\x{} escape".to_string(),
                                },
                            ));
                        }
                        u32::from_str_radix(&hex, 16)
                            .map_err(|_| {
                                self.err_at(
                                    line,
                                    col,
                                    ParseErrorKind::BadStringEscape {
                                        detail: format!("\\x{{{hex}}} is not a valid codepoint"),
                                    },
                                )
                            })
                            .and_then(|val| {
                                // OTP erl_scan.erl:464-468 (?UNICODE macro) and
                                // erl_scan.erl:1782-1786 (scan_hex_end): reject
                                // surrogates (0xD800-0xDFFF), non-characters
                                // (0xFFFE, 0xFFFF), and values above 0x10FFFF.
                                if is_unicode_scalar(val) {
                                    Ok((val, false))
                                } else {
                                    Err(self.err_at(
                                        line,
                                        col,
                                        ParseErrorKind::BadStringEscape {
                                            detail: format!(
                                                "\\x{{{hex}}} (0x{val:X}) is not a valid Unicode scalar value"
                                            ),
                                        },
                                    ))
                                }
                            })
                    }
                    _ => {
                        // \xhh -- exactly 2 hex digits
                        let mut hex = String::new();
                        for _ in 0..2 {
                            match self.peek() {
                                Some(c) if c.is_ascii_hexdigit() => {
                                    hex.push(c);
                                    self.advance();
                                }
                                Some(c) => {
                                    return Err(self.err_at(
                                        line,
                                        col,
                                        ParseErrorKind::BadStringEscape {
                                            detail: format!(
                                                "expected hex digit in \\xhh, got '{c}'"
                                            ),
                                        },
                                    ));
                                }
                                None => {
                                    return Err(self.err_at(
                                        line,
                                        col,
                                        ParseErrorKind::BadStringEscape {
                                            detail: "\\xhh escape truncated at EOF".to_string(),
                                        },
                                    ));
                                }
                            }
                        }
                        Ok((u8::from_str_radix(&hex, 16).unwrap() as u32, false))
                    }
                }
            }
            Some(c) if ('0'..='7').contains(&c) => {
                // Octal: 1-3 digits
                let mut octal = String::new();
                octal.push(c);
                for _ in 0..2 {
                    match self.peek() {
                        Some(d) if ('0'..='7').contains(&d) => {
                            octal.push(d);
                            self.advance();
                        }
                        _ => break,
                    }
                }
                let val = u32::from_str_radix(&octal, 8).map_err(|_| {
                    self.err_at(
                        line,
                        col,
                        ParseErrorKind::BadStringEscape {
                            detail: format!("octal escape \\{octal} out of range"),
                        },
                    )
                })?;
                Ok((val, false))
            }
            Some(c) => {
                // Unknown escape -- Erlang is lenient and treats \c as c
                // (erl_scan's escape_char fallthrough; probed on OTP
                // 29.1.2: `\G` scans through). The RESULT still passes the
                // ?UNICODE scalar gate: OTP rejects a raw noncharacter
                // placed after the backslash with {illegal,character}
                // (probed on OTP 29.1.2), same as the same character
                // outside an escape.
                if is_unicode_scalar(c as u32) {
                    Ok((c as u32, folds_lf))
                } else {
                    Err(self.err_at(
                        line,
                        col,
                        ParseErrorKind::IllegalCharacter {
                            codepoint: c as u32,
                        },
                    ))
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// True if a scanned number's raw text denotes a float literal.
///
/// Decimal floats carry a `.` or an `e`/`E` exponent. A based integer
/// (`BASE#DIGITS`) is never a float -- its `e`/`E` are hex digits, not an
/// exponent marker -- so the presence of `#` short-circuits to integer.
fn is_float_literal(raw: &str) -> bool {
    !raw.contains('#') && (raw.contains('.') || raw.contains('e') || raw.contains('E'))
}

/// True for the characters `erl_scan`'s `?NAMECHAR` accepts, which decide
/// where a number literal is allowed to end.
///
/// ASCII only, deliberately. `?NAMECHAR` (`erl_scan.erl:454-462`) reads as
/// though it also covers Latin-1 letters, but its two range tests are joined
/// with `andalso` rather than grouped under an `orelse`, so the tail requires
/// `C >= $ß andalso C =< $Þ` -- 223 to 222, which nothing satisfies. The
/// Latin-1 half is unreachable and `1ß` scans as the integer `1` followed by
/// the atom `ß`, which is the behaviour we match (noted upstream OTP tokenize
/// behaviour).
///
/// The identifier scanner also admits Latin-1 letters.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '@'
}

/// Encode a Unicode codepoint into UTF-8 bytes.
///
/// Every caller validates `cp` upstream -- the quoted-atom, string, and char
/// paths via [`is_unicode_scalar`], the `\x{...}` escape via the same check,
/// and the octal / `\xhh` escapes by construction (bounded to <= 0o777 and
/// <= 0xFF respectively, both well inside the scalar range). `char::from_u32`
/// therefore never returns `None` here.
fn encode_codepoint(cp: u32, out: &mut Vec<u8>) {
    let c = char::from_u32(cp).expect("caller validated cp as a Unicode scalar value");
    let mut buf = [0u8; 4];
    let s = c.encode_utf8(&mut buf);
    out.extend_from_slice(s.as_bytes());
}

/// Encode a `char` into UTF-8 bytes appended to `out`.
fn encode_char_utf8(c: char, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4];
    let s = c.encode_utf8(&mut buf);
    out.extend_from_slice(s.as_bytes());
}
